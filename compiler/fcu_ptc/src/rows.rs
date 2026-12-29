//! Strictly separated Error Row (`ErrorResult`) and Effect Row (`Computation`) decision
//! procedures (`AGENTS.md` §5).
//!
//! Invariants:
//! - Error rows and effect rows maintain completely separate extraction paths and separate
//!   subset/disjoint/membership graphs: an error label NEVER enters an effect row, and an
//!   effect operation NEVER enters an error row.
//! - Open row tails (unconstrained rigids / opaque calls) NEVER imply label absence.
//! - Error rows are set-like (order-independent, flattened across nested `ErrorResult`s):
//!   `![A, B] T == ![B, A] T` and `![A] ![B] T == ![B, A] T`.
//! - Effect rows preserve operation declaration identity and argument equivalence modulo EUF.

use std::collections::{BTreeMap, BTreeSet};

use semantic_pool::{DeclId, NormalFormRole, SemanticPool, TermData, TypeRef};
use smallvec::SmallVec;

use crate::congruence::{EGraph, ENodeKey, HeadKey, NodeId};
use crate::context::{LocalPtcStack, PtcQueryWorld};
use crate::formula::{Budget, QueryOutcome};

/// Collected row constraints from the current CDCL trail.
#[derive(Default)]
pub struct RowConstraints {
    pub error_subsets: Vec<(NodeId, NodeId, bool)>,
    pub error_disjoints: Vec<(NodeId, NodeId, bool)>,
    pub error_contains: Vec<(NodeId, NodeId, bool)>,
    pub effect_subsets: Vec<(NodeId, NodeId, bool)>,
    pub effect_disjoints: Vec<(NodeId, NodeId, bool)>,
    pub effect_contains: Vec<(NodeId, DeclId, SmallVec<[NodeId; 2]>, bool)>,
}

/// Outcome of row consistency checking.
#[derive(Clone, Debug)]
pub enum RowStatus {
    Consistent {
        /// Transitive error-row subset adjacency (`a -> b` means `errors(a) ⊆ errors(b)`).
        /// Consumed by `subtype.rs` for `!R1 T <: !R2 T`.
        error_subset_adj: BTreeMap<NodeId, BTreeSet<NodeId>>,
        /// Newly implied EUF unions (e.g. flattened/permuted identical `ErrorResult`s).
        implied_unions: Vec<(NodeId, NodeId)>,
    },
    Conflict,
}

/// Summary of an error-row class: accumulated error label roots + tail root + closedness.
#[derive(Clone, Debug)]
pub struct ErrorRowSummary {
    pub labels: BTreeSet<NodeId>,
    pub tail_root: NodeId,
    pub tail_closed: bool,
}

/// Summary of an effect-row class: accumulated `(op_decl, arg_roots, effective_layer)` + tail root + closedness.
#[derive(Clone, Debug)]
pub struct EffectRowSummary {
    pub ops: Vec<(DeclId, SmallVec<[NodeId; 2]>, u32)>,
    pub tail_root: NodeId,
    pub tail_closed: bool,
}

/// Check whether `root` is provably a closed non-error type (so its error row is empty `[]`).
/// Note: `Computation` is a closed non-error outer wrapper (effect rows are NOT error rows!).
pub fn is_closed_non_error_class<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    egraph: &EGraph,
    root: NodeId,
) -> bool {
    let r = egraph.find(root);
    for member in egraph.class_members(r) {
        if let Some(head) = &egraph.node(member).head {
            match head {
                HeadKey::ErrorResult => return false,
                HeadKey::Primitive(_)
                | HeadKey::DomainMarker(_)
                | HeadKey::Optional
                | HeadKey::Pointer
                | HeadKey::Lift
                | HeadKey::ComptimeFunction
                | HeadKey::UnsafeFunction
                | HeadKey::PureFunction
                | HeadKey::AbiFunction { .. }
                | HeadKey::NormalFormFunction(_)
                | HeadKey::Nominal { .. }
                | HeadKey::TraitObject { .. }
                | HeadKey::Tuple(_)
                | HeadKey::Record(_)
                | HeadKey::Function(_)
                | HeadKey::Closure(_)
                | HeadKey::Computation => return true,
                HeadKey::NormalFormDeclared { head, .. } => {
                    if matches!(
                        world.normal_form_role(*head),
                        Some(
                            NormalFormRole::Tuple
                                | NormalFormRole::List
                                | NormalFormRole::Array
                                | NormalFormRole::MaybeUninitStorage
                                | NormalFormRole::ManuallyDropStorage
                                | NormalFormRole::SimdVector
                                | NormalFormRole::Other
                        )
                    ) {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

/// Check whether `root` is provably a closed non-effect type (so its effect row is empty `[]`).
/// Note: `ErrorResult` is a closed non-effect outer wrapper (error rows are NOT effect rows!).
pub fn is_closed_non_effect_class<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    egraph: &EGraph,
    root: NodeId,
) -> bool {
    let r = egraph.find(root);
    for member in egraph.class_members(r) {
        if let Some(head) = &egraph.node(member).head {
            match head {
                HeadKey::Computation => return false,
                HeadKey::Primitive(_)
                | HeadKey::DomainMarker(_)
                | HeadKey::Optional
                | HeadKey::Pointer
                | HeadKey::Lift
                | HeadKey::ComptimeFunction
                | HeadKey::UnsafeFunction
                | HeadKey::PureFunction
                | HeadKey::AbiFunction { .. }
                | HeadKey::NormalFormFunction(_)
                | HeadKey::Nominal { .. }
                | HeadKey::TraitObject { .. }
                | HeadKey::Tuple(_)
                | HeadKey::Record(_)
                | HeadKey::Function(_)
                | HeadKey::Closure(_)
                | HeadKey::ErrorResult => return true,
                HeadKey::NormalFormDeclared { head, .. } => {
                    if world.normal_form_role(*head).is_some() {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

/// Peel all nested `ErrorResult` layers reachable from `start` modulo EUF.
pub fn extract_error_row<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    egraph: &EGraph,
    start: NodeId,
    budget: &mut Budget,
) -> Result<ErrorRowSummary, QueryOutcome> {
    let mut labels = BTreeSet::new();
    let mut cur = egraph.find(start);
    let mut visited = BTreeSet::new();

    loop {
        budget.tick()?;
        if !visited.insert(cur) {
            break;
        }
        let mut found_err_node: Option<NodeId> = None;
        for member in egraph.class_members(cur) {
            if matches!(egraph.node(member).head, Some(HeadKey::ErrorResult)) {
                found_err_node = Some(member);
                break;
            }
        }
        let Some(err_node) = found_err_node else {
            break;
        };
        let children = &egraph.node(err_node).children;
        if children.is_empty() {
            break;
        }
        // In `congruence.rs`, `ErrorResult` stores `[err_0, ..., err_{k-1}, result]`.
        let last = children.len() - 1;
        for &err_child in &children[..last] {
            labels.insert(egraph.find(err_child));
        }
        cur = egraph.find(children[last]);
    }

    let tail_closed = is_closed_non_error_class(world, egraph, cur);
    Ok(ErrorRowSummary {
        labels,
        tail_root: cur,
        tail_closed,
    })
}

/// Peel all nested `Computation` layers reachable from `start` modulo EUF.
pub fn extract_effect_row<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    stack: &LocalPtcStack,
    egraph: &mut EGraph,
    start: NodeId,
    budget: &mut Budget,
) -> Result<EffectRowSummary, QueryOutcome> {
    let mut raw_ops: Vec<(DeclId, SmallVec<[NodeId; 2]>, u32)> = Vec::new();
    let mut cur = egraph.find(start);
    let mut first_node = Some(start);
    let mut visited = BTreeSet::new();

    loop {
        budget.tick()?;
        if !visited.insert(cur) {
            break;
        }
        let mut found_comp: Option<(TypeRef, NodeId)> = None;
        if let Some(exact) = first_node.take()
            && matches!(egraph.node(exact).head, Some(HeadKey::Computation))
            && let ENodeKey::Type(tr) = egraph.node(exact).key
            && let Some(&res_child) = egraph.node(exact).children.last()
        {
            found_comp = Some((tr, res_child));
        }
        if found_comp.is_none() {
            for member in egraph.class_members(cur) {
                if matches!(egraph.node(member).head, Some(HeadKey::Computation)) {
                    if let ENodeKey::Type(tr) = egraph.node(member).key {
                        let children = &egraph.node(member).children;
                        if let Some(&res_child) = children.last() {
                            found_comp = Some((tr, res_child));
                            break;
                        }
                    }
                }
            }
        }
        let Some((tr, res_child)) = found_comp else {
            break;
        };
        if let TermData::Computation { effects, .. } = world.pool().view(tr.core) {
            let prefix_len = raw_ops.len();
            for op in effects {
                let mut arg_roots = SmallVec::with_capacity(op.args.len());
                for arg in op.args {
                    let arg_node = egraph.intern_type_ref(
                        world,
                        stack,
                        TypeRef {
                            core: arg,
                            env: tr.env,
                        },
                        budget,
                    )?;
                    arg_roots.push(egraph.find(arg_node));
                }
                let shift = raw_ops[..prefix_len]
                    .iter()
                    .filter(|(pd, pa, _)| {
                        !effect_ops_provably_distinct(egraph, *pd, pa, op.decl, &arg_roots)
                    })
                    .map(|(_, _, pl)| pl + 1)
                    .max()
                    .unwrap_or(0);
                raw_ops.push((op.decl, arg_roots, op.layer + shift));
            }
        }
        cur = egraph.find(res_child);
    }

    // Deduplicate same-layer entries that became equal in EUF (`#[ask<T>, ask<U>]` with `T == U`),
    // while keeping explicitly stacked layers distinct (`#ask<T> #ask<U>` has layers `0, 1`).
    let mut deduped: Vec<(DeclId, SmallVec<[NodeId; 2]>, u32)> = Vec::with_capacity(raw_ops.len());
    for (decl, args, layer) in raw_ops {
        if !deduped
            .iter()
            .any(|(pd, pa, pl)| *pl == layer && effect_ops_equal(egraph, *pd, pa, decl, &args))
        {
            deduped.push((decl, args, layer));
        }
    }

    // Compress effective layer indices modulo `egraph` distinctness facts:
    // if `T != U` is currently assumed, `#ask<T> #ask<U>` compresses `(ask<U>, 1) -> (ask<U>, 0)`.
    // Retracting `T != U` restores `layer = 1` automatically on the next check.
    let raw_layers: SmallVec<[u32; 8]> = deduped.iter().map(|(_, _, l)| *l).collect();
    for i in 0..deduped.len() {
        if raw_layers[i] == 0 {
            deduped[i].2 = 0;
            continue;
        }
        let mut compressed = 0u32;
        for j in 0..i {
            if raw_layers[j] < raw_layers[i]
                && !effect_ops_provably_distinct(
                    egraph,
                    deduped[j].0,
                    &deduped[j].1,
                    deduped[i].0,
                    &deduped[i].1,
                )
            {
                compressed = compressed.max(deduped[j].2 + 1);
            }
        }
        deduped[i].2 = compressed;
    }

    let tail_closed = is_closed_non_effect_class(world, egraph, cur);
    Ok(EffectRowSummary {
        ops: deduped,
        tail_root: cur,
        tail_closed,
    })
}

fn effect_ops_equal(
    egraph: &EGraph,
    op_a: DeclId,
    args_a: &[NodeId],
    op_b: DeclId,
    args_b: &[NodeId],
) -> bool {
    op_a == op_b
        && args_a.len() == args_b.len()
        && args_a
            .iter()
            .zip(args_b.iter())
            .all(|(&a, &b)| egraph.same_class(a, b))
}

fn effect_ops_provably_distinct(
    egraph: &EGraph,
    op_a: DeclId,
    args_a: &[NodeId],
    op_b: DeclId,
    args_b: &[NodeId],
) -> bool {
    if op_a != op_b || args_a.len() != args_b.len() {
        return true;
    }
    args_a
        .iter()
        .zip(args_b.iter())
        .any(|(&a, &b)| egraph.are_provably_distinct(a, b))
}

/// Exact trace-monoid word equivalence modulo adjacent swaps of provably distinct effect ops
/// and effective layer matching modulo EUF.
fn effect_rows_provably_equivalent(
    egraph: &EGraph,
    ops_a: &[(DeclId, SmallVec<[NodeId; 2]>, u32)],
    ops_b: &[(DeclId, SmallVec<[NodeId; 2]>, u32)],
) -> bool {
    if ops_a.len() != ops_b.len() {
        return false;
    }
    let mut used: SmallVec<[bool; 8]> = smallvec::smallvec![false; ops_b.len()];
    for (da, aa, la) in ops_a {
        let mut matched = false;
        for (j, (db, ab, lb)) in ops_b.iter().enumerate() {
            if used[j] {
                continue;
            }
            if *la == *lb && effect_ops_equal(egraph, *da, aa, *db, ab) {
                used[j] = true;
                matched = true;
                break;
            }
            if !effect_ops_provably_distinct(egraph, *da, aa, *db, ab) {
                return false;
            }
        }
        if !matched {
            return false;
        }
    }
    true
}

/// Sound conflict test for two closed-tail `Computation` effect rows in the same EUF class.
fn effect_rows_provably_conflict(
    egraph: &EGraph,
    ops_a: &[(DeclId, SmallVec<[NodeId; 2]>, u32)],
    ops_b: &[(DeclId, SmallVec<[NodeId; 2]>, u32)],
) -> bool {
    let decl_bounds =
        |ops: &[(DeclId, SmallVec<[NodeId; 2]>, u32)], decl: DeclId| -> (usize, usize) {
            let matching: SmallVec<[&(DeclId, SmallVec<[NodeId; 2]>, u32); 8]> =
                ops.iter().filter(|(d, _, _)| *d == decl).collect();
            let max_mult = matching.len();
            if max_mult == 0 {
                return (0, 0);
            }
            let mut seen_layers: SmallVec<[u32; 8]> = SmallVec::new();
            let mut min_mult = 0usize;
            for (_, _, layer) in &matching {
                if !seen_layers.contains(layer) {
                    seen_layers.push(*layer);
                    let at_layer: SmallVec<[&(DeclId, SmallVec<[NodeId; 2]>, u32); 4]> = matching
                        .iter()
                        .copied()
                        .filter(|(_, _, l)| l == layer)
                        .collect();
                    let all_distinct = at_layer.iter().enumerate().all(|(i, (da, aa, _))| {
                        at_layer[i + 1..].iter().all(|(db, ab, _)| {
                            effect_ops_provably_distinct(egraph, *da, aa, *db, ab)
                        })
                    });
                    min_mult += if all_distinct { at_layer.len() } else { 1 };
                }
            }
            (min_mult, max_mult)
        };
    for (decl, _, _) in ops_a.iter().chain(ops_b.iter()) {
        let (min_a, max_a) = decl_bounds(ops_a, *decl);
        let (min_b, max_b) = decl_bounds(ops_b, *decl);
        if min_a > max_b || min_b > max_a {
            return true;
        }
    }
    // Any op provably distinct from every op on the other side witnesses a conflict.
    let absent_a = ops_a.iter().any(|(da, aa, _)| {
        ops_b
            .iter()
            .all(|(db, ab, _)| effect_ops_provably_distinct(egraph, *da, aa, *db, ab))
    });
    if absent_a {
        return true;
    }
    ops_b.iter().any(|(db, ab, _)| {
        ops_a
            .iter()
            .all(|(da, aa, _)| effect_ops_provably_distinct(egraph, *db, ab, *da, aa))
    })
}

/// Check all error-row and effect-row constraints (strictly separated) plus row-level
/// equivalence and conflict checking for EUF-merged `ErrorResult` / `Computation` nodes.
pub fn check_rows<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    stack: &LocalPtcStack,
    egraph: &mut EGraph,
    constraints: &RowConstraints,
    budget: &mut Budget,
) -> Result<RowStatus, QueryOutcome> {
    let mut implied_unions = Vec::new();

    // ── Part A: ErrorResult equivalence & conflict checks inside EUF ─────────
    let mut error_nodes: Vec<NodeId> = Vec::new();
    for i in 0..egraph.len() {
        let id = NodeId(i as u32);
        if matches!(egraph.node(id).head, Some(HeadKey::ErrorResult)) {
            error_nodes.push(id);
        }
    }
    if error_nodes.len() >= 2 {
        let mut summaries = Vec::with_capacity(error_nodes.len());
        for &n in &error_nodes {
            summaries.push((n, extract_error_row(world, egraph, n, budget)?));
        }
        for i in 0..summaries.len() {
            let (na, ref sa) = summaries[i];
            for (nb, sb) in &summaries[i + 1..] {
                budget.tick()?;
                let same_tail = egraph.same_class(sa.tail_root, sb.tail_root);
                let same_labels = sa.labels == sb.labels;
                if same_tail && same_labels && !egraph.same_class(na, *nb) {
                    // Flattened/reordered identical error rows are semantically equal!
                    implied_unions.push((na, *nb));
                } else if egraph.same_class(na, *nb) {
                    // Merged ErrorResults with closed tails must agree on tail and labels!
                    if sa.tail_closed && sb.tail_closed {
                        if egraph.are_provably_distinct(sa.tail_root, sb.tail_root) {
                            return Ok(RowStatus::Conflict);
                        }
                        if !same_tail {
                            implied_unions.push((sa.tail_root, sb.tail_root));
                        }
                        // Check if any label in `sa` is provably absent from closed `sb`, or vice versa.
                        if has_provably_absent_error_label(egraph, &sa.labels, &sb.labels)
                            || has_provably_absent_error_label(egraph, &sb.labels, &sa.labels)
                        {
                            return Ok(RowStatus::Conflict);
                        }
                    }
                }
            }
        }
    }

    // ── Part A2: Computation equivalence & conflict checks inside EUF ────────
    let mut comp_nodes: Vec<NodeId> = Vec::new();
    for i in 0..egraph.len() {
        let id = NodeId(i as u32);
        if matches!(egraph.node(id).head, Some(HeadKey::Computation)) {
            comp_nodes.push(id);
        }
    }
    if comp_nodes.len() >= 2 {
        let mut summaries = Vec::with_capacity(comp_nodes.len());
        for &n in &comp_nodes {
            summaries.push((n, extract_effect_row(world, stack, egraph, n, budget)?));
        }
        for i in 0..summaries.len() {
            let (na, ref sa) = summaries[i];
            for (nb, sb) in &summaries[i + 1..] {
                budget.tick()?;
                let same_tail = egraph.same_class(sa.tail_root, sb.tail_root);
                if same_tail
                    && effect_rows_provably_equivalent(egraph, &sa.ops, &sb.ops)
                    && !egraph.same_class(na, *nb)
                {
                    implied_unions.push((na, *nb));
                } else if egraph.same_class(na, *nb) && sa.tail_closed && sb.tail_closed {
                    if egraph.are_provably_distinct(sa.tail_root, sb.tail_root) {
                        return Ok(RowStatus::Conflict);
                    }
                    if !same_tail {
                        implied_unions.push((sa.tail_root, sb.tail_root));
                    }
                    if effect_rows_provably_conflict(egraph, &sa.ops, &sb.ops) {
                        return Ok(RowStatus::Conflict);
                    }
                }
            }
        }
    }

    // ── Part B: Error Row Subset / Disjoint / Contains ───────────────────────
    let mut err_sub_adj: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
    let mut err_nodes_in_rel: BTreeSet<NodeId> = BTreeSet::new();
    let mut neg_err_subsets: Vec<(NodeId, NodeId)> = Vec::new();
    let mut pos_err_disjoints: Vec<(NodeId, NodeId)> = Vec::new();
    let mut neg_err_disjoints: Vec<(NodeId, NodeId)> = Vec::new();
    let mut pos_err_contains: Vec<(NodeId, NodeId)> = Vec::new();
    let mut neg_err_contains: Vec<(NodeId, NodeId)> = Vec::new();

    for &(l, r, truth) in &constraints.error_subsets {
        let rl = egraph.find(l);
        let rr = egraph.find(r);
        err_nodes_in_rel.insert(rl);
        err_nodes_in_rel.insert(rr);
        if truth {
            err_sub_adj.entry(rl).or_default().insert(rr);
        } else {
            neg_err_subsets.push((rl, rr));
        }
    }
    for &(l, r, truth) in &constraints.error_disjoints {
        let rl = egraph.find(l);
        let rr = egraph.find(r);
        err_nodes_in_rel.insert(rl);
        err_nodes_in_rel.insert(rr);
        if truth {
            pos_err_disjoints.push((rl, rr));
        } else {
            neg_err_disjoints.push((rl, rr));
        }
    }
    for &(row, label, truth) in &constraints.error_contains {
        let rrow = egraph.find(row);
        let rlab = egraph.find(label);
        err_nodes_in_rel.insert(rrow);
        if truth {
            pos_err_contains.push((rrow, rlab));
        } else {
            neg_err_contains.push((rrow, rlab));
        }
    }

    // Extract summaries for all error-row participants.
    let mut err_summaries: BTreeMap<NodeId, ErrorRowSummary> = BTreeMap::new();
    for &node in &err_nodes_in_rel {
        err_summaries.insert(node, extract_error_row(world, egraph, node, budget)?);
    }

    // Seed syntactic error-row subset relations between participating nodes.
    let err_list: Vec<NodeId> = err_nodes_in_rel.iter().copied().collect();
    for &a in &err_list {
        err_sub_adj.entry(a).or_default().insert(a);
        let sa = &err_summaries[&a];
        for &b in &err_list {
            if a == b {
                continue;
            }
            budget.tick()?;
            let sb = &err_summaries[&b];
            if (sa.tail_closed || egraph.same_class(sa.tail_root, sb.tail_root))
                && sa.labels.iter().all(|l| sb.labels.contains(l))
            {
                err_sub_adj.entry(a).or_default().insert(b);
            }
        }
    }

    // Transitive closure of `err_sub_adj`.
    transitive_close(&mut err_sub_adj, budget)?;

    // Check positive `ErrorRowSubset(a, b)` against closed `b`.
    for &(a, b, truth) in &constraints.error_subsets {
        if !truth {
            continue;
        }
        budget.tick()?;
        let sa = &err_summaries[&egraph.find(a)];
        let sb = &err_summaries[&egraph.find(b)];
        if sb.tail_closed && has_provably_absent_error_label(egraph, &sa.labels, &sb.labels) {
            return Ok(RowStatus::Conflict);
        }
    }

    // Check negative `ErrorRowSubset(a, b)` against entailed reachability.
    for &(a, b) in &neg_err_subsets {
        budget.tick()?;
        if err_sub_adj.get(&a).is_some_and(|s| s.contains(&b)) {
            return Ok(RowStatus::Conflict);
        }
    }

    // Compute known error memberships propagated forward along `err_sub_adj`:
    // `label ∈ row` and `row ⊆ dst` => `label ∈ dst`.
    let mut known_err_members: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
    for (&node, summary) in &err_summaries {
        known_err_members
            .entry(node)
            .or_default()
            .extend(summary.labels.iter().copied());
    }
    for &(row, label) in &pos_err_contains {
        known_err_members.entry(row).or_default().insert(label);
    }
    // Propagate along subset edges.
    for &src in &err_list {
        let src_labels: SmallVec<[NodeId; 8]> = known_err_members
            .get(&src)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default();
        if let Some(targets) = err_sub_adj.get(&src) {
            for &dst in targets {
                budget.tick()?;
                known_err_members
                    .entry(dst)
                    .or_default()
                    .extend(src_labels.iter().copied());
            }
        }
    }

    // Verify positive `ErrorRowContains` against closed rows (e.g. `IoErr ∈ ![] i32` or `IoErr ∈ ![ParseErr] i32`).
    for (&row, labels) in &known_err_members {
        let Some(summary) = err_summaries.get(&row) else {
            continue;
        };
        if summary.tail_closed {
            for &lab in labels {
                budget.tick()?;
                if has_provably_absent_error_label_single(egraph, lab, &summary.labels) {
                    return Ok(RowStatus::Conflict);
                }
            }
        }
    }

    // Verify negative `ErrorRowContains(row, label)` against `known_err_members`.
    for &(row, label) in &neg_err_contains {
        budget.tick()?;
        if known_err_members
            .get(&row)
            .is_some_and(|s| s.contains(&label))
        {
            return Ok(RowStatus::Conflict);
        }
    }

    // Verify positive `ErrorRowDisjoint(a, b)`: conflict if any shared label exists in both `a` and `b`.
    for &(a, b) in &pos_err_disjoints {
        budget.tick()?;
        let empty = BTreeSet::new();
        let la = known_err_members.get(&a).unwrap_or(&empty);
        let lb = known_err_members.get(&b).unwrap_or(&empty);
        for &x in la {
            if lb.contains(&x) {
                return Ok(RowStatus::Conflict);
            }
        }
        // Check symmetry against negative disjoints `(b, a)` or `(a, b)` and subsets.
        for &(na, nb) in &neg_err_disjoints {
            let sub_direct = err_sub_adj.get(&na).is_some_and(|s| s.contains(&a))
                && err_sub_adj.get(&nb).is_some_and(|s| s.contains(&b));
            let sub_sym = err_sub_adj.get(&na).is_some_and(|s| s.contains(&b))
                && err_sub_adj.get(&nb).is_some_and(|s| s.contains(&a));
            if sub_direct || sub_sym {
                return Ok(RowStatus::Conflict);
            }
        }
    }

    // Verify negative `ErrorRowDisjoint(a, b)` against provably disjoint closed rows.
    for &(a, b) in &neg_err_disjoints {
        budget.tick()?;
        let sa = &err_summaries[&a];
        let sb = &err_summaries[&b];
        if sa.tail_closed && sb.tail_closed {
            let all_distinct = sa.labels.iter().all(|&la| {
                sb.labels
                    .iter()
                    .all(|&lb| egraph.are_provably_distinct(la, lb))
            });
            if all_distinct {
                return Ok(RowStatus::Conflict);
            }
        }
    }

    // ── Part C: Effect Row Subset / Disjoint / Contains (STRICTLY SEPARATE!) ─
    let mut eff_sub_adj: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
    let mut eff_nodes_in_rel: BTreeSet<NodeId> = BTreeSet::new();
    let mut neg_eff_subsets: Vec<(NodeId, NodeId)> = Vec::new();
    let mut pos_eff_disjoints: Vec<(NodeId, NodeId)> = Vec::new();
    let mut neg_eff_disjoints: Vec<(NodeId, NodeId)> = Vec::new();
    let mut pos_eff_contains: Vec<(NodeId, DeclId, SmallVec<[NodeId; 2]>)> = Vec::new();
    let mut neg_eff_contains: Vec<(NodeId, DeclId, SmallVec<[NodeId; 2]>)> = Vec::new();

    for &(l, r, truth) in &constraints.effect_subsets {
        let rl = egraph.find(l);
        let rr = egraph.find(r);
        eff_nodes_in_rel.insert(rl);
        eff_nodes_in_rel.insert(rr);
        if truth {
            eff_sub_adj.entry(rl).or_default().insert(rr);
        } else {
            neg_eff_subsets.push((rl, rr));
        }
    }
    for &(l, r, truth) in &constraints.effect_disjoints {
        let rl = egraph.find(l);
        let rr = egraph.find(r);
        eff_nodes_in_rel.insert(rl);
        eff_nodes_in_rel.insert(rr);
        if truth {
            pos_eff_disjoints.push((rl, rr));
        } else {
            neg_eff_disjoints.push((rl, rr));
        }
    }
    for (row, op, args, truth) in &constraints.effect_contains {
        let rrow = egraph.find(*row);
        let rargs: SmallVec<[NodeId; 2]> = args.iter().map(|&a| egraph.find(a)).collect();
        eff_nodes_in_rel.insert(rrow);
        if *truth {
            pos_eff_contains.push((rrow, *op, rargs));
        } else {
            neg_eff_contains.push((rrow, *op, rargs));
        }
    }

    let mut eff_summaries: BTreeMap<NodeId, EffectRowSummary> = BTreeMap::new();
    for &node in &eff_nodes_in_rel {
        eff_summaries.insert(
            node,
            extract_effect_row(world, stack, egraph, node, budget)?,
        );
    }

    let eff_list: Vec<NodeId> = eff_nodes_in_rel.iter().copied().collect();
    for &a in &eff_list {
        eff_sub_adj.entry(a).or_default().insert(a);
        let sa = &eff_summaries[&a];
        for &b in &eff_list {
            if a == b {
                continue;
            }
            budget.tick()?;
            let sb = &eff_summaries[&b];
            if !(sa.tail_closed || egraph.same_class(sa.tail_root, sb.tail_root)) {
                continue;
            }
            let mut used: SmallVec<[bool; 8]> = smallvec::smallvec![false; sb.ops.len()];
            let subset = sa.ops.iter().all(|(op_a, args_a, layer_a)| {
                for (j, (op_b, args_b, layer_b)) in sb.ops.iter().enumerate() {
                    if !used[j]
                        && *layer_a <= *layer_b
                        && effect_ops_equal(egraph, *op_a, args_a, *op_b, args_b)
                    {
                        used[j] = true;
                        return true;
                    }
                }
                false
            });
            if subset {
                eff_sub_adj.entry(a).or_default().insert(b);
            }
        }
    }

    transitive_close(&mut eff_sub_adj, budget)?;

    for &(a, b, truth) in &constraints.effect_subsets {
        if !truth {
            continue;
        }
        budget.tick()?;
        let sa = &eff_summaries[&egraph.find(a)];
        let sb = &eff_summaries[&egraph.find(b)];
        if sb.tail_closed {
            for (op_a, args_a, _) in &sa.ops {
                let provably_absent = sb.ops.iter().all(|(op_b, args_b, _)| {
                    effect_ops_provably_distinct(egraph, *op_a, args_a, *op_b, args_b)
                });
                if provably_absent {
                    return Ok(RowStatus::Conflict);
                }
            }
            // If `sa` stacks more EUF-equal layers of a single op class than closed `sb`
            // can possibly supply (even after merging all non-distinct entries in `sb`),
            // `sa ⊆ sb` is impossible. Note: do NOT conflict solely on `layer_a > layer_b`
            // when `sa`'s lower layer may turn out distinct from `op_a` (allowing compression).
            for (op_a, args_a, _) in &sa.ops {
                let required_layers = sa
                    .ops
                    .iter()
                    .filter(|(d, a_args, _)| effect_ops_equal(egraph, *op_a, args_a, *d, a_args))
                    .count();
                let compatible_in_b = sb
                    .ops
                    .iter()
                    .filter(|(d, b_args, _)| {
                        !effect_ops_provably_distinct(egraph, *op_a, args_a, *d, b_args)
                    })
                    .count();
                if required_layers > compatible_in_b {
                    return Ok(RowStatus::Conflict);
                }
            }
        }
    }

    for &(a, b) in &neg_eff_subsets {
        budget.tick()?;
        if eff_sub_adj.get(&a).is_some_and(|s| s.contains(&b)) {
            return Ok(RowStatus::Conflict);
        }
    }

    // Known effect memberships propagated along `eff_sub_adj`.
    let mut known_eff_members: BTreeMap<NodeId, Vec<(DeclId, SmallVec<[NodeId; 2]>)>> =
        BTreeMap::new();
    for (&node, summary) in &eff_summaries {
        known_eff_members
            .entry(node)
            .or_default()
            .extend(summary.ops.iter().map(|(d, a, _)| (*d, a.clone())));
    }
    for (row, op, args) in &pos_eff_contains {
        known_eff_members
            .entry(*row)
            .or_default()
            .push((*op, args.clone()));
    }
    for &src in &eff_list {
        let src_ops = known_eff_members.get(&src).cloned().unwrap_or_default();
        if let Some(targets) = eff_sub_adj.get(&src) {
            for &dst in targets {
                budget.tick()?;
                let entry = known_eff_members.entry(dst).or_default();
                for (op, args) in &src_ops {
                    if !entry
                        .iter()
                        .any(|(o, a)| effect_ops_equal(egraph, *o, a, *op, args))
                    {
                        entry.push((*op, args.clone()));
                    }
                }
            }
        }
    }

    for (row, ops) in &known_eff_members {
        let Some(summary) = eff_summaries.get(row) else {
            continue;
        };
        if summary.tail_closed {
            for (op, args) in ops {
                budget.tick()?;
                let provably_absent = summary.ops.iter().all(|(op_b, args_b, _)| {
                    effect_ops_provably_distinct(egraph, *op, args, *op_b, args_b)
                });
                if provably_absent {
                    return Ok(RowStatus::Conflict);
                }
            }
        }
    }

    for (row, op, args) in &neg_eff_contains {
        budget.tick()?;
        if let Some(members) = known_eff_members.get(row) {
            if members
                .iter()
                .any(|(o, a)| effect_ops_equal(egraph, *o, a, *op, args))
            {
                return Ok(RowStatus::Conflict);
            }
        }
    }

    for &(a, b) in &pos_eff_disjoints {
        budget.tick()?;
        let empty = Vec::new();
        let oa = known_eff_members.get(&a).unwrap_or(&empty);
        let ob = known_eff_members.get(&b).unwrap_or(&empty);
        for (op_a, args_a) in oa {
            if ob
                .iter()
                .any(|(op_b, args_b)| effect_ops_equal(egraph, *op_a, args_a, *op_b, args_b))
            {
                return Ok(RowStatus::Conflict);
            }
        }
        for &(na, nb) in &neg_eff_disjoints {
            let sub_direct = eff_sub_adj.get(&na).is_some_and(|s| s.contains(&a))
                && eff_sub_adj.get(&nb).is_some_and(|s| s.contains(&b));
            let sub_sym = eff_sub_adj.get(&na).is_some_and(|s| s.contains(&b))
                && eff_sub_adj.get(&nb).is_some_and(|s| s.contains(&a));
            if sub_direct || sub_sym {
                return Ok(RowStatus::Conflict);
            }
        }
    }

    for &(a, b) in &neg_eff_disjoints {
        budget.tick()?;
        let sa = &eff_summaries[&a];
        let sb = &eff_summaries[&b];
        if sa.tail_closed && sb.tail_closed {
            let all_distinct = sa.ops.iter().all(|(op_a, args_a, _)| {
                sb.ops.iter().all(|(op_b, args_b, _)| {
                    effect_ops_provably_distinct(egraph, *op_a, args_a, *op_b, args_b)
                })
            });
            if all_distinct {
                return Ok(RowStatus::Conflict);
            }
        }
    }

    Ok(RowStatus::Consistent {
        error_subset_adj: err_sub_adj,
        implied_unions,
    })
}

fn has_provably_absent_error_label(
    egraph: &EGraph,
    src_labels: &BTreeSet<NodeId>,
    dst_labels: &BTreeSet<NodeId>,
) -> bool {
    src_labels
        .iter()
        .any(|&sl| has_provably_absent_error_label_single(egraph, sl, dst_labels))
}

fn has_provably_absent_error_label_single(
    egraph: &EGraph,
    label: NodeId,
    dst_labels: &BTreeSet<NodeId>,
) -> bool {
    dst_labels
        .iter()
        .all(|&dl| egraph.are_provably_distinct(label, dl))
}

fn transitive_close(
    adj: &mut BTreeMap<NodeId, BTreeSet<NodeId>>,
    budget: &mut Budget,
) -> Result<(), QueryOutcome> {
    let nodes: Vec<NodeId> = adj.keys().copied().collect();
    for &k in &nodes {
        let k_targets: Vec<NodeId> = adj
            .get(&k)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default();
        if k_targets.is_empty() {
            continue;
        }
        for &i in &nodes {
            budget.tick()?;
            if adj.get(&i).is_some_and(|s| s.contains(&k)) {
                adj.entry(i).or_default().extend(k_targets.iter().copied());
            }
        }
    }
    Ok(())
}

#[allow(dead_code)]
fn _pool_ref_check(_pool: &SemanticPool) {}
