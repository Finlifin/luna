//! A08 `Compatible(d, a, b)` partial-information compatibility predicate
//! (`docs/type/propositional-constraints/atoms.md`).
//!
//! Properties:
//! - Reflexive: `Compatible(d, a, a)` is true.
//! - Symmetric: `Compatible(d, a, b) <=> Compatible(d, b, a)`.
//! - Congruent with EUF `Eq`: `Eq(a, b) => Compatible(d, a, b)` and
//!   `Eq(a, a') /\ Eq(b, b') => (Compatible(d, a, b) <=> Compatible(d, a', b'))`.
//! - Explicitly NOT transitive: `Compatible(d, a, b) /\ Compatible(d, b, c)`
//!   does NOT imply `Compatible(d, a, c)`.
use super::*;
pub use nir::CompatibilityDomain;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CompatibleQuery {
    pub domain: CompatibilityDomain,
    pub left: Term,
    pub right: Term,
}

impl CompatibleQuery {
    pub fn validate(&self, scope: &[Vec<Sort>]) -> Result<(), String> {
        for (role, term) in [
            ("Compatible left", &self.left),
            ("Compatible right", &self.right),
        ] {
            match self.domain {
                CompatibilityDomain::Type => {
                    if term.sort() != Sort::Type {
                        return Err(format!("{role} requires a Type term in type domain"));
                    }
                }
                CompatibilityDomain::Value => {
                    if term.sort() == Sort::Type {
                        return Err(format!("{role} requires a value term in value domain"));
                    }
                }
            }
            term.check_scope(scope)
                .map_err(|e| format!("invalid {role}: {e:?}"))?;
        }
        Ok(())
    }
}

/// Check concrete incompatibility between two terms in `domain`.
/// Returns `Some(true)` if identical, `Some(false)` if concretely incompatible,
/// and `None` if open rigids / opaque heads leave compatibility undetermined.
pub(crate) fn evaluate_concrete(
    context: &Context,
    domain: CompatibilityDomain,
    left: &Term,
    right: &Term,
    fuel: &mut usize,
) -> Result<Option<bool>, UnknownReason> {
    *fuel = fuel.checked_sub(1).ok_or(UnknownReason::BudgetExhausted)?;
    if left == right {
        return Ok(Some(true));
    }
    match domain {
        CompatibilityDomain::Type => {
            if matches!(left, Term::AnyType) || matches!(right, Term::AnyType) {
                return Ok(Some(true));
            }
            if types_incompatible(context, left, right, 0) {
                Ok(Some(false))
            } else {
                Ok(None)
            }
        }
        CompatibilityDomain::Value => {
            if value_indices::distinct(left, right, fuel)? {
                Ok(Some(false))
            } else {
                Ok(None)
            }
        }
    }
}

fn types_incompatible(context: &Context, left: &Term, right: &Term, depth: usize) -> bool {
    if depth >= 32 {
        return false;
    }
    if context.distinct_outer_types(left, right) {
        return true;
    }
    match (left, right) {
        (Term::Record(a), Term::Record(b)) => {
            if a.len() != b.len() {
                return true;
            }
            let a_names: BTreeSet<&str> = a.iter().map(|(n, _)| n.as_str()).collect();
            let b_names: BTreeSet<&str> = b.iter().map(|(n, _)| n.as_str()).collect();
            if a_names != b_names {
                return true;
            }
            for (name, ty_a) in a {
                if let Some((_, ty_b)) = b.iter().find(|(n, _)| n == name)
                    && types_incompatible(context, ty_a, ty_b, depth + 1)
                {
                    return true;
                }
            }
            false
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
                return true;
            }
            if types_incompatible(context, r1, r2, depth + 1) {
                return true;
            }
            p1.iter().zip(p2).any(|(a, b)| {
                a.sort != b.sort || types_incompatible(context, &a.ty, &b.ty, depth + 1)
            })
        }
        (Term::Optional(a), Term::Optional(b))
        | (Term::Pointer(a), Term::Pointer(b))
        | (Term::Lift(a), Term::Lift(b))
        | (Term::ComptimeFunction(a), Term::ComptimeFunction(b))
        | (Term::UnsafeFunction(a), Term::UnsafeFunction(b))
        | (Term::PureFunction(a), Term::PureFunction(b)) => {
            types_incompatible(context, a, b, depth + 1)
        }
        (Term::Tuple(a), Term::Tuple(b)) => {
            a.len() != b.len()
                || a.iter()
                    .zip(b)
                    .any(|(l, r)| types_incompatible(context, l, r, depth + 1))
        }
        _ => false,
    }
}

pub(crate) fn eval_model(
    domain: CompatibilityDomain,
    left: &Term,
    right: &Term,
    theory: &DeclarationTheory,
    fuel: &std::cell::Cell<usize>,
) -> Option<bool> {
    let next = fuel.get().checked_sub(1)?;
    fuel.set(next);
    if left == right {
        return Some(true);
    }
    match domain {
        CompatibilityDomain::Type => {
            if matches!(left, Term::AnyType) || matches!(right, Term::AnyType) {
                return Some(true);
            }
            let nominal = &theory.constructors.nominal_constructors;
            if !closed_type(left, nominal) || !closed_type(right, nominal) {
                return None;
            }
            let ctx = theory.clone().into_context();
            if types_incompatible(&ctx, left, right, 0) {
                Some(false)
            } else {
                None
            }
        }
        CompatibilityDomain::Value => {
            let mut steps = fuel.get();
            let distinct = value_indices::distinct(left, right, &mut steps).ok()?;
            fuel.set(steps);
            if distinct { Some(false) } else { None }
        }
    }
}

impl Search<'_> {
    /// Enforce reflexivity, symmetry, EUF congruence, and concrete incompatibility
    /// for A08 `Compatible` atoms without adding any transitivity closure.
    pub(super) fn check_compatible_atoms(
        &mut self,
        classes: &Classes,
        assignment: &[Option<bool>],
    ) -> Result<bool, UnknownReason> {
        let mut seen: BTreeMap<(CompatibilityDomain, usize, usize), bool> = BTreeMap::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let (Atom::Compatible(query), Some(truth)) = (atom, value) else {
                continue;
            };
            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
            let ra = classes.root(self.terms.ids[&query.left]);
            let rb = classes.root(self.terms.ids[&query.right]);
            // Reflexivity & Eq => Compatible: equal classes are always compatible.
            if ra == rb {
                if !*truth {
                    return Ok(false);
                }
                continue;
            }
            let ra_members = classes.ordered_members(ra, &mut self.steps)?;
            let rb_members = classes.ordered_members(rb, &mut self.steps)?;
            // `Any` is compatible with every Type without inducing transitivity.
            let involves_any = query.domain == CompatibilityDomain::Type
                && (ra_members
                    .iter()
                    .any(|&id| matches!(self.terms.nodes[id], Term::AnyType))
                    || rb_members
                        .iter()
                        .any(|&id| matches!(self.terms.nodes[id], Term::AnyType)));
            if involves_any {
                if !*truth {
                    return Ok(false);
                }
            } else if *truth {
                // Check concrete incompatibility across EUF class members.
                for &la in &ra_members {
                    for &lb in &rb_members {
                        if evaluate_concrete(
                            self.context,
                            query.domain,
                            &self.terms.nodes[la],
                            &self.terms.nodes[lb],
                            &mut self.steps,
                        )? == Some(false)
                        {
                            return Ok(false);
                        }
                    }
                }
            }
            // Symmetry + EUF congruence (unordered pair key; explicitly NOT transitive!).
            let key = (query.domain, ra.min(rb), ra.max(rb));
            if seen.insert(key, *truth).is_some_and(|old| old != *truth) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl fmt::Display for CompatibleQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(compatible {} {} {})",
            self.domain, self.left, self.right
        )
    }
}
