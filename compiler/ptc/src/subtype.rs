//! A09 `Subtype(A, B)` directional subtyping relation
//! (`docs/type/propositional-constraints/atoms.md`).
//!
//! Rules:
//! - Reflexive (`A <: A`), transitive, and `Eq(A, B) => Subtype(A, B)`.
//! - `Never <: T` for all types `T`.
//! - `T <: ?T` (and transitive optional wrapping on `sup`, never covariance `?A <: ?B`).
//! - `T <: !E T` and `!R1 T1 <: !R2 T2` when `T1 == T2` and `RowSubset(R1, R2)` holds.
//! - `PureFunction(f) <: f`.
//! - Concrete incompatible types (including integer conversions like `u8 <: u32`) refute.
//! - No unsound covariance.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SubtypeQuery {
    pub sub: Term,
    pub sup: Term,
}

impl SubtypeQuery {
    pub fn validate(&self, scope: &[Vec<Sort>]) -> Result<(), String> {
        for (role, term) in [("Subtype sub", &self.sub), ("Subtype sup", &self.sup)] {
            if term.sort() != Sort::Type {
                return Err(format!("{role} requires a Type term"));
            }
            term.check_scope(scope)
                .map_err(|e| format!("invalid {role}: {e:?}"))?;
        }
        Ok(())
    }
}

/// Evaluate closed concrete subtyping for model validation.
pub(crate) fn eval_model(
    sub: &Term,
    sup: &Term,
    theory: &DeclarationTheory,
    fuel: &std::cell::Cell<usize>,
) -> Option<bool> {
    let nominal = &theory.constructors.nominal_constructors;
    if !closed_type(sub, nominal) || !closed_type(sup, nominal) {
        return None;
    }
    let ctx = theory.clone().into_context();
    eval_closed(&ctx, sub, sup, fuel, 0)
}

fn eval_closed(
    ctx: &Context,
    sub: &Term,
    sup: &Term,
    fuel: &std::cell::Cell<usize>,
    depth: usize,
) -> Option<bool> {
    if depth >= 64 {
        return None;
    }
    let next = fuel.get().checked_sub(1)?;
    fuel.set(next);

    if sub == sup {
        return Some(true);
    }
    if matches!(sub, Term::Primitive(Primitive::Never)) {
        return Some(true);
    }
    // Strip outer `PureFunction` on `sub`: `PureFunction(f) <: f <: sup`.
    if let Term::PureFunction(inner) = sub
        && eval_closed(ctx, inner, sup, fuel, depth + 1) == Some(true)
    {
        return Some(true);
    }
    // Strip outer `Optional` on `sup`: `sub <: inner => sub <: ?inner`.
    if let Term::Optional(inner) = sup
        && eval_closed(ctx, sub, inner, fuel, depth + 1) == Some(true)
    {
        return Some(true);
    }
    // Error result widening & lifting:
    // - `T <: !E T` (and transitively `sub <: result => sub <: !E result` when `sub` is not an ErrorResult)
    // - `!R1 T1 <: !R2 T2` when `T1 == T2` and `R1 ⊆ R2`.
    if let Term::ErrorResult {
        errors: sup_errors,
        result: sup_result,
    } = sup
    {
        if sup_errors.is_empty() {
            return eval_closed(ctx, sub, sup_result, fuel, depth + 1);
        }
        if let Term::ErrorResult {
            errors: sub_errors,
            result: sub_result,
        } = sub
        {
            if sub_errors.is_empty() {
                return eval_closed(ctx, sub_result, sup, fuel, depth + 1);
            }
            if sub_result == sup_result
                && rows::eval_model_row_subset(rows::RowKind::Error, sub, sup, fuel) == Some(true)
            {
                return Some(true);
            }
            return Some(false);
        }
        if eval_closed(ctx, sub, sup_result, fuel, depth + 1) == Some(true) {
            return Some(true);
        }
        return Some(false);
    }
    if let Term::ErrorResult { errors, result } = sub {
        if errors.is_empty() {
            return eval_closed(ctx, result, sup, fuel, depth + 1);
        }
        return Some(false);
    }
    // For any other closed concrete pair not matched by the positive rules above:
    // conversions (e.g. u8 -> u32) and container covariance (?A -> ?B, *A -> *B) are NOT subtyping.
    if is_concrete_non_opaque_type(ctx, sub) && is_concrete_non_opaque_type(ctx, sup) {
        return Some(false);
    }
    None
}

fn is_concrete_non_opaque_type(ctx: &Context, ty: &Term) -> bool {
    constructor(ty).is_some()
        || matches!(
            ty,
            Term::Primitive(_)
                | Term::Record(_)
                | Term::Function { .. }
                | Term::Closure { .. }
                | Term::ErrorResult { .. }
                | Term::Computation { .. }
        )
        || ctx.is_builtin_normal_type(ty)
}

impl Search<'_> {
    /// Evaluate structural subtyping between two EUF class roots without assuming
    /// any unsound covariance or implicit conversions.
    fn evaluate_structural_subtype(
        &mut self,
        sub_root: usize,
        sup_root: usize,
        classes: &Classes,
        assignment: &[Option<bool>],
        row_subset_adj: &BTreeMap<usize, Vec<usize>>,
        depth: usize,
    ) -> Result<Option<bool>, UnknownReason> {
        if depth >= 32 {
            return Ok(None);
        }
        self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
        if sub_root == sup_root {
            return Ok(Some(true));
        }

        let sub_members = classes.ordered_members(sub_root, &mut self.steps)?;
        let sup_members = classes.ordered_members(sup_root, &mut self.steps)?;

        // 1. `Never <: T` for all T.
        for &sid in &sub_members {
            if matches!(self.terms.nodes[sid], Term::Primitive(Primitive::Never)) {
                return Ok(Some(true));
            }
        }

        // 2. `PureFunction(f) <: sup` when `f <: sup`.
        for &sid in &sub_members {
            if let Term::PureFunction(inner) = &self.terms.nodes[sid]
                && let Some(&inner_id) = self.terms.ids.get(inner.as_ref())
            {
                let inner_root = classes.root(inner_id);
                if self.evaluate_structural_subtype(
                    inner_root,
                    sup_root,
                    classes,
                    assignment,
                    row_subset_adj,
                    depth + 1,
                )? == Some(true)
                {
                    return Ok(Some(true));
                }
            }
        }

        // 3. `sub <: Optional(inner)` when `sub <: inner` (includes `T <: ?T`, `T <: ??T`).
        //    Does NOT grant `?A <: ?B` covariance!
        for &tid in &sup_members {
            if let Term::Optional(inner) = &self.terms.nodes[tid]
                && let Some(&inner_id) = self.terms.ids.get(inner.as_ref())
            {
                let inner_root = classes.root(inner_id);
                if self.evaluate_structural_subtype(
                    sub_root,
                    inner_root,
                    classes,
                    assignment,
                    row_subset_adj,
                    depth + 1,
                )? == Some(true)
                {
                    return Ok(Some(true));
                }
            }
        }

        // 4. Error result rules:
        //    - `T <: !E T` (and transitively `sub <: result` when `sub` is not an ErrorResult)
        //    - `!R1 T1 <: !R2 T2` when `T1 == T2` and `RowSubset(R1, R2)` holds.
        let sub_err_member = sub_members.iter().copied().find(|&id| {
            matches!(&self.terms.nodes[id], Term::ErrorResult { errors, .. } if !errors.is_empty())
        });
        let sup_err_member = sup_members.iter().copied().find(|&id| {
            matches!(&self.terms.nodes[id], Term::ErrorResult { errors, .. } if !errors.is_empty())
        });

        if let Some(sup_eid) = sup_err_member {
            if let Some(sub_eid) = sub_err_member {
                // Both are non-empty ErrorResults: require same result payload AND RowSubset(sub, sup).
                if let (Some((sub_labels, sub_tail)), Some((sup_labels, sup_tail))) = (
                    self.error_result_view(sub_eid, classes)?,
                    self.error_result_view(sup_eid, classes)?,
                ) {
                    if sub_tail == sup_tail {
                        let subset_by_labels =
                            sub_labels.iter().all(|label| sup_labels.contains(label));
                        let subset_by_assumed =
                            reaches(sub_root, sup_root, row_subset_adj, &mut self.steps)?;
                        if subset_by_labels || subset_by_assumed {
                            return Ok(Some(true));
                        }
                        // Check if any label in sub is provably absent from closed sup.
                        let sup_tail_closed = self.is_closed_non_error_root(sup_tail, classes)?;
                        if sup_tail_closed {
                            for &sl in &sub_labels {
                                let mut absent = true;
                                for &tl in &sup_labels {
                                    if sl == tl
                                        || !self.distinct_type_classes(
                                            sl,
                                            tl,
                                            classes,
                                            assignment,
                                            &mut BTreeSet::new(),
                                            0,
                                        )?
                                    {
                                        absent = false;
                                        break;
                                    }
                                }
                                if absent {
                                    return Ok(Some(false));
                                }
                            }
                        }
                    } else if self.distinct_type_classes(
                        sub_tail,
                        sup_tail,
                        classes,
                        assignment,
                        &mut BTreeSet::new(),
                        0,
                    )? {
                        return Ok(Some(false));
                    }
                }
                return Ok(None);
            } else {
                // `sub` is not an ErrorResult (or not known to be one):
                // If `sub <: sup_tail`, then `sub <: !E sup_tail` holds.
                if let Some((_, sup_tail)) = self.error_result_view(sup_eid, classes)? {
                    if self.evaluate_structural_subtype(
                        sub_root,
                        sup_tail,
                        classes,
                        assignment,
                        row_subset_adj,
                        depth + 1,
                    )? == Some(true)
                    {
                        return Ok(Some(true));
                    }
                    // If `sub` is concrete and provably not a subtype of `sup_tail`
                    // (and cannot be an ErrorResult), refute.
                    let sub_is_non_err_concrete = sub_members.iter().any(|&sid| {
                        is_concrete_non_opaque_type(self.context, &self.terms.nodes[sid])
                            && !matches!(self.terms.nodes[sid], Term::ErrorResult { .. })
                    });
                    if sub_is_non_err_concrete
                        && self.evaluate_structural_subtype(
                            sub_root,
                            sup_tail,
                            classes,
                            assignment,
                            row_subset_adj,
                            depth + 1,
                        )? == Some(false)
                    {
                        return Ok(Some(false));
                    }
                }
                return Ok(None);
            }
        }

        // If `sub` is a non-empty ErrorResult and `sup` is a concrete non-ErrorResult non-Optional type, refute.
        if sub_err_member.is_some() {
            let sup_non_err_non_opt = sup_members.iter().any(|&tid| {
                let t = &self.terms.nodes[tid];
                is_concrete_non_opaque_type(self.context, t)
                    && !matches!(t, Term::Optional(_) | Term::ErrorResult { .. })
            });
            if sup_non_err_non_opt {
                return Ok(Some(false));
            }
            return Ok(None);
        }

        // 5. Concrete refutation when both sides have concrete non-opaque heads and no positive rule applies.
        //    Careful: if `sup` is `Optional(inner)`, only refute if `sub <: inner` is provably false AND `sub != sup`!
        //    If `sub` is `PureFunction(inner)`, only refute if `inner <: sup` is provably false AND `sub != sup`!
        for &sid in &sub_members {
            let ta = &self.terms.nodes[sid];
            if !is_concrete_non_opaque_type(self.context, ta) {
                continue;
            }
            for &tid in &sup_members {
                let tb = &self.terms.nodes[tid];
                if !is_concrete_non_opaque_type(self.context, tb) {
                    continue;
                }
                if self.concrete_pair_provably_not_subtype(
                    ta,
                    tb,
                    sub_root,
                    sup_root,
                    classes,
                    assignment,
                    row_subset_adj,
                    depth,
                )? {
                    return Ok(Some(false));
                }
            }
        }

        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn concrete_pair_provably_not_subtype(
        &mut self,
        ta: &Term,
        tb: &Term,
        sub_root: usize,
        sup_root: usize,
        classes: &Classes,
        assignment: &[Option<bool>],
        row_subset_adj: &BTreeMap<usize, Vec<usize>>,
        depth: usize,
    ) -> Result<bool, UnknownReason> {
        if matches!(ta, Term::Primitive(Primitive::Never)) {
            return Ok(false);
        }
        // `PureFunction(f) <: tb` could hold if `f <: tb`.
        if let Term::PureFunction(inner) = ta {
            if let Some(&inner_id) = self.terms.ids.get(inner.as_ref()) {
                let inner_root = classes.root(inner_id);
                if self.evaluate_structural_subtype(
                    inner_root,
                    sup_root,
                    classes,
                    assignment,
                    row_subset_adj,
                    depth + 1,
                )? != Some(false)
                {
                    return Ok(false);
                }
            } else {
                return Ok(false);
            }
        }
        // `ta <: Optional(inner)` could hold if `ta <: inner` OR `ta == Optional(inner)`.
        if let Term::Optional(inner) = tb {
            if let Some(&inner_id) = self.terms.ids.get(inner.as_ref()) {
                let inner_root = classes.root(inner_id);
                if self.evaluate_structural_subtype(
                    sub_root,
                    inner_root,
                    classes,
                    assignment,
                    row_subset_adj,
                    depth + 1,
                )? != Some(false)
                {
                    return Ok(false);
                }
            } else {
                return Ok(false);
            }
        }
        // Check distinctness between `ta` and `tb`: if they are provably unequal
        // (and neither PureFunction-stripping nor Optional-stripping can succeed),
        // then `ta <: tb` is false! (Includes `u8 <: u32`, `u32 <: bool`, `?u8 <: ?u32`,
        // `?Never <: ?u32`, `*Never <: *u32`, `Tuple(Never) <: Tuple(u32)`, `f <: PureFunction(f)`).
        if self.context.distinct_outer_types(ta, tb) {
            return Ok(true);
        }
        if self.distinct_type_classes(
            sub_root,
            sup_root,
            classes,
            assignment,
            &mut BTreeSet::new(),
            0,
        )? {
            return Ok(true);
        }
        // Also handle concrete compound types with distinct components (e.g. Function, Record, PureFunction).
        match (ta, tb) {
            (Term::Optional(a), Term::Optional(b)) | (Term::Pointer(a), Term::Pointer(b)) => {
                if let (Some(&ia), Some(&ib)) = (
                    self.terms.ids.get(a.as_ref()),
                    self.terms.ids.get(b.as_ref()),
                ) {
                    return self.distinct_type_classes(
                        classes.root(ia),
                        classes.root(ib),
                        classes,
                        assignment,
                        &mut BTreeSet::new(),
                        0,
                    );
                }
            }
            (
                Term::Function {
                    parameters: p1,
                    result: r1,
                },
                Term::Function {
                    parameters: p2,
                    result: r2,
                },
            ) => {
                if p1.len() != p2.len() {
                    return Ok(true);
                }
                if let (Some(&ir1), Some(&ir2)) = (
                    self.terms.ids.get(r1.as_ref()),
                    self.terms.ids.get(r2.as_ref()),
                ) && self.distinct_type_classes(
                    classes.root(ir1),
                    classes.root(ir2),
                    classes,
                    assignment,
                    &mut BTreeSet::new(),
                    0,
                )? {
                    return Ok(true);
                }
                for (a, b) in p1.iter().zip(p2) {
                    if a.sort != b.sort {
                        return Ok(true);
                    }
                    if let (Some(&ia), Some(&ib)) =
                        (self.terms.ids.get(&a.ty), self.terms.ids.get(&b.ty))
                        && self.distinct_type_classes(
                            classes.root(ia),
                            classes.root(ib),
                            classes,
                            assignment,
                            &mut BTreeSet::new(),
                            0,
                        )?
                    {
                        return Ok(true);
                    }
                }
            }
            (Term::Function { .. }, Term::PureFunction(_))
            | (Term::UnsafeFunction(_), Term::PureFunction(_)) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    fn is_closed_non_error_root(
        &mut self,
        root: usize,
        classes: &Classes,
    ) -> Result<bool, UnknownReason> {
        for index in classes.ordered_members(root, &mut self.steps)? {
            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
            let term = &self.terms.nodes[index];
            if constructor(term).is_some()
                || matches!(term, Term::Record(_))
                || self.context.is_builtin_normal_type(term)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Check consistency of all assigned A09 `Subtype` atoms:
    /// reflexivity, transitivity over assumed + structural edges, EUF congruence,
    /// `RowSubset` integration, and concrete incompatibility refutation.
    pub(super) fn check_subtype_atoms(
        &mut self,
        classes: &Classes,
        assignment: &[Option<bool>],
    ) -> Result<bool, UnknownReason> {
        let mut sub_true: Vec<(usize, usize)> = Vec::new();
        let mut sub_false: Vec<(usize, usize)> = Vec::new();
        let mut nodes: BTreeSet<usize> = BTreeSet::new();
        let mut row_subset_adj: BTreeMap<usize, Vec<usize>> = BTreeMap::new();

        for (atom, value) in self.atoms.iter().zip(assignment) {
            let Some(truth) = *value else { continue };
            match atom {
                Atom::RowSubset(query) if truth => {
                    let l = classes.root(self.terms.ids[&query.left]);
                    let r = classes.root(self.terms.ids[&query.right]);
                    row_subset_adj.entry(l).or_default().push(r);
                }
                Atom::Subtype(query) => {
                    let sub_r = classes.root(self.terms.ids[&query.sub]);
                    let sup_r = classes.root(self.terms.ids[&query.sup]);
                    nodes.insert(sub_r);
                    nodes.insert(sup_r);
                    if truth {
                        sub_true.push((sub_r, sup_r));
                    } else {
                        sub_false.push((sub_r, sup_r));
                    }
                }
                _ => {}
            }
        }

        if nodes.is_empty() {
            return Ok(true);
        }

        // Direct evaluation of every assigned Subtype atom.
        for &(sub_r, sup_r) in &sub_true {
            if self.evaluate_structural_subtype(
                sub_r,
                sup_r,
                classes,
                assignment,
                &row_subset_adj,
                0,
            )? == Some(false)
            {
                return Ok(false);
            }
        }
        for &(sub_r, sup_r) in &sub_false {
            if self.evaluate_structural_subtype(
                sub_r,
                sup_r,
                classes,
                assignment,
                &row_subset_adj,
                0,
            )? == Some(true)
            {
                return Ok(false);
            }
        }

        // Build directed subtype graph from assumed edges + structural edges among participating nodes.
        let mut adj: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &(u, v) in &sub_true {
            adj.entry(u).or_default().push(v);
        }
        let node_list: Vec<usize> = nodes.into_iter().collect();
        for &u in &node_list {
            for &v in &node_list {
                if u == v {
                    continue;
                }
                if self.evaluate_structural_subtype(
                    u,
                    v,
                    classes,
                    assignment,
                    &row_subset_adj,
                    0,
                )? == Some(true)
                {
                    adj.entry(u).or_default().push(v);
                }
            }
        }

        // 1. Check all negated subtype atoms against transitive reachability.
        for &(u, v) in &sub_false {
            if reaches(u, v, &adj, &mut self.steps)? {
                return Ok(false);
            }
        }

        // 2. Check that no transitive chain derives a concretely refuted subtype pair.
        for &start in &node_list {
            let mut visited = BTreeSet::new();
            let mut stack = vec![start];
            while let Some(curr) = stack.pop() {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                if !visited.insert(curr) {
                    continue;
                }
                if curr != start
                    && self.evaluate_structural_subtype(
                        start,
                        curr,
                        classes,
                        assignment,
                        &row_subset_adj,
                        0,
                    )? == Some(false)
                {
                    return Ok(false);
                }
                if let Some(nexts) = adj.get(&curr) {
                    stack.extend(nexts.iter().copied());
                }
            }
        }

        Ok(true)
    }
}

fn reaches(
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

impl fmt::Display for SubtypeQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(subtype {} {})", self.sub, self.sup)
    }
}
