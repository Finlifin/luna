//! A19 `PredicateCall(def, args, deps)` admitted executable-predicate atom
//! (`docs/type/propositional-constraints/atoms.md`).
//!
//! Supports:
//! - EUF congruence: `args_i == args'_i` for all `i` implies
//!   `PredicateCall(def, args) <=> PredicateCall(def, args')`.
//! - Optional bounded unfolding of rules registered via
//!   `DeclarationTheory::register_predicate_rule`.
//! - Unregistered or depth-capped predicates remain `Unknown`, never `False`.
use super::*;
use std::collections::BTreeMap;
use std::fmt;

pub(crate) const MAX_UNFOLD_DEPTH: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PredicateCallQuery {
    pub definition: DeclarationId,
    pub arguments: Vec<Term>,
    pub dependencies: Vec<DeclarationId>,
}

impl PredicateCallQuery {
    pub fn validate(&self, scope: &[Vec<Sort>], theory: &DeclarationTheory) -> Result<(), String> {
        for arg in &self.arguments {
            arg.check_scope(scope)
                .map_err(|e| format!("invalid PredicateCall argument: {e:?}"))?;
        }
        if let Some(rule) = theory.predicate_rules.get(&self.definition)
            && self.arguments.len() != rule.parameters.len()
        {
            return Err(format!(
                "PredicateCall expected {} arguments, got {}",
                rule.parameters.len(),
                self.arguments.len()
            ));
        }
        Ok(())
    }
}

impl fmt::Display for PredicateCallQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(predicate-call {}", self.definition)?;
        for arg in &self.arguments {
            write!(f, " {arg}")?;
        }
        if !self.dependencies.is_empty() {
            f.write_str(" (dependencies")?;
            for dep in &self.dependencies {
                write!(f, " {dep}")?;
            }
            f.write_str(")")?;
        }
        f.write_str(")")
    }
}

/// Deterministically unfold registered `PredicateCall` atoms up to `MAX_UNFOLD_DEPTH`.
/// Unregistered calls and calls reaching the depth cap remain intact as `Formula::PredicateCall`.
pub(crate) fn unfold_formula(
    formula: &Formula,
    theory: &DeclarationTheory,
    scope: &[Vec<Sort>],
    fuel: &mut usize,
) -> Result<Formula, UnknownReason> {
    if theory.predicate_rules.is_empty() {
        return Ok(formula.clone());
    }
    unfold_at(formula, theory, scope, 0, fuel)
}

fn unfold_at(
    formula: &Formula,
    theory: &DeclarationTheory,
    scope: &[Vec<Sort>],
    unfold_depth: usize,
    fuel: &mut usize,
) -> Result<Formula, UnknownReason> {
    *fuel = fuel.checked_sub(1).ok_or(UnknownReason::BudgetExhausted)?;
    match formula {
        Formula::PredicateCall(query) => {
            if unfold_depth >= MAX_UNFOLD_DEPTH || query.validate(scope, theory).is_err() {
                return Ok(formula.clone());
            }
            let Some(rule) = theory.predicate_rules.get(&query.definition) else {
                return Ok(formula.clone());
            };
            let Some(instantiated) =
                instantiate_formula(&rule.body, &rule.parameters, &query.arguments, scope, fuel)?
            else {
                return Ok(formula.clone());
            };
            unfold_at(&instantiated, theory, scope, unfold_depth + 1, fuel)
        }
        Formula::Not(inner) => Ok(Formula::Not(Box::new(unfold_at(
            inner,
            theory,
            scope,
            unfold_depth,
            fuel,
        )?))),
        Formula::And(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(unfold_at(item, theory, scope, unfold_depth, fuel)?);
            }
            Ok(Formula::And(out))
        }
        Formula::Or(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(unfold_at(item, theory, scope, unfold_depth, fuel)?);
            }
            Ok(Formula::Or(out))
        }
        other => Ok(other.clone()),
    }
}

fn instantiate_term(
    term: &Term,
    parameters: &[nir::DeclarationParameter],
    arguments: &[Term],
    scope: &[Vec<Sort>],
) -> Option<Term> {
    if parameters.is_empty() {
        return Some(term.clone());
    }
    term.instantiate_parameters_in_scope(parameters, arguments, scope)
        .ok()
}

fn instantiate_integer_term(
    term: &IntegerTerm,
    parameters: &[nir::DeclarationParameter],
    arguments: &[Term],
) -> Option<IntegerTerm> {
    let Some(var) = term.variable else {
        return Some(term.clone());
    };
    let Some(pos) = parameters.iter().position(|p| p.declaration == var) else {
        return Some(term.clone());
    };
    match &arguments[pos] {
        Term::Integer(n) => {
            let val = n.to_i128().ok()?;
            Some(IntegerTerm {
                variable: None,
                offset: term.offset.checked_add(val)?,
            })
        }
        Term::Rigid { declaration, .. } => Some(IntegerTerm {
            variable: Some(*declaration),
            offset: term.offset,
        }),
        _ => None,
    }
}

fn instantiate_pattern(
    pattern: &nir::MatchPattern,
    parameters: &[nir::DeclarationParameter],
    arguments: &[Term],
    scope: &[Vec<Sort>],
    fuel: &mut usize,
) -> Result<Option<nir::MatchPattern>, UnknownReason> {
    *fuel = fuel.checked_sub(1).ok_or(UnknownReason::BudgetExhausted)?;
    Ok(match pattern {
        nir::MatchPattern::Wild => Some(nir::MatchPattern::Wild),
        nir::MatchPattern::Head(h) => Some(nir::MatchPattern::Head(*h)),
        nir::MatchPattern::Exact(t) => {
            instantiate_term(t, parameters, arguments, scope).map(nir::MatchPattern::Exact)
        }
        nir::MatchPattern::Tuple(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(inst) = instantiate_pattern(item, parameters, arguments, scope, fuel)?
                else {
                    return Ok(None);
                };
                out.push(inst);
            }
            Some(nir::MatchPattern::Tuple(out))
        }
        nir::MatchPattern::Or(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(inst) = instantiate_pattern(item, parameters, arguments, scope, fuel)?
                else {
                    return Ok(None);
                };
                out.push(inst);
            }
            Some(nir::MatchPattern::Or(out))
        }
    })
}

fn instantiate_formula(
    formula: &Formula,
    parameters: &[nir::DeclarationParameter],
    arguments: &[Term],
    scope: &[Vec<Sort>],
    fuel: &mut usize,
) -> Result<Option<Formula>, UnknownReason> {
    *fuel = fuel.checked_sub(1).ok_or(UnknownReason::BudgetExhausted)?;
    let inst = |t: &Term| instantiate_term(t, parameters, arguments, scope);
    match formula {
        Formula::Matches(q) => {
            let Some(subject) = inst(&q.subject) else {
                return Ok(None);
            };
            let Some(pattern) =
                instantiate_pattern(&q.pattern, parameters, arguments, scope, fuel)?
            else {
                return Ok(None);
            };
            return Ok(Some(Formula::Matches(MatchesQuery {
                domain: q.domain,
                subject,
                pattern,
            })));
        }
        Formula::Not(inner) => {
            let Some(i) = instantiate_formula(inner, parameters, arguments, scope, fuel)? else {
                return Ok(None);
            };
            return Ok(Some(Formula::Not(Box::new(i))));
        }
        Formula::And(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(i) = instantiate_formula(item, parameters, arguments, scope, fuel)? else {
                    return Ok(None);
                };
                out.push(i);
            }
            return Ok(Some(Formula::And(out)));
        }
        Formula::Or(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(i) = instantiate_formula(item, parameters, arguments, scope, fuel)? else {
                    return Ok(None);
                };
                out.push(i);
            }
            return Ok(Some(Formula::Or(out)));
        }
        _ => {}
    }
    let atomic = (|| -> Option<Formula> {
        Some(match formula {
            Formula::True => Formula::True,
            Formula::False => Formula::False,
            Formula::Equal(Equality(a, b)) => Formula::Equal(Equality(inst(a)?, inst(b)?)),
            Formula::IntLe(q) => Formula::IntLe(IntLe {
                left: instantiate_integer_term(&q.left, parameters, arguments)?,
                right: instantiate_integer_term(&q.right, parameters, arguments)?,
            }),
            Formula::IntCongruent(q) => Formula::IntCongruent(IntCongruent {
                term: instantiate_integer_term(&q.term, parameters, arguments)?,
                remainder: q.remainder,
                modulus: q.modulus,
            }),
            Formula::Kind(q) => Formula::Kind(KindQuery {
                ty: inst(&q.ty)?,
                kind: q.kind,
            }),
            Formula::NotSized(q) => Formula::NotSized(NotSizedQuery { ty: inst(&q.ty)? }),
            Formula::InUniverse(q) => Formula::InUniverse(UniverseQuery {
                ty: inst(&q.ty)?,
                universe: q.universe,
            }),
            Formula::Qualified(q) => Formula::Qualified(QualifiedQuery {
                ty: inst(&q.ty)?,
                qualifier: q.qualifier,
            }),
            Formula::HasSlot(q) => Formula::HasSlot(SlotQuery {
                ty: inst(&q.ty)?,
                slot: q.slot.clone(),
            }),
            Formula::HasHeadShape(q) => Formula::HasHeadShape(HeadShapeQuery {
                ty: inst(&q.ty)?,
                head: q.head,
            }),
            Formula::HasField(q) => Formula::HasField(HasFieldQuery {
                ty: inst(&q.ty)?,
                field: inst(&q.field)?,
            }),
            Formula::Compatible(q) => Formula::Compatible(CompatibleQuery {
                domain: q.domain,
                left: inst(&q.left)?,
                right: inst(&q.right)?,
            }),
            Formula::Subtype(q) => Formula::Subtype(SubtypeQuery {
                sub: inst(&q.sub)?,
                sup: inst(&q.sup)?,
            }),
            Formula::BvUnsignedLe(q) => Formula::BvUnsignedLe(BvUnsignedLeQuery {
                left: inst(&q.left)?,
                right: inst(&q.right)?,
                width: q.width,
            }),
            Formula::BvSignedLe(q) => Formula::BvSignedLe(BvSignedLeQuery {
                left: inst(&q.left)?,
                right: inst(&q.right)?,
                width: q.width,
            }),
            Formula::RowContains(q) => {
                let row = inst(&q.row)?;
                let label = match &q.label {
                    RowLabel::Error(ty) => RowLabel::Error(inst(ty)?),
                    RowLabel::Effect(op) => RowLabel::Effect(nir::effects::Operation {
                        declaration: op.declaration,
                        arguments: op.arguments.iter().map(inst).collect::<Option<Vec<_>>>()?,
                    }),
                };
                Formula::RowContains(RowContainsQuery {
                    kind: q.kind,
                    row,
                    label,
                })
            }
            Formula::RowSubset(q) => Formula::RowSubset(RowSubsetQuery {
                kind: q.kind,
                left: inst(&q.left)?,
                right: inst(&q.right)?,
            }),
            Formula::RowDisjoint(q) => Formula::RowDisjoint(RowDisjointQuery {
                kind: q.kind,
                left: inst(&q.left)?,
                right: inst(&q.right)?,
            }),
            Formula::Trait(q) => Formula::Trait(TraitQuery {
                interface: q.interface,
                subject: inst(&q.subject)?,
                arguments: q.arguments.iter().map(inst).collect::<Option<Vec<_>>>()?,
            }),
            Formula::PredicateCall(q) => Formula::PredicateCall(PredicateCallQuery {
                definition: q.definition,
                arguments: q.arguments.iter().map(inst).collect::<Option<Vec<_>>>()?,
                dependencies: q.dependencies.clone(),
            }),
            Formula::Matches(_) | Formula::Not(_) | Formula::And(_) | Formula::Or(_) => {
                unreachable!()
            }
        })
    })();
    Ok(atomic)
}

impl Search<'_> {
    /// Enforce EUF congruence for remaining (unregistered or depth-capped) A19 `PredicateCall` atoms.
    pub(super) fn check_predicate_call_atoms(
        &mut self,
        classes: &Classes,
        assignment: &[Option<bool>],
    ) -> Result<bool, UnknownReason> {
        let mut truths: BTreeMap<(DeclarationId, Vec<usize>), bool> = BTreeMap::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let (Atom::PredicateCall(query), Some(truth)) = (atom, value) else {
                continue;
            };
            let mut arg_roots = Vec::with_capacity(query.arguments.len());
            for arg in &query.arguments {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                arg_roots.push(classes.root(self.terms.ids[arg]));
            }
            if truths
                .insert((query.definition, arg_roots), *truth)
                .is_some_and(|old| old != *truth)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
