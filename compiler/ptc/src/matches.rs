//! A07 `Matches(d, x, p)` structural pattern-matching predicate
//! (`docs/type/propositional-constraints/atoms.md`).
//!
//! Never produces variable bindings. Unknown inputs stay `Unknown`.
//! `Head(h)` delegates to `HasHeadShape` without propagating blindly across
//! non-structural semantic equalities.
use super::*;
pub use nir::{MatchDomain, MatchPattern};
use std::collections::BTreeSet;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MatchesQuery {
    pub domain: MatchDomain,
    pub subject: Term,
    pub pattern: MatchPattern,
}

impl MatchesQuery {
    pub fn validate(&self, scope: &[Vec<Sort>]) -> Result<(), String> {
        validate_domain_term(self.domain, &self.subject, scope, "Matches subject")?;
        validate_pattern(self.domain, &self.pattern, scope, 0)
    }

    pub fn collect_terms<'a>(&'a self, out: &mut Vec<&'a Term>) {
        out.push(&self.subject);
        collect_pattern_terms(&self.pattern, out);
    }
}

fn validate_domain_term(
    domain: MatchDomain,
    term: &Term,
    scope: &[Vec<Sort>],
    role: &str,
) -> Result<(), String> {
    match domain {
        MatchDomain::Type => {
            if term.sort() != Sort::Type {
                return Err(format!("{role} requires a Type term in type domain"));
            }
        }
        MatchDomain::Value => {
            if term.sort() == Sort::Type {
                return Err(format!("{role} requires a value term in value domain"));
            }
        }
    }
    term.check_scope(scope)
        .map_err(|e| format!("invalid {role}: {e:?}"))
}

fn validate_pattern(
    domain: MatchDomain,
    pattern: &MatchPattern,
    scope: &[Vec<Sort>],
    depth: usize,
) -> Result<(), String> {
    if depth >= 128 {
        return Err("Matches pattern depth budget exceeded".into());
    }
    match pattern {
        MatchPattern::Wild | MatchPattern::Head(_) => Ok(()),
        MatchPattern::Exact(term) => {
            validate_domain_term(domain, term, scope, "Matches exact pattern")
        }
        MatchPattern::Tuple(elements) | MatchPattern::Or(elements) => {
            for elem in elements {
                validate_pattern(domain, elem, scope, depth + 1)?;
            }
            Ok(())
        }
    }
}

pub(crate) fn collect_pattern_terms<'a>(pattern: &'a MatchPattern, out: &mut Vec<&'a Term>) {
    let mut stack = vec![pattern];
    while let Some(pat) = stack.pop() {
        match pat {
            MatchPattern::Wild | MatchPattern::Head(_) => {}
            MatchPattern::Exact(term) => out.push(term),
            MatchPattern::Tuple(items) | MatchPattern::Or(items) => {
                stack.extend(items.iter().rev());
            }
        }
    }
}

pub(crate) fn pattern_has_bound_or_hole(pattern: &MatchPattern) -> bool {
    let mut terms = Vec::new();
    collect_pattern_terms(pattern, &mut terms);
    terms.into_iter().any(term_has_bound_or_hole)
}

pub(crate) fn pattern_contains_head(pattern: &MatchPattern) -> bool {
    let mut stack = vec![pattern];
    while let Some(pat) = stack.pop() {
        match pat {
            MatchPattern::Head(_) => return true,
            MatchPattern::Wild | MatchPattern::Exact(_) => {}
            MatchPattern::Tuple(items) | MatchPattern::Or(items) => stack.extend(items),
        }
    }
    false
}

pub(crate) fn substitute_pattern(
    pattern: &MatchPattern,
    types: &BTreeMap<DeclarationId, Term>,
    bound_types: &BTreeMap<TypeBinder, Term>,
    applications: &model_applications::Applications,
    fuel: &std::cell::Cell<usize>,
    theory: &DeclarationTheory,
) -> Option<MatchPattern> {
    let next = fuel.get().checked_sub(1)?;
    fuel.set(next);
    match pattern {
        MatchPattern::Wild => Some(MatchPattern::Wild),
        MatchPattern::Head(decl) => Some(MatchPattern::Head(*decl)),
        MatchPattern::Exact(term) => {
            let sub = if term.sort() == Sort::Type {
                substitute_types(term, types, bound_types, applications, fuel, theory)?
            } else {
                model_applications::copy(term, fuel)?
            };
            Some(MatchPattern::Exact(sub))
        }
        MatchPattern::Tuple(items) => Some(MatchPattern::Tuple(
            items
                .iter()
                .map(|p| substitute_pattern(p, types, bound_types, applications, fuel, theory))
                .collect::<Option<Vec<_>>>()?,
        )),
        MatchPattern::Or(items) => Some(MatchPattern::Or(
            items
                .iter()
                .map(|p| substitute_pattern(p, types, bound_types, applications, fuel, theory))
                .collect::<Option<Vec<_>>>()?,
        )),
    }
}

/// Evaluate `Matches(domain, subject, pattern)` on closed model terms.
pub(crate) fn eval_model(
    domain: MatchDomain,
    subject: &Term,
    pattern: &MatchPattern,
    theory: &DeclarationTheory,
    fuel: &std::cell::Cell<usize>,
) -> Option<bool> {
    let next = fuel.get().checked_sub(1)?;
    fuel.set(next);
    match pattern {
        MatchPattern::Wild => Some(true),
        MatchPattern::Exact(target) => match domain {
            MatchDomain::Type => {
                let nominal = &theory.constructors.nominal_constructors;
                if !closed_type(subject, nominal) || !closed_type(target, nominal) {
                    return None;
                }
                Some(subject == target)
            }
            MatchDomain::Value => {
                if subject == target {
                    return Some(true);
                }
                let mut steps = fuel.get();
                let is_distinct = value_indices::distinct(subject, target, &mut steps).ok()?;
                fuel.set(steps);
                if is_distinct { Some(false) } else { None }
            }
        },
        MatchPattern::Head(head) => match domain {
            MatchDomain::Type => head_shape::evaluate_term(subject, *head),
            MatchDomain::Value => match subject {
                Term::NominalValue { ty, .. } => head_shape::evaluate_term(ty, *head),
                Term::Rigid { .. } | Term::Bound { .. } | Term::Hole { .. } => None,
                _ => Some(false),
            },
        },
        MatchPattern::Tuple(pats) => match domain {
            MatchDomain::Type => match subject {
                Term::Tuple(elems) => {
                    if elems.len() != pats.len() {
                        return Some(false);
                    }
                    let mut all_true = true;
                    for (elem, pat) in elems.iter().zip(pats) {
                        match eval_model(domain, elem, pat, theory, fuel) {
                            Some(false) => return Some(false),
                            Some(true) => {}
                            None => all_true = false,
                        }
                    }
                    all_true.then_some(true)
                }
                Term::Primitive(Primitive::Unit) => Some(pats.is_empty()),
                Term::NormalForm {
                    head,
                    sort: Sort::Type,
                    arguments,
                } if theory.constructors.tuple_heads.contains(head) => {
                    let elems =
                        nir::normal_forms::type_list_fields_with_layouts(arguments, &|id| {
                            theory.list_inference_heads.contains(&id)
                        })?;
                    if elems.len() != pats.len() {
                        return Some(false);
                    }
                    let mut all_true = true;
                    for (elem, pat) in elems.iter().zip(pats) {
                        match eval_model(domain, elem, pat, theory, fuel) {
                            Some(false) => return Some(false),
                            Some(true) => {}
                            None => all_true = false,
                        }
                    }
                    all_true.then_some(true)
                }
                other => {
                    let is_tuple = evaluate_kind_with_heads(
                        TypeKind::Tuple,
                        other,
                        &theory.constructors.nominal_constructors,
                        &theory.constructors.tuple_heads,
                    );
                    if is_tuple == Some(false) {
                        Some(false)
                    } else {
                        None
                    }
                }
            },
            MatchDomain::Value => match subject {
                Term::TupleValue(elems) => {
                    if elems.len() != pats.len() {
                        return Some(false);
                    }
                    let mut all_true = true;
                    for (elem, pat) in elems.iter().zip(pats) {
                        match eval_model(domain, elem, pat, theory, fuel) {
                            Some(false) => return Some(false),
                            Some(true) => {}
                            None => all_true = false,
                        }
                    }
                    all_true.then_some(true)
                }
                Term::Unit => Some(pats.is_empty()),
                Term::Bool(_)
                | Term::Char(_)
                | Term::BitVec(_)
                | Term::Integer(_)
                | Term::Float(_)
                | Term::Float16(_)
                | Term::BFloat16(_)
                | Term::Float32(_)
                | Term::Float64(_)
                | Term::String(_)
                | Term::Symbol(_)
                | Term::RecordValue(_)
                | Term::NominalValue { .. }
                | Term::OptionalValue { .. }
                | Term::ErrorValue { .. } => Some(false),
                _ => None,
            },
        },
        MatchPattern::Or(alts) => {
            let mut all_false = true;
            for alt in alts {
                match eval_model(domain, subject, alt, theory, fuel) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => all_false = false,
                }
            }
            all_false.then_some(false)
        }
    }
}

impl Search<'_> {
    pub(super) fn check_matches_atoms(
        &mut self,
        classes: &Classes,
        assignment: &[Option<bool>],
    ) -> Result<bool, UnknownReason> {
        let mut seen: Vec<(&MatchesQuery, bool)> = Vec::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let (Atom::Matches(query), Some(truth)) = (atom, value) else {
                continue;
            };
            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
            let subject_id = self.terms.ids[&query.subject];
            if let Some(actual) = self.evaluate_matches_pattern(
                query.domain,
                subject_id,
                &query.pattern,
                classes,
                assignment,
                0,
            )? && actual != *truth
            {
                return Ok(false);
            }
            for &(other, other_truth) in &seen {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                if other.domain != query.domain || other_truth == *truth {
                    continue;
                }
                // Respect `HasHeadShape` non-propagation: when a pattern contains `Head`,
                // only enforce congruence on identical subject syntax; otherwise propagate
                // across EUF equivalence classes.
                let same_subject = if pattern_contains_head(&query.pattern)
                    || pattern_contains_head(&other.pattern)
                {
                    query.subject == other.subject
                } else {
                    classes.root(self.terms.ids[&query.subject])
                        == classes.root(self.terms.ids[&other.subject])
                };
                if same_subject
                    && self.patterns_equivalent(&query.pattern, &other.pattern, classes)?
                {
                    return Ok(false);
                }
            }
            seen.push((query, *truth));
        }
        Ok(true)
    }

    fn patterns_equivalent(
        &mut self,
        left: &MatchPattern,
        right: &MatchPattern,
        classes: &Classes,
    ) -> Result<bool, UnknownReason> {
        self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
        Ok(match (left, right) {
            (MatchPattern::Wild, MatchPattern::Wild) => true,
            (MatchPattern::Head(a), MatchPattern::Head(b)) => a == b,
            (MatchPattern::Exact(a), MatchPattern::Exact(b)) => {
                match (self.terms.ids.get(a), self.terms.ids.get(b)) {
                    (Some(&ia), Some(&ib)) => classes.root(ia) == classes.root(ib),
                    _ => a == b,
                }
            }
            (MatchPattern::Tuple(a), MatchPattern::Tuple(b))
            | (MatchPattern::Or(a), MatchPattern::Or(b))
                if a.len() == b.len() =>
            {
                for (la, lb) in a.iter().zip(b) {
                    if !self.patterns_equivalent(la, lb, classes)? {
                        return Ok(false);
                    }
                }
                true
            }
            _ => false,
        })
    }

    fn evaluate_matches_pattern(
        &mut self,
        domain: MatchDomain,
        subject_id: usize,
        pattern: &MatchPattern,
        classes: &Classes,
        assignment: &[Option<bool>],
        depth: usize,
    ) -> Result<Option<bool>, UnknownReason> {
        if depth >= 128 {
            return Ok(None);
        }
        self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
        match pattern {
            MatchPattern::Wild => Ok(Some(true)),
            MatchPattern::Exact(target) => {
                let target_id = self.terms.ids[target];
                let subj_root = classes.root(subject_id);
                let target_root = classes.root(target_id);
                if subj_root == target_root {
                    return Ok(Some(true));
                }
                match domain {
                    MatchDomain::Type => {
                        if self.distinct_type_classes(
                            subj_root,
                            target_root,
                            classes,
                            assignment,
                            &mut BTreeSet::new(),
                            0,
                        )? {
                            return Ok(Some(false));
                        }
                        for sid in classes.ordered_members(subj_root, &mut self.steps)? {
                            for tid in classes.ordered_members(target_root, &mut self.steps)? {
                                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                                if self.context.distinct_outer_types(
                                    &self.terms.nodes[sid],
                                    &self.terms.nodes[tid],
                                ) {
                                    return Ok(Some(false));
                                }
                            }
                        }
                        Ok(None)
                    }
                    MatchDomain::Value => {
                        for sid in classes.ordered_members(subj_root, &mut self.steps)? {
                            for tid in classes.ordered_members(target_root, &mut self.steps)? {
                                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                                if value_indices::distinct(
                                    &self.terms.nodes[sid],
                                    &self.terms.nodes[tid],
                                    &mut self.steps,
                                )? {
                                    return Ok(Some(false));
                                }
                            }
                        }
                        Ok(None)
                    }
                }
            }
            MatchPattern::Head(head) => {
                let subject = &self.terms.nodes[subject_id];
                match domain {
                    MatchDomain::Type => {
                        if let Some(direct) = head_shape::evaluate_term(subject, *head) {
                            return Ok(Some(direct));
                        }
                        // Also respect directly assumed `HasHeadShape` on the same subject.
                        for (atom, value) in self.atoms.iter().zip(assignment) {
                            if let (Atom::HasHeadShape(hq), Some(val)) = (atom, value)
                                && hq.ty == *subject
                            {
                                if hq.head == *head {
                                    return Ok(Some(*val));
                                }
                                if *val {
                                    return Ok(Some(false));
                                }
                            }
                        }
                        // For open rigids, consult concrete non-NormalForm heads in the EUF class
                        // only if unambiguous (never propagate blindly across NF equalities).
                        if matches!(subject, Term::Rigid { .. } | Term::Bound { .. }) {
                            let root = classes.root(subject_id);
                            let mut agreed: Option<bool> = None;
                            for mid in classes.ordered_members(root, &mut self.steps)? {
                                let member = &self.terms.nodes[mid];
                                if matches!(member, Term::NormalForm { .. }) {
                                    return Ok(None);
                                }
                                if let Some(val) = head_shape::evaluate_term(member, *head) {
                                    if agreed.is_some_and(|prev| prev != val) {
                                        return Ok(None);
                                    }
                                    agreed = Some(val);
                                }
                            }
                            return Ok(agreed);
                        }
                        Ok(None)
                    }
                    MatchDomain::Value => match subject {
                        Term::NominalValue { ty, .. } => Ok(head_shape::evaluate_term(ty, *head)),
                        Term::Rigid { .. } | Term::Bound { .. } | Term::Hole { .. } => Ok(None),
                        _ => Ok(Some(false)),
                    },
                }
            }
            MatchPattern::Tuple(pats) => {
                let root = classes.root(subject_id);
                let mut result = None;
                for mid in classes.ordered_members(root, &mut self.steps)? {
                    self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                    let member = &self.terms.nodes[mid];
                    let elem_terms: Option<&[Term]> = match domain {
                        MatchDomain::Type => match member {
                            Term::Tuple(elems) => Some(elems.as_slice()),
                            Term::Primitive(Primitive::Unit) => Some(&[]),
                            _ => tuple_normal_elements(self.context, member)
                                .map(|(_, _, elems)| elems),
                        },
                        MatchDomain::Value => match member {
                            Term::TupleValue(elems) => Some(elems.as_slice()),
                            Term::Unit => Some(&[]),
                            _ => None,
                        },
                    };
                    if let Some(elems) = elem_terms {
                        if elems.len() != pats.len() {
                            return Ok(Some(false));
                        }
                        let mut all_true = true;
                        for (elem, pat) in elems.iter().zip(pats) {
                            let Some(&elem_id) = self.terms.ids.get(elem) else {
                                all_true = false;
                                continue;
                            };
                            match self.evaluate_matches_pattern(
                                domain,
                                elem_id,
                                pat,
                                classes,
                                assignment,
                                depth + 1,
                            )? {
                                Some(false) => return Ok(Some(false)),
                                Some(true) => {}
                                None => all_true = false,
                            }
                        }
                        if all_true {
                            return Ok(Some(true));
                        }
                    } else {
                        let known_non_tuple = match domain {
                            MatchDomain::Type => {
                                self.context.evaluate_kind(TypeKind::Tuple, member) == Some(false)
                            }
                            MatchDomain::Value => matches!(
                                member,
                                Term::Bool(_)
                                    | Term::Char(_)
                                    | Term::BitVec(_)
                                    | Term::Integer(_)
                                    | Term::Float(_)
                                    | Term::Float16(_)
                                    | Term::BFloat16(_)
                                    | Term::Float32(_)
                                    | Term::Float64(_)
                                    | Term::String(_)
                                    | Term::Symbol(_)
                                    | Term::RecordValue(_)
                                    | Term::NominalValue { .. }
                                    | Term::OptionalValue { .. }
                                    | Term::ErrorValue { .. }
                            ),
                        };
                        if known_non_tuple {
                            result = Some(false);
                        }
                    }
                }
                Ok(result)
            }
            MatchPattern::Or(alts) => {
                let mut all_false = true;
                for alt in alts {
                    match self.evaluate_matches_pattern(
                        domain,
                        subject_id,
                        alt,
                        classes,
                        assignment,
                        depth + 1,
                    )? {
                        Some(true) => return Ok(Some(true)),
                        Some(false) => {}
                        None => all_false = false,
                    }
                }
                Ok(all_false.then_some(false))
            }
        }
    }
}

impl fmt::Display for MatchesQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(matches {} {} {})",
            self.domain, self.subject, self.pattern
        )
    }
}
