//! Type-only applicability. These proofs do not discharge phase, package
//! coherence, associated members or runtime environment delivery obligations.
mod domain_staging;
mod eligibility;
mod replay;

use super::{
    Applicability, Candidates, Error, EvidenceError, ImplementationHead, Index, Selection,
};
use crate::InferenceTerm as I;
use crate::obligations::{Engine, State};
use crate::ptc::{Budget, Context, Formula, Outcome, Proof};
use eligibility::{eligible_alternatives, eligible_shape};
use nir::program::TypePredicate;
use nir::{DeclarationId, Sort, Term};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

/// Discharge a required Type-domain equality with shared fuel. A validated
/// counterexample or a proved disequality (when witness validation cannot
/// reify auxiliary context assumptions) denies this admission. Remaining
/// Unknown outcomes keep their reason and must not eliminate a candidate.
pub(crate) fn equivalent_domains(
    context: &Context,
    left: &Term,
    right: &Term,
    max_depth: usize,
    fuel: &mut usize,
) -> Result<bool, nir::NominalAdmissionError> {
    use nir::NominalAdmissionError as Error;
    if left.sort() != nir::Sort::Type || right.sort() != nir::Sort::Type {
        return Err("domain equality requires Type operands".into());
    }
    nir::type_computations::charge_term(left, fuel)?;
    nir::type_computations::charge_term(right, fuel)?;
    let mut budget = Budget {
        steps: *fuel,
        max_depth,
    };
    let result = context.prove_metered(Formula::equal(left.clone(), right.clone()), &mut budget);
    *fuel = budget.steps;
    match result {
        Outcome::Entailed(_) => Ok(true),
        Outcome::NotEntailed(_) => Ok(false),
        Outcome::Unknown {
            reason: crate::ptc::UnknownReason::BudgetExhausted,
            ..
        } => Err(Error::Budget),
        Outcome::Unknown {
            reason: crate::ptc::UnknownReason::UnvalidatedModel,
            ..
        } => {
            let disequality = context.prove_metered(
                Formula::equal(left.clone(), right.clone()).negate(),
                &mut budget,
            );
            *fuel = budget.steps;
            match disequality {
                Outcome::Entailed(_) => Ok(false),
                Outcome::Unknown {
                    reason: crate::ptc::UnknownReason::BudgetExhausted,
                    ..
                } => Err(Error::Budget),
                Outcome::NotEntailed(_) | Outcome::Unknown { .. } => {
                    Err(Error::Unresolved(format!(
                        "Type domain equality: {:?}",
                        crate::ptc::UnknownReason::UnvalidatedModel
                    )))
                }
                Outcome::IllFormed(reason) => Err(Error::Invalid(reason)),
            }
        }
        Outcome::Unknown { reason, .. } => Err(Error::Unresolved(format!(
            "Type domain equality: {reason:?}"
        ))),
        Outcome::IllFormed(reason) => Err(Error::Invalid(reason)),
    }
}

#[derive(Clone, Debug)]
pub struct TypeEvidence {
    pub implementation: DeclarationId,
    pub type_arguments: Vec<Term>,
    pub head_proofs: Vec<Proof>,
    pub requirement_proofs: Vec<Proof>,
    pub eligibility_proof: Option<Proof>,
}

/// A matched head is not an applicable implementation. Its instantiated
/// requirements remain explicit obligations; no implicit conversion publishes
/// its partial proof as TypeEvidence.
#[derive(Clone, Debug)]
pub struct HeadMatch {
    evidence: TypeEvidence,
    requirements: Vec<TypePredicate>,
    requirement_budget: Budget,
}

impl HeadMatch {
    pub fn type_arguments(&self) -> &[Term] {
        &self.evidence.type_arguments
    }

    pub fn requirements(&self) -> &[TypePredicate] {
        &self.requirements
    }
}

impl fmt::Display for HeadMatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(implementation-head-match (head-evidence {}) (pending-requirements",
            self.evidence
        )?;
        for requirement in &self.requirements {
            write!(f, " {requirement}")?;
        }
        f.write_str("))")
    }
}

impl ImplementationHead {
    /// Refute a closed head before reserving a full inference allowance.
    /// Opaque heads are compared by PTC, never by their spelling or layout.
    /// Generic heads need fresh inference inputs and must use normal matching.
    pub(crate) fn refute_closed_subject_metered(
        &self,
        subject: &Term,
        context: &Context,
        budget: &mut Budget,
    ) -> Result<Option<Proof>, Error> {
        if !self.type_parameters.is_empty() {
            return Ok(None);
        }
        nir::type_computations::charge_term(&self.subject, &mut budget.steps)
            .map_err(|_| Error::BudgetExhausted)?;
        nir::type_computations::charge_term(subject, &mut budget.steps)
            .map_err(|_| Error::BudgetExhausted)?;
        match context.prove_metered(
            Formula::equal(self.subject.clone(), subject.clone()).negate(),
            budget,
        ) {
            Outcome::Entailed(proof) => Ok(Some(proof)),
            Outcome::Unknown {
                reason: crate::ptc::UnknownReason::BudgetExhausted,
                ..
            } => Err(Error::BudgetExhausted),
            _ => Ok(None),
        }
    }

    fn refute_interface_arguments(
        &self,
        interface_arguments: &[Term],
        context: &Context,
        budget: &mut Budget,
    ) -> Option<Proof> {
        for (template, actual) in self.interface_arguments.iter().zip(interface_arguments) {
            if template.sort() != Sort::Type || actual.sort() != Sort::Type {
                continue;
            }
            if !context.distinct_outer_types(template, actual) {
                continue;
            }
            if let Some(candidate) =
                self.freshen_term_for_refutation(template, actual, context, budget)
            {
                if let Outcome::Entailed(proof) = context.prove_metered(
                    Formula::equal(candidate, actual.clone()).negate(),
                    budget,
                ) {
                    return Some(proof);
                }
            }
        }
        None
    }

    fn refute_subject_against_shape(
        &self,
        subject: &Term,
        shape: &Term,
        eligibility_proof: Option<&Proof>,
        context: &Context,
        budget: &mut Budget,
    ) -> Option<Proof> {
        let outer_disjoint = context.distinct_outer_types(&self.subject, shape);
        let symbolic_alternatives = eligibility_proof
            .is_some_and(|proof| eligible_alternatives(context, subject, &proof.goal))
            && eligible_shape(context, &self.subject);
        if outer_disjoint || symbolic_alternatives {
            if let Some(candidate_subject) =
                self.freshen_term_for_refutation(&self.subject, subject, context, budget)
            {
                if let Outcome::Entailed(proof) = context.prove_metered(
                    Formula::equal(candidate_subject, subject.clone()).negate(),
                    budget,
                ) {
                    return Some(proof);
                }
            }
        }
        None
    }

    /// Return whether this head's subject is provably disjoint from `subject`
    /// regardless of any interface type arguments.
    pub fn is_subject_excluded(&self, subject: &Term, context: &Context, budget: Budget) -> bool {
        let mut budget = budget;
        if self.type_parameters.is_empty() {
            return matches!(
                self.refute_closed_subject_metered(subject, context, &mut budget),
                Ok(Some(_))
            );
        }
        if subject.check_scope(context.scope()).is_err() || self.subject.check_scope(&[]).is_err() {
            return false;
        }
        let mut head_budget = budget;
        let Ok((shape, eligibility_proof)) =
            eligibility::subject_view(context, subject, budget, &mut head_budget)
        else {
            return false;
        };
        self.refute_subject_against_shape(
            subject,
            &shape,
            eligibility_proof.as_ref(),
            context,
            &mut head_budget,
        )
        .is_some()
    }

    fn refute_head_with_requirements(
        &self,
        subject: &Term,
        shape: &Term,
        context: &Context,
        budget: &mut Budget,
    ) -> Option<Outcome> {
        let has_logical_req = self
            .requirements
            .iter()
            .any(|req| !predicate_contains_trait(req, 0));
        if !has_logical_req && !matches!(&self.subject, Term::ErrorResult { .. }) {
            return None;
        }
        let (candidate_subject, requirements) =
            self.freshen_head_for_refutation(subject, context, budget)?;
        let targets: [&Term; 2] = [subject, shape];
        for (idx, target) in targets.into_iter().enumerate() {
            if idx == 1 && target == subject {
                continue;
            }
            let mut parts = Vec::with_capacity(1 + requirements.len());
            parts.push(Formula::equal(candidate_subject.clone(), target.clone()));
            parts.extend(requirements.iter().cloned());
            let goal = if parts.len() == 1 {
                parts.pop().unwrap().negate()
            } else {
                Formula::And(parts).negate()
            };
            match context.prove_metered(goal, budget) {
                outcome @ Outcome::Entailed(_) => return Some(outcome),
                outcome @ Outcome::Unknown {
                    reason: crate::ptc::UnknownReason::BudgetExhausted,
                    ..
                } => return Some(outcome),
                _ => {}
            }
        }
        None
    }

    fn freshen_head_for_refutation(
        &self,
        subject: &Term,
        context: &Context,
        budget: &mut Budget,
    ) -> Option<(Term, Vec<Formula>)> {
        let logical_reqs: Vec<&nir::program::TypePredicate> = self
            .requirements
            .iter()
            .filter(|req| !predicate_contains_trait(req, 0))
            .collect();
        if self.type_parameters.is_empty() {
            let formulas = logical_reqs
                .into_iter()
                .map(Formula::from_predicate)
                .collect();
            return Some((self.subject.clone(), formulas));
        }
        let mut used = BTreeSet::new();
        let mut work: Vec<FormulaOrTerm<'_>> = Vec::with_capacity(1 + context.assumptions().len());
        work.push(FormulaOrTerm::Term(subject));
        for formula in context.assumptions() {
            work.push(FormulaOrTerm::Formula(formula));
        }
        collect_used_rigids(&mut work, &mut used, budget)?;
        if !self.type_parameters.iter().any(|id| used.contains(id)) {
            let formulas = logical_reqs
                .into_iter()
                .map(Formula::from_predicate)
                .collect();
            return Some((self.subject.clone(), formulas));
        }
        used.extend(self.type_parameters.iter().copied());
        let raw_formulas: Vec<Formula> = logical_reqs
            .iter()
            .map(|req| Formula::from_predicate(req))
            .collect();
        let mut head_work: Vec<FormulaOrTerm<'_>> = Vec::with_capacity(1 + raw_formulas.len());
        head_work.push(FormulaOrTerm::Term(&self.subject));
        for formula in &raw_formulas {
            head_work.push(FormulaOrTerm::Formula(formula));
        }
        collect_used_rigids(&mut head_work, &mut used, budget)?;
        let parameters = self.parameter_binders().ok()?;
        let mut next = u64::MAX;
        let mut replacements = Vec::with_capacity(parameters.len());
        for parameter in &parameters {
            loop {
                budget.steps = budget.steps.checked_sub(1)?;
                let id = DeclarationId {
                    package: next,
                    local: 0,
                };
                next = next.checked_sub(1)?;
                if used.insert(id) {
                    replacements.push(Term::Rigid {
                        declaration: id,
                        sort: parameter.sort,
                    });
                    break;
                }
            }
        }
        let candidate_subject = nir::type_computations::instantiate_parameters_bounded(
            &self.subject,
            &parameters,
            &replacements,
            &[][..],
            &mut budget.steps,
        )
        .ok()?;
        let substitution = nir::DeclarationSubstitution::bounded(
            &self.type_parameters,
            &self.parameter_types,
            &replacements,
            &[][..],
            &mut budget.steps,
        )
        .ok()?;
        let mut formulas = Vec::with_capacity(logical_reqs.len());
        for req in logical_reqs {
            let instantiated = substitution
                .instantiate_predicate_bounded(req, &mut budget.steps)
                .ok()?;
            formulas.push(Formula::from_predicate(&instantiated));
        }
        Some((candidate_subject, formulas))
    }

    fn freshen_term_for_refutation(
        &self,
        head_term: &Term,
        actual: &Term,
        context: &Context,
        budget: &mut Budget,
    ) -> Option<Term> {
        if self.type_parameters.is_empty() {
            return Some(head_term.clone());
        }
        let mut used = BTreeSet::new();
        let mut work = Vec::with_capacity(1 + context.assumptions().len());
        work.push(FormulaOrTerm::Term(actual));
        for formula in context.assumptions() {
            work.push(FormulaOrTerm::Formula(formula));
        }
        collect_used_rigids(&mut work, &mut used, budget)?;
        if !self.type_parameters.iter().any(|id| used.contains(id)) {
            return Some(head_term.clone());
        }
        used.extend(self.type_parameters.iter().copied());
        let mut head_terms = vec![head_term];
        while let Some(term) = head_terms.pop() {
            budget.steps = budget.steps.checked_sub(1)?;
            if let Term::Rigid { declaration, .. } = term {
                used.insert(*declaration);
            }
            term.visit_children(|child| {
                head_terms.push(child);
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap_or_else(|never| match never {});
        }
        let parameters = self.parameter_binders().ok()?;
        let mut next = u64::MAX;
        let mut replacements = Vec::with_capacity(parameters.len());
        for parameter in &parameters {
            loop {
                budget.steps = budget.steps.checked_sub(1)?;
                let id = DeclarationId {
                    package: next,
                    local: 0,
                };
                next = next.checked_sub(1)?;
                if used.insert(id) {
                    replacements.push(Term::Rigid {
                        declaration: id,
                        sort: parameter.sort,
                    });
                    break;
                }
            }
        }
        nir::type_computations::instantiate_parameters_bounded(
            head_term,
            &parameters,
            &replacements,
            &[][..],
            &mut budget.steps,
        )
        .ok()
    }

    /// Replay head matching only. Success does not discharge the retained
    /// requirements or authorize selection/dispatch of this implementation.
    pub fn verify_head_match(
        &self,
        matched: &HeadMatch,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
    ) -> Result<(), EvidenceError> {
        self.verify_head_match_with_domains(
            matched,
            subject,
            interface_arguments,
            context,
            budget,
            &BTreeMap::new(),
        )
    }

    /// Replay only head matching in the original declaration-domain environment.
    /// Retained requirements remain obligations, even when they are false.
    pub fn verify_head_match_with_domains(
        &self,
        matched: &HeadMatch,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
        domains: &BTreeMap<DeclarationId, Term>,
    ) -> Result<(), EvidenceError> {
        self.verify_head_match_with_layouts(
            matched,
            subject,
            interface_arguments,
            context,
            budget,
            domains,
            None,
        )
    }

    pub fn verify_head_match_with_layouts(
        &self,
        matched: &HeadMatch,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<(), EvidenceError> {
        use crate::ptc::ProofError;
        let remaining = validate(self, subject, interface_arguments, budget)?;
        let remaining = validate(
            self,
            subject,
            &matched.evidence.type_arguments,
            Budget {
                steps: remaining,
                ..budget
            },
        )?;
        if self.interface.is_none() || !matched.evidence.requirement_proofs.is_empty() {
            return Err(ProofError::Invalid.into());
        }
        let mut remaining = remaining;
        let substitution = nir::DeclarationSubstitution::bounded(
            &self.type_parameters,
            &self.parameter_types,
            &matched.evidence.type_arguments,
            context.scope(),
            &mut remaining,
        )?;
        let expected = self
            .requirements
            .iter()
            .map(|requirement| {
                substitution.instantiate_predicate_bounded(requirement, &mut remaining)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if matched.requirements != expected {
            return Err(ProofError::Invalid.into());
        }
        let head = ImplementationHead {
            parameter_types: self.parameter_types.clone(),
            declaration: self.declaration,
            interface: self.interface,
            interface_arguments: self.interface_arguments.clone(),
            subject: self.subject.clone(),
            type_parameters: self.type_parameters.clone(),
            requirements: vec![],
        };
        head.verify_type_evidence_with_layouts(
            &matched.evidence,
            subject,
            interface_arguments,
            context,
            Budget {
                steps: remaining,
                ..budget
            },
            domains,
            layouts,
        )
    }
}

#[derive(Clone, Debug)]
pub enum TypeAssessment {
    Applicable(TypeEvidence),
    /// A refutation, not merely a countermodel to the positive requirement.
    Excluded(Proof),
    /// Distinct fixed scalar indices cannot denote the same interface instance.
    /// This is a checked identity mismatch, not a program-value PTC equation.
    ValueIndexMismatch {
        position: usize,
        expected: Term,
        actual: Term,
    },
    ForbiddenSubject(Term),
    /// The candidate could not be checked within its resource allowance.
    BudgetExhausted,
    Pending(String),
    Invalid(String),
}

impl TypeAssessment {
    pub fn applicability(&self) -> Applicability {
        match self {
            Self::Applicable(_) => Applicability::Applicable,
            Self::Excluded(_) | Self::ValueIndexMismatch { .. } | Self::ForbiddenSubject(_) => {
                Applicability::Excluded
            }
            Self::BudgetExhausted | Self::Pending(_) | Self::Invalid(_) => Applicability::Pending,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TypeResolution {
    pub(super) index_identity: u64,
    pub(super) index_revision: u64,
    pub selection: Selection,
    pub assessments: BTreeMap<DeclarationId, TypeAssessment>,
}

// Bound the entire borrowed input before recursive substitution or cloning.
pub(super) fn validate(
    head: &ImplementationHead,
    subject: &Term,
    arguments: &[Term],
    budget: Budget,
) -> Result<usize, nir::type_computations::Error> {
    enum Work<'a> {
        Term(&'a Term),
        Predicate(&'a TypePredicate),
    }
    let mut fuel = budget.steps;
    if arguments
        .len()
        .saturating_add(head.interface_arguments.len())
        .saturating_add(head.requirements.len())
        .saturating_add(head.parameter_types.len())
        .saturating_add(2)
        > fuel
    {
        return Err(nir::type_computations::Error::Budget);
    }
    let mut pending = vec![(Work::Term(subject), 0), (Work::Term(&head.subject), 0)];
    pending.extend(
        arguments
            .iter()
            .chain(&head.interface_arguments)
            .chain(&head.parameter_types)
            .map(|t| (Work::Term(t), 0)),
    );
    pending.extend(head.requirements.iter().map(|p| (Work::Predicate(p), 0)));
    while let Some((work, depth)) = pending.pop() {
        if fuel == 0 || depth >= budget.max_depth.min(128) {
            return Err(nir::type_computations::Error::Budget);
        }
        fuel -= 1;
        match work {
            Work::Term(Term::AssociatedType {
                arguments, subject, ..
            }) => {
                if arguments.len().saturating_add(1) > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.push((Work::Term(subject), depth + 1));
                pending.extend(arguments.iter().map(|t| (Work::Term(t), depth + 1)));
            }
            Work::Term(Term::AssociatedTypeCall(call)) => {
                if call
                    .arguments
                    .len()
                    .saturating_add(call.call_arguments.len())
                    .saturating_add(1)
                    > fuel
                {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.push((Work::Term(&call.subject), depth + 1));
                pending.extend(call.arguments.iter().map(|t| (Work::Term(t), depth + 1)));
                pending.extend(
                    call.call_arguments
                        .iter()
                        .map(|t| (Work::Term(t), depth + 1)),
                );
            }
            Work::Term(Term::AssociatedValue(proj)) => {
                if proj.arguments.len().saturating_add(1) > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.push((Work::Term(&proj.subject), depth + 1));
                pending.extend(proj.arguments.iter().map(|t| (Work::Term(t), depth + 1)));
            }
            Work::Term(Term::CodeExpr(code)) => {
                if code.context.len().saturating_add(1) > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.push((Work::Term(&code.result), depth + 1));
                pending.extend(code.context.iter().map(|(_, t)| (Work::Term(t), depth + 1)));
            }
            Work::Term(Term::CodePattern(code)) => {
                if code.context.len().saturating_add(1) > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.push((Work::Term(&code.subject), depth + 1));
                pending.extend(code.context.iter().map(|(_, t)| (Work::Term(t), depth + 1)));
            }
            Work::Term(Term::ComptimeCall(call)) => {
                if call
                    .type_arguments
                    .len()
                    .saturating_add(call.arguments.len())
                    .saturating_add(1)
                    > fuel
                {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.push((Work::Term(&call.ty), depth + 1));
                pending.extend(
                    call.type_arguments
                        .iter()
                        .map(|t| (Work::Term(t), depth + 1)),
                );
                pending.extend(call.arguments.iter().map(|t| (Work::Term(t), depth + 1)));
            }
            Work::Term(Term::DeferredErrorResult { errors, result }) => {
                pending.push((Work::Term(errors), depth + 1));
                pending.push((Work::Term(result), depth + 1));
            }
            Work::Term(Term::FieldType { subject, field }) => {
                pending.push((Work::Term(subject), depth + 1));
                pending.push((Work::Term(field), depth + 1));
            }
            Work::Term(Term::VariantFieldType {
                subject,
                variant,
                field,
            }) => {
                pending.push((Work::Term(subject), depth + 1));
                pending.push((Work::Term(variant), depth + 1));
                pending.push((Work::Term(field), depth + 1));
            }
            Work::Term(Term::TupleAppend { tuple, element }) => {
                pending.push((Work::Term(tuple), depth + 1));
                pending.push((Work::Term(element), depth + 1));
            }
            Work::Term(Term::OptionalValue { ty, value }) => {
                pending.push((Work::Term(ty), depth + 1));
                if let Some(value) = value {
                    pending.push((Work::Term(value), depth + 1));
                }
            }
            Work::Term(Term::ErrorValue { ty, label, value }) => {
                pending.push((Work::Term(ty), depth + 1));
                if let Some(label) = label {
                    pending.push((Work::Term(label), depth + 1));
                }
                pending.push((Work::Term(value), depth + 1));
            }
            Work::Term(
                Term::ListConcat { ty, parts: fields }
                | Term::NominalValue { ty, fields, .. }
                | Term::ClosureValue {
                    ty,
                    captures: fields,
                    ..
                },
            ) => {
                if fields.len().saturating_add(1) > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.push((Work::Term(ty), depth + 1));
                pending.extend(fields.iter().map(|field| (Work::Term(field), depth + 1)));
            }
            Work::Term(Term::Record(fields) | Term::RecordValue(fields)) => {
                if fields.len() > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                for (name, ty) in fields {
                    fuel = fuel
                        .checked_sub(name.len())
                        .ok_or(nir::type_computations::Error::Budget)?;
                    pending.push((Work::Term(ty), depth + 1));
                }
            }
            Work::Term(
                Term::Tuple(items)
                | Term::ClosureContextValue(items)
                | Term::TupleValue(items)
                | Term::Nominal {
                    arguments: items, ..
                }
                | Term::TraitObject {
                    arguments: items, ..
                }
                | Term::NormalForm {
                    arguments: items, ..
                },
            ) => {
                if items.len() > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.extend(items.iter().map(|t| (Work::Term(t), depth + 1)));
            }
            Work::Term(
                Term::Optional(t)
                | Term::Pointer(t)
                | Term::Lift(t)
                | Term::ComptimeFunction(t)
                | Term::NormalFormFunction(t, _)
                | Term::UnsafeFunction(t)
                | Term::PureFunction(t),
            ) => pending.push((Work::Term(t), depth + 1)),
            Work::Term(Term::Symbol(name) | Term::String(name)) => {
                fuel = fuel
                    .checked_sub(name.len())
                    .ok_or(nir::type_computations::Error::Budget)?;
            }
            Work::Term(Term::Function { parameters, result }) => {
                if parameters.len() > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.extend(parameters.iter().map(|p| (Work::Term(&p.ty), depth + 1)));
                pending.push((Work::Term(result), depth + 1));
            }
            Work::Term(Term::ErrorResult { errors, result }) => {
                if errors.len().saturating_add(1) > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.push((Work::Term(result), depth + 1));
                pending.extend(errors.iter().map(|ty| (Work::Term(ty), depth + 1)));
            }
            Work::Term(Term::Computation { effects, result }) => {
                fuel = fuel
                    .checked_sub(effects.len())
                    .ok_or(nir::type_computations::Error::Budget)?;
                let width = effects
                    .iter()
                    .try_fold(1usize, |sum, op| sum.checked_add(op.arguments.len()))
                    .ok_or(nir::type_computations::Error::Budget)?;
                if width > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.push((Work::Term(result), depth + 1));
                for operation in effects {
                    pending.extend(
                        operation
                            .arguments
                            .iter()
                            .map(|t| (Work::Term(t), depth + 1)),
                    );
                }
            }
            Work::Term(Term::ContextualClosure { context, signature }) => {
                if fuel < 2 {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.push((Work::Term(context), depth + 1));
                pending.push((Work::Term(signature), depth + 1));
            }
            Work::Term(Term::Closure {
                environment,
                signature,
            }) => {
                if environment.len() > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.extend(environment.iter().map(|t| (Work::Term(t), depth + 1)));
                pending.push((Work::Term(signature), depth + 1));
            }
            Work::Predicate(TypePredicate::Trait(requirement)) => {
                if requirement.interface_arguments.len() > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.push((Work::Term(&requirement.subject), depth + 1));
                pending.extend(
                    requirement
                        .interface_arguments
                        .iter()
                        .map(|term| (Work::Term(term), depth + 1)),
                );
            }
            Work::Predicate(TypePredicate::Equal(a, b)) => {
                pending.push((Work::Term(a), depth + 1));
                pending.push((Work::Term(b), depth + 1));
            }
            Work::Predicate(TypePredicate::Not(p)) => pending.push((Work::Predicate(p), depth + 1)),
            Work::Predicate(TypePredicate::And(items) | TypePredicate::Or(items)) => {
                if items.len() > fuel {
                    return Err(nir::type_computations::Error::Budget);
                }
                pending.extend(items.iter().map(|p| (Work::Predicate(p), depth + 1)));
            }
            _ => {}
        }
    }
    Ok(fuel)
}

enum FormulaOrTerm<'a> {
    Formula(&'a Formula),
    Term(&'a Term),
}

fn collect_used_rigids<'a>(
    work: &mut Vec<FormulaOrTerm<'a>>,
    used: &mut BTreeSet<DeclarationId>,
    budget: &mut Budget,
) -> Option<()> {
    while let Some(item) = work.pop() {
        budget.steps = budget.steps.checked_sub(1)?;
        match item {
            FormulaOrTerm::Formula(Formula::Equal(crate::ptc::Equality(left, right))) => {
                work.push(FormulaOrTerm::Term(left));
                work.push(FormulaOrTerm::Term(right));
            }
            FormulaOrTerm::Formula(Formula::Kind(query)) => {
                work.push(FormulaOrTerm::Term(&query.ty))
            }
            FormulaOrTerm::Formula(Formula::NotSized(query)) => {
                work.push(FormulaOrTerm::Term(&query.ty))
            }
            FormulaOrTerm::Formula(Formula::InUniverse(query)) => {
                work.push(FormulaOrTerm::Term(&query.ty))
            }
            FormulaOrTerm::Formula(Formula::Qualified(query)) => {
                work.push(FormulaOrTerm::Term(&query.ty))
            }
            FormulaOrTerm::Formula(Formula::HasSlot(query)) => {
                work.push(FormulaOrTerm::Term(&query.ty))
            }
            FormulaOrTerm::Formula(Formula::HasHeadShape(query)) => {
                work.push(FormulaOrTerm::Term(&query.ty))
            }
            FormulaOrTerm::Formula(Formula::HasField(query)) => {
                work.push(FormulaOrTerm::Term(&query.ty));
                work.push(FormulaOrTerm::Term(&query.field));
            }
            FormulaOrTerm::Formula(Formula::Matches(query)) => {
                let mut terms = Vec::new();
                query.collect_terms(&mut terms);
                work.extend(terms.into_iter().map(FormulaOrTerm::Term));
            }
            FormulaOrTerm::Formula(Formula::Compatible(query)) => {
                work.push(FormulaOrTerm::Term(&query.left));
                work.push(FormulaOrTerm::Term(&query.right));
            }
            FormulaOrTerm::Formula(Formula::Subtype(query)) => {
                work.push(FormulaOrTerm::Term(&query.sub));
                work.push(FormulaOrTerm::Term(&query.sup));
            }
            FormulaOrTerm::Formula(Formula::BvUnsignedLe(query)) => {
                work.push(FormulaOrTerm::Term(&query.left));
                work.push(FormulaOrTerm::Term(&query.right));
            }
            FormulaOrTerm::Formula(Formula::BvSignedLe(query)) => {
                work.push(FormulaOrTerm::Term(&query.left));
                work.push(FormulaOrTerm::Term(&query.right));
            }
            FormulaOrTerm::Formula(Formula::PredicateCall(query)) => {
                work.extend(query.arguments.iter().map(FormulaOrTerm::Term));
            }
            FormulaOrTerm::Formula(Formula::RowContains(query)) => {
                work.push(FormulaOrTerm::Term(&query.row));
                match &query.label {
                    crate::ptc::RowLabel::Error(ty) => work.push(FormulaOrTerm::Term(ty)),
                    crate::ptc::RowLabel::Effect(op) => {
                        work.extend(op.arguments.iter().map(FormulaOrTerm::Term));
                    }
                }
            }
            FormulaOrTerm::Formula(Formula::RowSubset(query)) => {
                work.push(FormulaOrTerm::Term(&query.left));
                work.push(FormulaOrTerm::Term(&query.right));
            }
            FormulaOrTerm::Formula(Formula::RowDisjoint(query)) => {
                work.push(FormulaOrTerm::Term(&query.left));
                work.push(FormulaOrTerm::Term(&query.right));
            }
            FormulaOrTerm::Formula(Formula::Trait(query)) => {
                work.extend(query.inputs().map(FormulaOrTerm::Term));
            }
            FormulaOrTerm::Formula(Formula::IntLe(le)) => {
                used.extend(le.left.variable);
                used.extend(le.right.variable);
            }
            FormulaOrTerm::Formula(Formula::IntCongruent(cong)) => {
                used.extend(cong.term.variable);
            }
            FormulaOrTerm::Formula(Formula::Not(inner)) => work.push(FormulaOrTerm::Formula(inner)),
            FormulaOrTerm::Formula(Formula::And(parts) | Formula::Or(parts)) => {
                work.extend(parts.iter().map(FormulaOrTerm::Formula));
            }
            FormulaOrTerm::Formula(Formula::True | Formula::False) => {}
            FormulaOrTerm::Term(term) => {
                if let Term::Rigid { declaration, .. } = term {
                    used.insert(*declaration);
                }
                term.visit_children(|child| {
                    work.push(FormulaOrTerm::Term(child));
                    Ok::<_, std::convert::Infallible>(())
                })
                .unwrap_or_else(|never| match never {});
            }
        }
    }
    Some(())
}

fn predicate_contains_trait(predicate: &nir::program::TypePredicate, depth: usize) -> bool {
    if depth >= 64 {
        return true;
    }
    match predicate {
        nir::program::TypePredicate::Trait(_) => true,
        nir::program::TypePredicate::Not(inner) => predicate_contains_trait(inner, depth + 1),
        nir::program::TypePredicate::And(parts) | nir::program::TypePredicate::Or(parts) => parts
            .iter()
            .any(|part| predicate_contains_trait(part, depth + 1)),
        _ => false,
    }
}

fn unresolved_metered(formula: Formula, context: &Context, budget: &mut Budget) -> TypeAssessment {
    // NotEntailed supplies one countermodel; only proof of the negation rules
    // the candidate out for every assignment allowed by this caller scope.
    match context.prove_metered(formula.negate(), budget) {
        Outcome::Entailed(proof) => TypeAssessment::Excluded(proof),
        Outcome::IllFormed(reason) => TypeAssessment::Invalid(reason),
        Outcome::Unknown {
            reason: crate::ptc::UnknownReason::BudgetExhausted,
            ..
        } => TypeAssessment::BudgetExhausted,
        _ => TypeAssessment::Pending("type relation has not been proved or refuted".into()),
    }
}

impl ImplementationHead {
    /// Infer a potential interface instance using receiver information alone.
    /// This is source discovery, not implementation applicability: the result
    /// carries no TypeEvidence. Callers must query the complete interface through
    /// the ordinary implementation world before selecting or invoking a member.
    /// Unknown inputs remain pending; interface arguments never guess them.
    pub fn infer_interface_from_subject(
        &self,
        subject: &Term,
        context: &Context,
        budget: Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<nir::program::InterfaceInstance, TypeAssessment> {
        self.infer_interface_from_subject_metered(
            subject,
            context,
            &mut { budget },
            domains,
            layouts,
        )
    }

    /// Return unused discovery fuel, including on failure. Receiver matching
    /// still reserves its bounded subquery allowance; it does not report work.
    pub fn infer_interface_from_subject_metered(
        &self,
        subject: &Term,
        context: &Context,
        budget: &mut Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<nir::program::InterfaceInstance, TypeAssessment> {
        self.infer_interface_from_subject_with_runtime_domains_metered(
            subject,
            context,
            budget,
            domains,
            &BTreeMap::new(),
            layouts,
        )
    }

    pub fn infer_interface_from_subject_with_runtime_domains_metered(
        &self,
        subject: &Term,
        context: &Context,
        budget: &mut Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        runtime_domains: &BTreeMap<nir::RuntimeId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<nir::program::InterfaceInstance, TypeAssessment> {
        let interface = self.interface.ok_or_else(|| {
            TypeAssessment::Pending("interface discovery requires a fixed trait head".into())
        })?;
        match self.refute_closed_subject_metered(subject, context, budget) {
            Ok(Some(proof)) => return Err(TypeAssessment::Excluded(proof)),
            Ok(None) => {}
            Err(Error::BudgetExhausted) => return Err(TypeAssessment::BudgetExhausted),
            Err(error) => return Err(TypeAssessment::Invalid(format!("{error:?}"))),
        }
        budget.steps = budget
            .steps
            .checked_sub(self.type_parameters.len())
            .ok_or_else(|| {
                budget.steps = 0;
                TypeAssessment::BudgetExhausted
            })?;
        budget.steps = validate(self, subject, &[], *budget).map_err(|_| {
            budget.steps = 0;
            TypeAssessment::BudgetExhausted
        })?;
        // Match a local receiver projection of the head. Its incomplete proof
        // never escapes: retaining the original argument equations would turn
        // the values we are trying to discover into assumed query inputs.
        let receiver = Self {
            declaration: self.declaration,
            interface: self.interface,
            interface_arguments: Vec::new(),
            parameter_types: self.parameter_types.clone(),
            type_parameters: self.type_parameters.clone(),
            requirements: self.requirements.clone(),
            subject: self.subject.clone(),
        };
        let matching_steps = budget.steps / 2;
        budget.steps -= matching_steps;
        let matched = receiver.match_subject_types_with_domains(
            subject,
            &[],
            context,
            Budget {
                steps: matching_steps,
                ..*budget
            },
            domains,
            runtime_domains,
            layouts,
        )?;
        let computation = |error: nir::type_computations::Error| match error {
            nir::type_computations::Error::Budget => TypeAssessment::BudgetExhausted,
            error => TypeAssessment::Invalid(error.to_string()),
        };
        let substitution = nir::DeclarationSubstitution::bounded(
            &self.type_parameters,
            &self.parameter_types,
            matched.type_arguments(),
            context.scope(),
            &mut budget.steps,
        )
        .map_err(computation)?;
        let arguments = self
            .interface_arguments
            .iter()
            .map(|argument| {
                let value = substitution
                    .instantiate_bounded(argument, &mut budget.steps)
                    .map_err(computation)?;
                value
                    .check_scope(context.scope())
                    .map_err(|error| TypeAssessment::Invalid(error.to_string()))?;
                Ok(value)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(nir::program::InterfaceInstance {
            declaration: interface,
            arguments,
        })
    }
}

/// Subject-only compatibility check for parameterized trait member discovery.
/// Unlike `infer_interface_from_subject`, parameters that appear only in
/// `interface_arguments` remain open instead of forcing `Pending`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubjectCompatibility {
    Compatible {
        parameters: Vec<DeclarationId>,
        arguments: Vec<Term>,
    },
    Excluded,
    Pending,
}

impl ImplementationHead {
    /// Check whether `subject` can match `self.subject` while leaving
    /// interface-only parameters open. Requirements that depend only on
    /// subject-bound parameters are still enforced so non-matching blanket
    /// implementations do not create spurious ambiguity.
    pub fn subject_compatible_with_runtime_domains_metered(
        &self,
        subject: &Term,
        context: &Context,
        budget: &mut Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        runtime_domains: &BTreeMap<nir::RuntimeId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<SubjectCompatibility, TypeAssessment> {
        if self.interface.is_none() {
            return Ok(SubjectCompatibility::Pending);
        }
        match self.refute_closed_subject_metered(subject, context, budget) {
            Ok(Some(_)) => return Ok(SubjectCompatibility::Excluded),
            Ok(None) => {}
            Err(Error::BudgetExhausted) => return Err(TypeAssessment::BudgetExhausted),
            Err(error) => return Err(TypeAssessment::Invalid(format!("{error:?}"))),
        }
        let computation = |error: nir::type_computations::Error| match error {
            nir::type_computations::Error::Budget => TypeAssessment::BudgetExhausted,
            error => TypeAssessment::Invalid(error.to_string()),
        };
        budget.steps = budget
            .steps
            .checked_sub(self.type_parameters.len())
            .ok_or_else(|| {
                budget.steps = 0;
                TypeAssessment::BudgetExhausted
            })?;
        let mut subject_rigids = BTreeSet::new();
        nir::type_computations::rigid_declarations_bounded(
            &self.subject,
            &mut budget.steps,
            &mut subject_rigids,
        )
        .map_err(computation)?;
        for (index, id) in self.type_parameters.iter().enumerate().rev() {
            if subject_rigids.contains(id)
                && let Some(domain) = self.parameter_types.get(index)
            {
                nir::type_computations::rigid_declarations_bounded(
                    domain,
                    &mut budget.steps,
                    &mut subject_rigids,
                )
                .map_err(computation)?;
            }
        }
        let mut subject_parameters = Vec::new();
        let mut subject_parameter_types = Vec::new();
        let mut open_parameters = BTreeSet::new();
        for (index, id) in self.type_parameters.iter().enumerate() {
            if subject_rigids.contains(id) {
                subject_parameters.push(*id);
                if let Some(domain) = self.parameter_types.get(index) {
                    subject_parameter_types.push(domain.clone());
                }
            } else {
                open_parameters.insert(*id);
            }
        }
        let mut subject_requirements = Vec::new();
        for requirement in &self.requirements {
            let mut mentioned = BTreeSet::new();
            requirement
                .rigid_declarations_bounded(&mut budget.steps, &mut mentioned)
                .map_err(computation)?;
            if !mentioned.iter().any(|id| open_parameters.contains(id)) {
                subject_requirements.push(requirement.clone());
            }
        }
        let receiver = Self {
            declaration: self.declaration,
            interface: self.interface,
            interface_arguments: Vec::new(),
            parameter_types: subject_parameter_types,
            type_parameters: subject_parameters.clone(),
            requirements: subject_requirements,
            subject: self.subject.clone(),
        };
        let matching_steps = budget.steps / 2;
        budget.steps -= matching_steps;
        let mut match_budget = Budget {
            steps: matching_steps,
            ..*budget
        };
        let result = receiver.match_subject_types_with_domains_metered(
            subject,
            &[],
            context,
            &mut match_budget,
            domains,
            runtime_domains,
            layouts,
        );
        budget.steps += match_budget.steps;
        match result {
            Ok(matched) => Ok(SubjectCompatibility::Compatible {
                parameters: subject_parameters,
                arguments: matched.type_arguments().to_vec(),
            }),
            Err(
                TypeAssessment::Excluded(_)
                | TypeAssessment::ValueIndexMismatch { .. }
                | TypeAssessment::ForbiddenSubject(_),
            ) => Ok(SubjectCompatibility::Excluded),
            Err(TypeAssessment::Pending(_)) => Ok(SubjectCompatibility::Pending),
            Err(other) => Err(other),
        }
    }
}

impl ImplementationHead {
    pub fn match_types(
        &self,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
    ) -> Result<HeadMatch, TypeAssessment> {
        if self.interface.is_none() {
            return Err(TypeAssessment::Pending("open trait head".into()));
        }
        self.match_subject_types(subject, interface_arguments, context, budget)
    }

    pub fn match_types_with_domains(
        &self,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
        domains: &BTreeMap<DeclarationId, Term>,
    ) -> Result<HeadMatch, TypeAssessment> {
        self.match_types_with_layouts(subject, interface_arguments, context, budget, domains, None)
    }

    pub fn match_types_with_layouts(
        &self,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<HeadMatch, TypeAssessment> {
        self.match_types_with_runtime_domains(
            subject,
            interface_arguments,
            context,
            budget,
            domains,
            &BTreeMap::new(),
            layouts,
        )
    }

    pub fn match_types_with_runtime_domains(
        &self,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        runtime_domains: &BTreeMap<nir::RuntimeId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<HeadMatch, TypeAssessment> {
        self.match_types_with_runtime_domains_metered(
            subject,
            interface_arguments,
            context,
            &mut { budget },
            domains,
            runtime_domains,
            layouts,
        )
    }

    pub fn match_types_with_runtime_domains_metered(
        &self,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: &mut Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        runtime_domains: &BTreeMap<nir::RuntimeId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<HeadMatch, TypeAssessment> {
        if self.interface.is_none() {
            return Err(TypeAssessment::Pending("open trait head".into()));
        }
        self.match_subject_types_with_domains_metered(
            subject,
            interface_arguments,
            context,
            budget,
            domains,
            runtime_domains,
            layouts,
        )
    }

    pub fn assess_types(
        &self,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
    ) -> TypeAssessment {
        if self.interface.is_none() {
            return TypeAssessment::Pending("open trait head".into());
        }
        self.assess_subject_types(subject, interface_arguments, context, budget)
    }

    // Called only after the source domain (fixed trait or inherent member)
    // has been selected. An open trait does not gain inherent semantics.
    pub(super) fn match_subject_types(
        &self,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
    ) -> Result<HeadMatch, TypeAssessment> {
        self.match_subject_types_with_domains(
            subject,
            interface_arguments,
            context,
            budget,
            &BTreeMap::new(),
            &BTreeMap::new(),
            None,
        )
    }

    pub(super) fn match_subject_types_with_domains(
        &self,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        runtime_domains: &BTreeMap<nir::RuntimeId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<HeadMatch, TypeAssessment> {
        self.match_subject_types_with_domains_metered(
            subject,
            interface_arguments,
            context,
            &mut { budget },
            domains,
            runtime_domains,
            layouts,
        )
    }

    pub(super) fn match_subject_types_with_domains_metered(
        &self,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: &mut Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        runtime_domains: &BTreeMap<nir::RuntimeId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<HeadMatch, TypeAssessment> {
        let initial_steps = budget.steps;
        let remaining = match validate(self, subject, interface_arguments, *budget) {
            Ok(remaining) => remaining,
            Err(_) => {
                budget.steps = 0;
                return Err(TypeAssessment::BudgetExhausted);
            }
        };
        let validate_spent = initial_steps - remaining;
        budget.steps = remaining;
        if self.interface_arguments.len() != interface_arguments.len() {
            return Err(TypeAssessment::Invalid(
                "interface argument count mismatch".into(),
            ));
        }
        if self.type_parameters.len() > initial_steps {
            return Err(TypeAssessment::BudgetExhausted);
        }
        if self.type_parameters.iter().collect::<BTreeSet<_>>().len() != self.type_parameters.len()
        {
            return Err(TypeAssessment::Invalid(
                "duplicate implementation parameter".into(),
            ));
        }
        if subject.sort() != Sort::Type || self.subject.sort() != Sort::Type {
            return Err(TypeAssessment::Invalid(
                "implementation subject must be a Type".into(),
            ));
        }
        for term in std::iter::once(subject)
            .chain(interface_arguments)
            .chain(std::iter::once(&self.subject))
            .chain(&self.interface_arguments)
        {
            if term.sort() != Sort::Type
                && !term.is_symbolic_index_value()
                && !matches!(
                    term,
                    Term::Runtime(_)
                        | Term::RuntimeField { .. }
                        | Term::Rigid {
                            sort: Sort::ComptimeValue | Sort::Runtime,
                            ..
                        }
                        | Term::RecordValue(_)
                )
            {
                return Err(TypeAssessment::Pending(
                    "non-Type interface argument matching is not implemented".into(),
                ));
            }
        }
        // Query inputs belong to the caller telescope. Declaration templates
        // must remain closed and cannot capture that telescope accidentally.
        for (term, scope) in std::iter::once(subject)
            .chain(interface_arguments)
            .map(|term| (term, context.scope()))
            .chain(
                std::iter::once(&self.subject)
                    .chain(&self.interface_arguments)
                    .map(|term| (term, &[][..])),
            )
        {
            if let Err(error) = term.check_scope(scope) {
                return Err(TypeAssessment::Invalid(error.to_string()));
            }
        }
        let allowance =
            remaining / (7 + self.interface_arguments.len() + self.requirements.len() * 2);
        if allowance == 0 {
            return Err(TypeAssessment::BudgetExhausted);
        }
        let slot_budget = Budget {
            steps: allowance,
            max_depth: budget.max_depth,
        };
        // Eligibility, refutation and inference share the existing head slots.
        // Spending an eligibility slot must not erase the slots reserved for
        // matching by multiplying its leftover (possibly zero) allowance.
        let head_reserved =
            allowance.saturating_mul(self.interface_arguments.len().saturating_add(6));
        let mut head_budget = Budget {
            steps: head_reserved,
            ..slot_budget
        };
        let mut extra_spent = 0usize;
        let mut domain_fuel = slot_budget.steps;
        let result = self.match_subject_types_in_slots(
            subject,
            interface_arguments,
            context,
            slot_budget,
            &mut head_budget,
            &mut extra_spent,
            &mut domain_fuel,
            domains,
            runtime_domains,
            layouts,
        );
        let head_spent = head_reserved.saturating_sub(head_budget.steps);
        let domain_spent = slot_budget.steps.saturating_sub(domain_fuel);
        budget.steps = initial_steps.saturating_sub(
            validate_spent
                .saturating_add(head_spent)
                .saturating_add(extra_spent)
                .saturating_add(domain_spent),
        );
        result
    }

    fn match_subject_types_in_slots(
        &self,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
        head_budget: &mut Budget,
        extra_spent: &mut usize,
        domain_fuel: &mut usize,
        domains: &BTreeMap<DeclarationId, Term>,
        runtime_domains: &BTreeMap<nir::RuntimeId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<HeadMatch, TypeAssessment> {
        let (shape, eligibility_proof) =
            eligibility::subject_view(context, subject, budget, head_budget)?;
        if matches!(shape, Term::Closure { .. } | Term::ContextualClosure { .. }) {
            return Err(TypeAssessment::ForbiddenSubject(shape));
        }
        if !eligible_shape(context, &shape)
            && !eligibility_proof
                .as_ref()
                .is_some_and(|proof| eligible_alternatives(context, subject, &proof.goal))
        {
            return Err(TypeAssessment::Pending(
                "user implementation subject eligibility is unresolved".into(),
            ));
        }
        // Known outer structure can refute a candidate before all of its
        // parameters are inferred: Tuple/List/admitted nominals/records versus
        // incompatible constructors, an explicit error prefix versus an
        // ordinary type, or a symbolic disjunction against incompatible heads.
        // Check against the discovered structural view `shape` as well as
        // `subject`, without granting injectivity or disjointness to opaque
        // normal-form heads. Freshen head parameters when they collide with
        // caller rigid identifiers so refutation quantifies over the head.
        if let Some(proof) = self.refute_subject_against_shape(
            subject,
            &shape,
            eligibility_proof.as_ref(),
            context,
            head_budget,
        ) {
            return Err(TypeAssessment::Excluded(proof));
        }
        if let Some(proof) =
            self.refute_interface_arguments(interface_arguments, context, head_budget)
        {
            return Err(TypeAssessment::Excluded(proof));
        }
        let parameters = self
            .parameter_binders()
            .map_err(|e| TypeAssessment::Invalid(e.to_string()))?;
        let mut root = Engine::with_context(context.fork());
        let types: Vec<_> = parameters
            .iter()
            .map(|parameter| I::Meta(root.fresh(parameter.sort)))
            .collect();
        let instantiate = |term: &Term| -> Result<I, nir::TypeError> {
            Ok(I::Instantiate {
                template: term.abstract_parameters(&parameters)?,
                arguments: types.clone(),
            })
        };
        let mut relations = Vec::new();
        let mut pending_interface_domain = false;
        let template = match instantiate(&self.subject) {
            Ok(t) => t,
            Err(e) => return Err(TypeAssessment::Invalid(e.to_string())),
        };
        relations.push((template.clone(), I::Stable(subject.clone())));
        if shape != *subject {
            relations.push((template, I::Stable(shape.clone())));
        }
        // Fixed value conflicts refute the entire head, even if another input
        // has an unresolved symbolic relation. Inspect them before inference
        // can return Pending for the first unknown field or argument.
        for (position, (template, actual)) in self
            .interface_arguments
            .iter()
            .zip(interface_arguments)
            .enumerate()
        {
            if template.sort() == Sort::Runtime && actual.sort() == Sort::Runtime {
                if nir::runtime_fields::distinct(template, actual, &mut head_budget.steps)
                    .map_err(|_| TypeAssessment::BudgetExhausted)?
                {
                    return Err(TypeAssessment::ValueIndexMismatch {
                        position,
                        expected: template.clone(),
                        actual: actual.clone(),
                    });
                }
                continue;
            }
            if template.sort() != Sort::ComptimeValue || actual.sort() != Sort::ComptimeValue {
                continue;
            }
            if template
                .index_values_definitely_differ_budgeted(actual, &mut head_budget.steps)
                .map_err(|_| TypeAssessment::BudgetExhausted)?
            {
                return Err(TypeAssessment::ValueIndexMismatch {
                    position,
                    expected: template.clone(),
                    actual: actual.clone(),
                });
            }
        }
        let mut pending_assessment: Option<TypeAssessment> = None;
        for (position, (template, actual)) in self
            .interface_arguments
            .iter()
            .zip(interface_arguments)
            .enumerate()
        {
            if template.sort() == Sort::Runtime && actual.sort() == Sort::Runtime {
                match (template, actual) {
                    (Term::Runtime(_) | Term::RuntimeField { .. }, _) if template == actual => {
                        continue;
                    }
                    (
                        Term::Rigid {
                            declaration,
                            sort: Sort::Runtime,
                        },
                        _,
                    ) => {
                        let Some(input) = parameters
                            .iter()
                            .position(|p| p.declaration == *declaration && p.sort == Sort::Runtime)
                        else {
                            pending_assessment.get_or_insert_with(|| {
                                TypeAssessment::Pending(
                                    "runtime dependency index identity is unresolved".into(),
                                )
                            });
                            continue;
                        };
                        let bound = match root.freeze(&types[input]) {
                            Ok(bound) => bound,
                            Err(_) => {
                                let I::Meta(variable) = types[input] else {
                                    unreachable!()
                                };
                                if let Err(reason) =
                                    root.assign(variable, I::Stable(actual.clone()))
                                {
                                    pending_assessment.get_or_insert_with(|| {
                                        TypeAssessment::Pending(format!(
                                            "runtime dependency inference: {reason:?}"
                                        ))
                                    });
                                    continue;
                                }
                                actual.clone()
                            }
                        };
                        if bound == *actual {
                            continue;
                        }
                        if nir::runtime_fields::distinct(&bound, actual, &mut head_budget.steps)
                            .map_err(|_| TypeAssessment::BudgetExhausted)?
                        {
                            return Err(TypeAssessment::ValueIndexMismatch {
                                position,
                                expected: bound,
                                actual: actual.clone(),
                            });
                        }
                        pending_assessment.get_or_insert_with(|| {
                            TypeAssessment::Pending(
                                "rigid runtime dependency identity is unresolved".into(),
                            )
                        });
                        continue;
                    }
                    _ => {
                        pending_assessment.get_or_insert_with(|| {
                            TypeAssessment::Pending(
                                "runtime dependency identity is unresolved".into(),
                            )
                        });
                        continue;
                    }
                }
            }
            if template.sort() == Sort::ComptimeValue
                && (actual.is_symbolic_index_value()
                    || matches!(actual, Term::Rigid { declaration, sort: Sort::ComptimeValue } if domains.contains_key(declaration)))
            {
                // Value skeletons and binders are matched outside PTC. Only
                // Type-valued leaves create type obligations; replay extracts
                // those same leaves after the whole substitution is complete.
                let mut pending = vec![(template, actual)];
                let fuel = &mut head_budget.steps;
                while let Some((template, actual)) = pending.pop() {
                    *fuel = fuel
                        .checked_sub(1)
                        .ok_or_else(|| TypeAssessment::BudgetExhausted)?;
                    if template.sort() == Sort::Type && actual.sort() == Sort::Type {
                        relations.push((
                            instantiate(template)
                                .map_err(|e| TypeAssessment::Invalid(e.to_string()))?,
                            I::Stable(actual.clone()),
                        ));
                        continue;
                    }
                    if let Term::Rigid {
                        declaration,
                        sort: Sort::ComptimeValue,
                    } = template
                    {
                        *fuel = fuel
                            .checked_sub(parameters.len())
                            .ok_or_else(|| TypeAssessment::BudgetExhausted)?;
                        if let Some(input) = parameters.iter().position(|p| {
                            p.declaration == *declaration && p.sort == Sort::ComptimeValue
                        }) {
                            let bound = match root.freeze(&types[input]) {
                                Ok(bound) => bound,
                                Err(_) => {
                                    let I::Meta(variable) = types[input] else {
                                        unreachable!()
                                    };
                                    if let Err(reason) =
                                        root.assign(variable, I::Stable(actual.clone()))
                                    {
                                        pending_assessment.get_or_insert_with(|| {
                                            TypeAssessment::Pending(format!(
                                                "value index inference: {reason:?}"
                                            ))
                                        });
                                        continue;
                                    }
                                    actual.clone()
                                }
                            };
                            if bound == *actual
                                && matches!(
                                    actual,
                                    Term::Rigid {
                                        sort: Sort::ComptimeValue,
                                        ..
                                    }
                                )
                            {
                                continue;
                            }
                            // Either side can be the caller's unknown value:
                            // repeated binder matching must not depend on input order.
                            if matches!(
                                actual,
                                Term::Rigid {
                                    sort: Sort::ComptimeValue,
                                    ..
                                }
                            ) || matches!(
                                bound,
                                Term::Rigid {
                                    sort: Sort::ComptimeValue,
                                    ..
                                }
                            ) {
                                pending_assessment.get_or_insert_with(|| {
                                    TypeAssessment::Pending(
                                        "rigid value index identity is unresolved".into(),
                                    )
                                });
                                continue;
                            }
                            let Some(type_relations) = bound
                                .index_type_relations_budgeted(actual, fuel)
                                .map_err(|_| TypeAssessment::BudgetExhausted)?
                            else {
                                if (!bound.is_structural_index_value()
                                    || !actual.is_structural_index_value())
                                    && !bound
                                        .index_values_definitely_differ_budgeted(actual, fuel)
                                        .map_err(|_| TypeAssessment::BudgetExhausted)?
                                {
                                    pending_assessment.get_or_insert_with(|| {
                                        TypeAssessment::Pending(
                                            "symbolic record index identity is unresolved".into(),
                                        )
                                    });
                                    continue;
                                }
                                return Err(TypeAssessment::ValueIndexMismatch {
                                    position,
                                    expected: bound,
                                    actual: actual.clone(),
                                });
                            };
                            relations.extend(type_relations.into_iter().map(|(left, right)| {
                                (I::Stable(left.clone()), I::Stable(right.clone()))
                            }));
                            continue;
                        } else if template == actual && domains.contains_key(declaration) {
                            continue;
                        }
                    }
                    if let (
                        Term::NominalValue {
                            ty: left_ty,
                            variant: left_variant,
                            fields: left,
                        },
                        Term::NominalValue {
                            ty: right_ty,
                            variant: right_variant,
                            fields: right,
                        },
                    ) = (template, actual)
                    {
                        if left_variant == right_variant && left.len() == right.len() {
                            if left.len().saturating_add(1) > fuel.saturating_sub(pending.len()) {
                                return Err(TypeAssessment::BudgetExhausted);
                            }
                            pending.push((left_ty, right_ty));
                            pending.extend(left.iter().zip(right).rev());
                            continue;
                        }
                    }
                    if template.has_pending_error_branch() || actual.has_pending_error_branch() {
                        if template == actual {
                            continue;
                        }
                        pending_assessment.get_or_insert_with(|| {
                            TypeAssessment::Pending(
                                "error value branch awaits a completed inner result".into(),
                            )
                        });
                        continue;
                    }
                    if let (
                        Term::OptionalValue { ty: a, value: av },
                        Term::OptionalValue { ty: b, value: bv },
                    ) = (template, actual)
                    {
                        if av.is_some() == bv.is_some() {
                            pending.push((a, b));
                            if let (Some(a), Some(b)) = (av, bv) {
                                pending.push((a, b));
                            }
                            continue;
                        }
                    }
                    if let (
                        Term::ErrorValue {
                            ty: a,
                            label: al,
                            value: av,
                        },
                        Term::ErrorValue {
                            ty: b,
                            label: bl,
                            value: bv,
                        },
                    ) = (template, actual)
                    {
                        if al.is_some() == bl.is_some() {
                            pending.push((a, b));
                            if let (Some(a), Some(b)) = (al, bl) {
                                pending.push((a, b));
                            }
                            pending.push((av, bv));
                            continue;
                        }
                    }
                    if let (Term::TupleValue(left), Term::TupleValue(right)) = (template, actual) {
                        if left.len() == right.len() {
                            if left.len() > fuel.saturating_sub(pending.len()) {
                                return Err(TypeAssessment::BudgetExhausted);
                            }
                            pending.extend(left.iter().zip(right).rev());
                            continue;
                        }
                    }
                    if let (Term::RecordValue(left), Term::RecordValue(right)) = (template, actual)
                    {
                        if left.len() == right.len()
                            && left.iter().zip(right).all(|((a, _), (b, _))| a == b)
                        {
                            if left.len() > fuel.saturating_sub(pending.len()) {
                                return Err(TypeAssessment::BudgetExhausted);
                            }
                            pending.extend(
                                left.iter().zip(right).rev().map(|((_, a), (_, b))| (a, b)),
                            );
                            continue;
                        }
                    }
                    if template.scalar_index_domain().is_some() && template == actual {
                        continue;
                    }
                    if template.sort() == Sort::ComptimeValue
                        && template.scalar_index_domain().is_none()
                        && !matches!(
                            template,
                            Term::OptionalValue { .. }
                                | Term::ErrorValue { .. }
                                | Term::RecordValue(_)
                                | Term::TupleValue(_)
                                | Term::NominalValue { .. }
                        )
                    {
                        pending_assessment.get_or_insert_with(|| {
                            TypeAssessment::Pending("value index identity is unresolved".into())
                        });
                        continue;
                    }
                    if matches!(
                        actual,
                        Term::Rigid {
                            sort: Sort::ComptimeValue,
                            ..
                        }
                    ) {
                        pending_assessment.get_or_insert_with(|| {
                            TypeAssessment::Pending(
                                "rigid value index identity is unresolved".into(),
                            )
                        });
                        continue;
                    }
                    return Err(TypeAssessment::ValueIndexMismatch {
                        position,
                        expected: template.clone(),
                        actual: actual.clone(),
                    });
                }
                continue;
            }
            // A declared value input may become a Type input after another
            // head relation completes its domain. Keep the interface relation
            // pending until staged matching can replay it with that evidence.
            if actual.sort() == Sort::Type
                && matches!(template, Term::Rigid { declaration, sort: Sort::ComptimeValue }
                    if parameters.iter().any(|parameter| parameter.declaration == *declaration))
            {
                pending_interface_domain = true;
                continue;
            }
            if template.sort() != Sort::Type || actual.sort() != Sort::Type {
                return Err(TypeAssessment::Invalid(
                    "interface index domain mismatch".into(),
                ));
            }
            let template = match instantiate(template) {
                Ok(t) => t,
                Err(e) => return Err(TypeAssessment::Invalid(e.to_string())),
            };
            relations.push((template, I::Stable(actual.clone())));
        }
        // Earlier head queries spent only this partition. Carry its actual
        // remainder into inference; requirement and domain slots stay reserved.
        let (mut candidate, ids) = match root.match_many_metered(&relations, head_budget) {
            Ok(candidate) => candidate,
            Err(
                crate::matching::MatchError::BudgetExhausted
                | crate::matching::MatchError::Inference(crate::InferenceError::Budget),
            ) => {
                return Err(TypeAssessment::BudgetExhausted);
            }
            Err(reason) => {
                return Err(pending_assessment.unwrap_or_else(|| {
                    TypeAssessment::Pending(format!("head inference: {reason:?}"))
                }));
            }
        };
        candidate.advance_metered(ids.len(), head_budget);
        let mut proofs = Vec::new();
        let mut pending = pending_interface_domain;
        let mut exhausted = false;
        for id in ids {
            match candidate.state(id) {
                Some(State::Solved(Outcome::Entailed(proof))) => proofs.push(proof.clone()),
                Some(State::Solved(Outcome::NotEntailed(witness))) => {
                    let mut probe = budget;
                    let assessment = unresolved_metered(witness.goal.clone(), context, &mut probe);
                    *extra_spent =
                        extra_spent.saturating_add(budget.steps.saturating_sub(probe.steps));
                    if matches!(
                        assessment,
                        TypeAssessment::Excluded(_) | TypeAssessment::Invalid(_)
                    ) {
                        return Err(assessment);
                    }
                    exhausted |= matches!(assessment, TypeAssessment::BudgetExhausted);
                    pending = true;
                }
                Some(State::Solved(Outcome::Unknown {
                    residual, reason, ..
                })) => {
                    exhausted |= matches!(reason, crate::ptc::UnknownReason::BudgetExhausted);
                    let mut probe = budget;
                    let assessment = unresolved_metered(residual.clone(), context, &mut probe);
                    *extra_spent =
                        extra_spent.saturating_add(budget.steps.saturating_sub(probe.steps));
                    if matches!(
                        assessment,
                        TypeAssessment::Excluded(_) | TypeAssessment::Invalid(_)
                    ) {
                        return Err(assessment);
                    }
                    exhausted |= matches!(assessment, TypeAssessment::BudgetExhausted);
                    pending = true;
                }
                Some(
                    State::Solved(Outcome::IllFormed(reason)) | State::InvalidInference(reason),
                ) => return Err(TypeAssessment::Invalid(reason.clone())),
                _ => pending = true,
            }
        }
        if let Some(pending_reason) = pending_assessment {
            return Err(if exhausted {
                TypeAssessment::BudgetExhausted
            } else {
                pending_reason
            });
        }
        if pending {
            if let Some(matched) = self.resume_completed_domains(
                &candidate,
                &types,
                subject,
                interface_arguments,
                context,
                *head_budget,
                domains,
                runtime_domains,
                layouts,
            )? {
                return Ok(matched);
            }
            if !exhausted
                && let Some(outcome) =
                    self.refute_head_with_requirements(subject, &shape, context, head_budget)
            {
                match outcome {
                    Outcome::Entailed(proof) => return Err(TypeAssessment::Excluded(proof)),
                    Outcome::Unknown {
                        reason: crate::ptc::UnknownReason::BudgetExhausted,
                        ..
                    } => exhausted = true,
                    _ => {}
                }
            }
            return Err(if exhausted {
                TypeAssessment::BudgetExhausted
            } else {
                TypeAssessment::Pending("head obligations are unsettled".into())
            });
        }
        let arguments = match types
            .iter()
            .map(|ty| candidate.freeze(ty))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(args) => args,
            Err(_) => {
                return Err(TypeAssessment::Pending(
                    "implementation parameters remain unresolved".into(),
                ));
            }
        };
        validate_head_arguments_with_runtime_domains(
            &parameters,
            &self.parameter_types,
            &arguments,
            domains,
            runtime_domains,
            Some((context, budget.max_depth)),
            layouts,
            domain_fuel,
        )
        .map_err(|error| match error {
            nir::NominalAdmissionError::Budget => TypeAssessment::BudgetExhausted,
            nir::NominalAdmissionError::Unresolved(message) => TypeAssessment::Pending(message),
            nir::NominalAdmissionError::Invalid(message) => TypeAssessment::Invalid(message),
        })?;
        let substitution = nir::DeclarationSubstitution::bounded(
            &self.type_parameters,
            &self.parameter_types,
            &arguments,
            context.scope(),
            domain_fuel,
        )
        .map_err(|error| match error {
            nir::type_computations::Error::Budget => TypeAssessment::BudgetExhausted,
            error => TypeAssessment::Invalid(error.to_string()),
        })?;
        let requirements = match self
            .requirements
            .iter()
            .map(|requirement| substitution.instantiate_predicate_bounded(requirement, domain_fuel))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(requirements) => requirements,
            Err(nir::type_computations::Error::Budget) => {
                return Err(TypeAssessment::BudgetExhausted);
            }
            Err(error) => return Err(TypeAssessment::Invalid(error.to_string())),
        };
        // Head inference has its own metered partition. Return its unused work
        // to the positive/negative requirement queries instead of discarding it
        // at each recursive implementation boundary. Other head operations keep
        // their reserved slots; the total candidate allowance does not grow.
        let mut requirement_budget = budget;
        let requirement_queries = requirements.len().saturating_mul(2);
        if requirement_queries > 0 {
            requirement_budget.steps = requirement_budget
                .steps
                .saturating_add(head_budget.steps / requirement_queries);
        }
        Ok(HeadMatch {
            evidence: TypeEvidence {
                implementation: self.declaration,
                type_arguments: arguments,
                head_proofs: proofs,
                requirement_proofs: vec![],
                eligibility_proof,
            },
            requirements,
            requirement_budget,
        })
    }

    pub(super) fn assess_subject_types(
        &self,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
    ) -> TypeAssessment {
        let matched = match self.match_subject_types(subject, interface_arguments, context, budget)
        {
            Ok(matched) => matched,
            Err(assessment) => return assessment,
        };
        matched.discharge_with(|goal, allowance| context.prove(goal, allowance))
    }
}

impl HeadMatch {
    pub(crate) fn discharge_with(
        self,
        mut prove: impl FnMut(Formula, Budget) -> Outcome,
    ) -> TypeAssessment {
        let per_query = self.requirement_budget;
        self.discharge_metered_with(|goal, allowance| {
            let steps = allowance.steps.min(per_query.steps);
            allowance.steps -= steps;
            prove(goal, Budget { steps, ..per_query })
        })
    }

    pub(crate) fn discharge_metered_with(
        self,
        mut prove: impl FnMut(Formula, &mut Budget) -> Outcome,
    ) -> TypeAssessment {
        let HeadMatch {
            evidence,
            requirements: pending_requirements,
            requirement_budget: budget,
        } = self;
        let TypeEvidence {
            implementation,
            type_arguments: arguments,
            head_proofs: proofs,
            eligibility_proof,
            ..
        } = evidence;
        let mut requirements = Vec::new();
        let mut pending = None;
        let mut exhausted = false;
        // The head reserved two query slots per requirement. Positive proofs
        // usually settle the requirement alone; reuse their unspent work rather
        // than stranding it in negative queries that will never execute.
        let Some(mut remaining) = budget
            .steps
            .checked_mul(pending_requirements.len())
            .and_then(|steps| steps.checked_mul(2))
        else {
            return TypeAssessment::BudgetExhausted;
        };
        for (index, requirement) in pending_requirements.iter().enumerate() {
            let requirement = Formula::from_predicate(requirement);
            let reserved = remaining / (pending_requirements.len() - index);
            let mut allowance = Budget {
                steps: reserved,
                ..budget
            };
            let outcome = prove(requirement.clone(), &mut allowance);
            if allowance.steps > reserved {
                return TypeAssessment::Invalid("requirement proof increased its budget".into());
            }
            remaining -= reserved - allowance.steps;
            match outcome {
                Outcome::Entailed(proof) => requirements.push(proof),
                Outcome::IllFormed(reason) => return TypeAssessment::Invalid(reason),
                positive => {
                    let positive_reason = match positive {
                        Outcome::Unknown { reason, .. } => Some(reason),
                        _ => None,
                    };
                    let before = allowance.steps;
                    let outcome = prove(requirement.negate(), &mut allowance);
                    if allowance.steps > before {
                        return TypeAssessment::Invalid(
                            "requirement proof increased its budget".into(),
                        );
                    }
                    remaining -= before - allowance.steps;
                    match outcome {
                        Outcome::Entailed(proof) => return TypeAssessment::Excluded(proof),
                        Outcome::IllFormed(reason) => return TypeAssessment::Invalid(reason),
                        negative => {
                            exhausted |= matches!(
                                positive_reason,
                                Some(crate::ptc::UnknownReason::BudgetExhausted)
                            ) || matches!(
                                &negative,
                                Outcome::Unknown {
                                    reason: crate::ptc::UnknownReason::BudgetExhausted,
                                    ..
                                }
                            );
                            let detail = match (positive_reason, negative) {
                                (
                                    Some(reason),
                                    Outcome::Unknown {
                                        reason: negative, ..
                                    },
                                ) => format!("{reason:?}; negation: {negative:?}"),
                                (Some(reason), _) | (None, Outcome::Unknown { reason, .. }) => {
                                    format!("{reason:?}")
                                }
                                _ => {
                                    "neither the requirement nor its negation is established".into()
                                }
                            };
                            pending.get_or_insert_with(|| {
                                format!("implementation requirement {index} is unsettled: {detail}")
                            });
                        }
                    }
                }
            }
        }
        if exhausted {
            return TypeAssessment::BudgetExhausted;
        }
        if let Some(reason) = pending {
            return TypeAssessment::Pending(reason);
        }
        TypeAssessment::Applicable(TypeEvidence {
            implementation,
            type_arguments: arguments,
            head_proofs: proofs,
            requirement_proofs: requirements,
            eligibility_proof,
        })
    }
}

impl Index {
    pub fn type_resolution_is_current(&self, resolution: &TypeResolution) -> bool {
        resolution.index_identity == self.identity && resolution.index_revision == self.revision
    }

    pub fn resolve_types(
        &self,
        interface: DeclarationId,
        arguments: &[Term],
        subject: &Term,
        context: &Context,
        budget: Budget,
    ) -> Result<TypeResolution, Error> {
        self.resolve_types_with(interface, arguments, subject, context, budget, |_, _| {
            super::Applicability::Applicable
        })
    }

    pub(crate) fn resolve_types_with(
        &self,
        interface: DeclarationId,
        arguments: &[Term],
        subject: &Term,
        context: &Context,
        budget: Budget,
        mut qualify: impl FnMut(&TypeEvidence, Budget) -> super::Applicability,
    ) -> Result<TypeResolution, Error> {
        self.resolve_assessed_with(
            interface,
            arguments,
            subject,
            context,
            budget,
            |head, allowance| {
                let assessment = match head.match_types_with_runtime_domains_metered(
                    subject,
                    arguments,
                    context,
                    allowance,
                    &self.parameter_domains,
                    &self.runtime_domains,
                    Some(&self.nominal_layouts),
                ) {
                    Ok(matched) => {
                        matched.discharge_with(|goal, budget| context.prove(goal, budget))
                    }
                    Err(assessment) => assessment,
                };
                let state = match &assessment {
                    TypeAssessment::Applicable(evidence) => qualify(evidence, *allowance),
                    _ => assessment.applicability(),
                };
                (assessment, state)
            },
        )
    }

    pub(crate) fn resolve_assessed_with(
        &self,
        interface: DeclarationId,
        arguments: &[Term],
        subject: &Term,
        context: &Context,
        budget: Budget,
        assess: impl FnMut(&ImplementationHead, &mut Budget) -> (TypeAssessment, Applicability),
    ) -> Result<TypeResolution, Error> {
        self.resolve_assessed_with_search_budget(
            interface,
            arguments,
            subject,
            context,
            &mut { budget },
            assess,
        )
    }

    pub(crate) fn resolve_assessed_with_search_budget(
        &self,
        interface: DeclarationId,
        arguments: &[Term],
        subject: &Term,
        context: &Context,
        budget: &mut Budget,
        assess: impl FnMut(&ImplementationHead, &mut Budget) -> (TypeAssessment, Applicability),
    ) -> Result<TypeResolution, Error> {
        self.resolve_in_domain_with_search_budget(
            Some(interface),
            arguments,
            subject,
            context,
            budget,
            |candidates| {
                // Stable rigid arguments identify one symbolic interface
                // instance. Full matching must still prove their relations.
                if arguments
                    .iter()
                    .all(|argument| argument.check_scope(&[]).is_ok())
                {
                    candidates.fixed_interface = true;
                }
            },
            assess,
        )
    }

    /// A trait instance or inherent member restricts the candidate domain;
    /// search, proved exclusions and precision selection share one pipeline.
    /// The domain callback may only restrict candidates from this index.
    pub(in crate::implementation) fn resolve_in_domain_with_search_budget(
        &self,
        interface: Option<DeclarationId>,
        arguments: &[Term],
        subject: &Term,
        context: &Context,
        budget: &mut Budget,
        restrict: impl FnOnce(&mut Candidates),
        assess: impl FnMut(&ImplementationHead, &mut Budget) -> (TypeAssessment, Applicability),
    ) -> Result<TypeResolution, Error> {
        let mut search_budget = Budget {
            steps: budget.steps / 2,
            max_depth: budget.max_depth,
        };
        let reserved = search_budget.steps;
        let searched = self.candidates_metered(interface, arguments, subject, &mut search_budget);
        budget.steps = budget.steps.saturating_sub(reserved - search_budget.steps);
        let mut candidates = searched?;
        restrict(&mut candidates);
        self.resolve_candidates_with_search_budget(candidates, subject, context, budget, assess)
    }

    pub(in crate::implementation) fn resolve_candidates_with_search_budget(
        &self,
        candidates: Candidates,
        subject: &Term,
        context: &Context,
        budget: &mut Budget,
        mut assess: impl FnMut(&ImplementationHead, &mut Budget) -> (TypeAssessment, Applicability),
    ) -> Result<TypeResolution, Error> {
        // The structural index deliberately retains opaque candidates. Prove
        // closed-head exclusions before dividing fuel among unresolved heads;
        // unrelated scalar implementations must not consume inference slots.
        let mut excluded = BTreeMap::new();
        let mut refute_budget = Budget {
            steps: budget.steps / 4,
            max_depth: budget.max_depth,
        };
        let refute_reserved = refute_budget.steps;
        for id in &candidates.declarations {
            if refute_budget.steps == 0 {
                break;
            }
            match self.entries[id].head.refute_closed_subject_metered(
                subject,
                context,
                &mut refute_budget,
            ) {
                Ok(Some(proof)) => {
                    excluded.insert(*id, proof);
                }
                Ok(None) => {}
                Err(Error::BudgetExhausted) => break,
                Err(other) => {
                    budget.steps = budget
                        .steps
                        .saturating_sub(refute_reserved - refute_budget.steps);
                    return Err(other);
                }
            }
        }
        budget.steps = budget
            .steps
            .saturating_sub(refute_reserved - refute_budget.steps);
        let candidate_steps =
            budget.steps / (candidates.declarations.len() - excluded.len()).max(1);
        let mut assessments = BTreeMap::new();
        let selection = self.select(&candidates, |head| {
            if let Some(proof) = excluded.remove(&head.declaration) {
                assessments.insert(head.declaration, TypeAssessment::Excluded(proof));
                return Applicability::Excluded;
            }
            let mut allowance = Budget {
                steps: candidate_steps,
                max_depth: budget.max_depth,
            };
            let (assessment, state) = assess(head, &mut allowance);
            budget.steps = budget
                .steps
                .saturating_sub(candidate_steps.saturating_sub(allowance.steps));
            assessments.insert(head.declaration, assessment);
            state
        });
        Ok(TypeResolution {
            index_identity: self.identity,
            index_revision: self.revision,
            selection,
            assessments,
        })
    }
}

impl fmt::Display for TypeEvidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(implementation-type-evidence (declaration {}) (arguments",
            self.implementation
        )?;
        for argument in &self.type_arguments {
            write!(f, " {argument}")?;
        }
        f.write_str(") (head-proofs")?;
        for proof in &self.head_proofs {
            write!(f, " {proof}")?;
        }
        f.write_str(") (requires-proofs")?;
        for proof in &self.requirement_proofs {
            write!(f, " {proof}")?;
        }
        f.write_str(") (eligibility")?;
        if let Some(proof) = &self.eligibility_proof {
            write!(f, " {proof}")?;
        }
        f.write_str("))")
    }
}

impl fmt::Display for TypeAssessment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Applicable(evidence) => evidence.fmt(f),
            Self::Excluded(proof) => write!(f, "(excluded {proof})"),
            Self::ValueIndexMismatch {
                position,
                expected,
                actual,
            } => write!(
                f,
                "(value-index-mismatch (position {position}) (expected {expected}) (actual {actual}))"
            ),
            Self::ForbiddenSubject(ty) => write!(f, "(forbidden-subject {ty})"),
            Self::BudgetExhausted => f.write_str("(pending (budget-exhausted))"),
            Self::Pending(reason) => write!(f, "(pending {reason:?})"),
            Self::Invalid(reason) => write!(f, "(invalid {reason:?})"),
        }
    }
}

impl fmt::Display for TypeResolution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(implementation-type-resolution (revision {}) (selection {}) (assessments",
            self.index_revision, self.selection
        )?;
        for (id, assessment) in &self.assessments {
            write!(f, " ({id} {assessment})")?;
        }
        f.write_str("))")
    }
}

impl ImplementationHead {
    /// Replay support and bind it to this exact head, substitution and query.
    /// This validates type applicability only, not implementation-world coherence.
    pub fn verify_type_evidence(
        &self,
        evidence: &TypeEvidence,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
    ) -> Result<(), EvidenceError> {
        if self.interface.is_none() {
            return Err(crate::ptc::ProofError::Invalid.into());
        }
        self.verify_subject_type_evidence(evidence, subject, interface_arguments, context, budget)
    }

    pub fn verify_type_evidence_with_domains(
        &self,
        evidence: &TypeEvidence,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
        domains: &BTreeMap<DeclarationId, Term>,
    ) -> Result<(), EvidenceError> {
        self.verify_type_evidence_with_layouts(
            evidence,
            subject,
            interface_arguments,
            context,
            budget,
            domains,
            None,
        )
    }

    pub fn verify_type_evidence_with_layouts(
        &self,
        evidence: &TypeEvidence,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<(), EvidenceError> {
        self.verify_type_evidence_with_runtime_domains(
            evidence,
            subject,
            interface_arguments,
            context,
            budget,
            domains,
            &BTreeMap::new(),
            layouts,
        )
    }

    pub fn verify_type_evidence_with_runtime_domains(
        &self,
        evidence: &TypeEvidence,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
        domains: &BTreeMap<DeclarationId, Term>,
        runtime_domains: &BTreeMap<nir::RuntimeId, Term>,
        layouts: Option<&nir::program::Package>,
    ) -> Result<(), EvidenceError> {
        if self.interface.is_none() {
            return Err(crate::ptc::ProofError::Invalid.into());
        }
        self.verify_subject_evidence_with_domains(
            evidence,
            subject,
            interface_arguments,
            context,
            budget,
            domains,
            runtime_domains,
            layouts,
            |proof, budget| context.verify_proof(proof, budget),
        )
    }

    pub(super) fn verify_subject_type_evidence(
        &self,
        evidence: &TypeEvidence,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
    ) -> Result<(), EvidenceError> {
        self.verify_subject_evidence_with(
            evidence,
            subject,
            interface_arguments,
            context,
            budget,
            |proof, budget| context.verify_proof(proof, budget),
        )
    }

    pub(super) fn verify_subject_evidence_with(
        &self,
        evidence: &TypeEvidence,
        subject: &Term,
        interface_arguments: &[Term],
        context: &Context,
        budget: Budget,
        verify_requirement: impl FnMut(&crate::ptc::Proof, Budget) -> Result<(), crate::ptc::ProofError>,
    ) -> Result<(), EvidenceError> {
        self.verify_subject_evidence_with_domains(
            evidence,
            subject,
            interface_arguments,
            context,
            budget,
            &BTreeMap::new(),
            &BTreeMap::new(),
            None,
            verify_requirement,
        )
    }
}

// An implementation can be checked inside its own declaration telescope.
// Reusing that exact immutable binder is domain evidence; an unrelated rigid
// input, or substitution that changes its dependent domain, is not.
#[cfg(test)]
fn validate_head_arguments(
    binders: &[nir::DeclarationParameter],
    domains: &[nir::Term],
    arguments: &[nir::Term],
    fuel: &mut usize,
) -> Result<(), nir::NominalAdmissionError> {
    validate_head_arguments_with_domains(
        binders,
        domains,
        arguments,
        &BTreeMap::new(),
        None,
        None,
        fuel,
    )
}

#[cfg(test)]
fn validate_head_arguments_with_domains(
    binders: &[nir::DeclarationParameter],
    domains: &[Term],
    arguments: &[Term],
    evidence: &BTreeMap<DeclarationId, Term>,
    context: Option<(&Context, usize)>,
    layouts: Option<&nir::program::Package>,
    fuel: &mut usize,
) -> Result<(), nir::NominalAdmissionError> {
    validate_head_arguments_with_runtime_domains(
        binders,
        domains,
        arguments,
        evidence,
        &BTreeMap::new(),
        context,
        layouts,
        fuel,
    )
}

fn validate_head_arguments_with_runtime_domains(
    binders: &[nir::DeclarationParameter],
    domains: &[Term],
    arguments: &[Term],
    evidence: &BTreeMap<DeclarationId, Term>,
    runtime_domains: &BTreeMap<nir::RuntimeId, Term>,
    context: Option<(&Context, usize)>,
    layouts: Option<&nir::program::Package>,
    fuel: &mut usize,
) -> Result<(), nir::NominalAdmissionError> {
    if binders.len() != arguments.len() {
        return Err("implementation argument count mismatch".into());
    }
    let ids: Vec<_> = binders.iter().map(|binder| binder.declaration).collect();
    let frames = context.map_or(&[][..], |(context, _)| context.scope());
    let substitution =
        nir::DeclarationSubstitution::bounded(&ids, domains, arguments, frames, fuel)?;
    for (index, (binder, argument)) in binders.iter().zip(arguments).enumerate() {
        let declared = domains
            .get(index)
            .unwrap_or(&nir::Term::Primitive(nir::Primitive::Type));
        let domain = substitution.instantiate_bounded(declared, fuel)?;
        nir::type_computations::charge_term(argument, fuel)?;
        // Type inputs need scope and sort admission, already checked by the
        // substitution. They are not closed runtime or comptime value payloads.
        if domain == Term::Primitive(nir::Primitive::Type) {
            if argument.sort() != Sort::Type {
                return Err("implementation Type argument sort mismatch".into());
            }
            continue;
        }
        if matches!(binder.sort, nir::Sort::ComptimeValue | nir::Sort::Runtime)
            && *argument
                == (nir::Term::Rigid {
                    declaration: binder.declaration,
                    sort: binder.sort,
                })
            && domain == *declared
        {
            continue;
        }
        if let Term::Rigid {
            declaration,
            sort: Sort::ComptimeValue | Sort::Runtime,
        } = argument
        {
            if let Some(actual) = evidence.get(declaration) {
                nir::type_computations::charge_term(actual, fuel)?;
                if matches!(binder.sort, Sort::ComptimeValue | Sort::Runtime)
                    && (actual == &domain
                        || match context {
                            Some((context, max_depth)) => {
                                equivalent_domains(context, actual, &domain, max_depth, fuel)?
                            }
                            None => false,
                        })
                {
                    continue;
                }
                return Err("implementation rigid argument domain mismatch".into());
            }
        }
        let mut symbolic = |value: &Term, expected: &Term, fuel: &mut usize| {
            let projected;
            let actual = match value {
                Term::Rigid {
                    declaration,
                    sort: Sort::ComptimeValue | Sort::Runtime,
                } => evidence.get(declaration),
                Term::ComptimeCall(call) if value.sort() == Sort::ComptimeValue => Some(&call.ty),
                Term::NormalForm {
                    head,
                    sort: Sort::ComptimeValue,
                    arguments,
                } => {
                    let Some(package) = layouts else {
                        return Ok(false);
                    };
                    let Some(result_ty) = package.normal_form_results.get(head) else {
                        return Ok(false);
                    };
                    let Some(descriptor) = package
                        .normal_forms
                        .iter()
                        .find(|meta| meta.declaration == *head)
                    else {
                        return Ok(false);
                    };
                    if descriptor.parameters.len() != arguments.len() {
                        return Ok(false);
                    }
                    let ids: Vec<_> = descriptor
                        .parameters
                        .iter()
                        .map(|param| param.declaration)
                        .collect();
                    let domains: Vec<_> = descriptor
                        .parameters
                        .iter()
                        .map(|param| param.ty.clone())
                        .collect();
                    let substitution = nir::DeclarationSubstitution::bounded(
                        &ids, &domains, arguments, frames, fuel,
                    )
                    .map_err(|error| match error {
                        nir::type_computations::Error::Budget => nir::NominalAdmissionError::Budget,
                        error => nir::NominalAdmissionError::Invalid(error.to_string()),
                    })?;
                    projected = Some(substitution.instantiate_bounded(result_ty, fuel).map_err(
                        |error| match error {
                            nir::type_computations::Error::Budget => {
                                nir::NominalAdmissionError::Budget
                            }
                            error => nir::NominalAdmissionError::Invalid(error.to_string()),
                        },
                    )?);
                    projected.as_ref()
                }
                Term::RuntimeField { .. } => {
                    projected = nir::runtime_fields::declared_domain(
                        value,
                        evidence,
                        runtime_domains,
                        layouts,
                        frames,
                        fuel,
                    )?;
                    projected.as_ref()
                }
                Term::Runtime(id) => runtime_domains.get(id),
                _ => return Ok(false),
            };
            let Some(actual) = actual else {
                return Ok(false);
            };
            nir::type_computations::charge_term(actual, fuel)?;
            Ok(actual == expected
                || match context {
                    Some((context, depth)) => {
                        equivalent_domains(context, actual, expected, depth, fuel)?
                    }
                    None => false,
                })
        };
        // The declaration substitution above has already established binder
        // scopes and sorts. Check its value directly with the shared kernel;
        // a legacy boolean declaration wrapper would erase query failures.
        nir::value_admission::validate(
            argument,
            &domain,
            frames,
            fuel,
            &mut nir::value_admission::DomainQueries {
                layout: &mut |ty, variant, fuel| {
                    let package = layouts.ok_or_else(|| {
                        nir::NominalAdmissionError::from(
                            "nominal value admission requires declaration layout evidence",
                        )
                    })?;
                    nir::normal_forms::query_nominal_value_fields(package, ty, variant, fuel)
                },
                declared: &mut symbolic,
                collection: &mut |domain, fuel| {
                    let Some(package) = layouts else {
                        return Ok(None);
                    };
                    nir::normal_forms::list_element_budgeted(package, domain, fuel)
                },
                callable: &mut |_, _, _| Ok(None),
                target: layouts.and_then(|package| package.target),
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod captured_head_domains {
    use super::*;

    #[test]
    fn domain_relations_preserve_resource_unknown_and_counterexample_outcomes() {
        use nir::NominalAdmissionError as Error;
        let id = |local| DeclarationId { package: 92, local };
        let var = |local| Term::Rigid {
            declaration: id(local),
            sort: Sort::Type,
        };
        let nf = |input| Term::NormalForm {
            head: id(10),
            sort: Sort::Type,
            arguments: vec![input],
        };
        let (a, b) = (var(1), var(2));
        let (left, right) = (nf(a.clone()), nf(b.clone()));
        let mut context = Context::default();
        context.assume(Formula::equal(a, b));
        let mut fuel = 100_000;
        assert!(
            matches!(equivalent_domains(&context, &left, &right, 128, &mut fuel),
            Err(Error::Unresolved(reason)) if reason.contains("UnvalidatedModel"))
        );
        assert!(fuel > 0);
        context.admit_congruence(id(10));
        let mut fuel = 100_000;
        assert_eq!(
            equivalent_domains(&context, &left, &right, 128, &mut fuel),
            Ok(true)
        );
        let cost = 100_000 - fuel;
        // PTC reserves a fraction of the current allowance for propagation
        // and learning. Smaller budgets can therefore take a cheaper proof
        // path; a generous run's cost is not a minimum-success threshold.
        let mut exhausted = 0;
        for steps in 0..cost {
            let mut remaining = steps;
            match equivalent_domains(&context, &left, &right, 128, &mut remaining) {
                Err(Error::Budget) => exhausted += 1,
                Ok(true) => {}
                result => panic!("unexpected result at {steps}: {result:?}"),
            }
            assert!(remaining <= steps);
        }
        assert!(exhausted > 0);
        assert_eq!(
            equivalent_domains(&context, &left, &right, 128, &mut { cost }),
            Ok(true)
        );
        assert_eq!(
            equivalent_domains(
                &Context::default(),
                &Term::Primitive(nir::Primitive::Bool),
                &Term::Primitive(nir::Primitive::Char),
                128,
                &mut 10_000
            ),
            Ok(false)
        );
        assert!(matches!(
            equivalent_domains(&context, &Term::Bool(true), &right, 128, &mut 10_000),
            Err(Error::Invalid(_))
        ));
        let escaped = Term::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        };
        assert!(matches!(
            equivalent_domains(&Context::default(), &escaped, &right, 128, &mut 10_000),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn equivalent_domains_refutes_proven_disequality_under_unvalidated_associated_context() {
        use nir::NominalAdmissionError as Error;
        let id = |local| DeclarationId { package: 94, local };
        let var = |local| Term::Rigid {
            declaration: id(local),
            sort: Sort::Type,
        };
        let r = var(1);
        let s = var(2);
        let reader_iface = id(10);
        let buf_reader_head = id(11);
        let assoc_member = id(12);
        let buf_reader_of_r = Term::Nominal {
            declaration: buf_reader_head,
            arguments: vec![r.clone()],
        };
        let assoc_lhs = Term::AssociatedType {
            origin: Box::new(nir::AssociatedTypeOrigin {
                interface: reader_iface,
                member: assoc_member,
            }),
            arguments: vec![],
            subject: Box::new(buf_reader_of_r.clone()),
        };
        let assoc_rhs = Term::AssociatedType {
            origin: Box::new(nir::AssociatedTypeOrigin {
                interface: reader_iface,
                member: assoc_member,
            }),
            arguments: vec![],
            subject: Box::new(r.clone()),
        };
        let mut context = Context::default();
        context.admit_nominal_constructor(buf_reader_head);
        context.assume(Formula::equal(assoc_lhs, assoc_rhs));

        let ptr_r = Term::Pointer(Box::new(r.clone()));
        let mut fuel = 100_000;
        assert_eq!(
            equivalent_domains(&context, &r, &ptr_r, 128, &mut fuel),
            Ok(false)
        );
        assert_eq!(
            equivalent_domains(&context, &buf_reader_of_r, &ptr_r, 128, &mut fuel),
            Ok(false)
        );
        assert!(matches!(
            equivalent_domains(&context, &r, &s, 128, &mut fuel),
            Err(Error::Unresolved(reason)) if reason.contains("UnvalidatedModel")
        ));
    }

    #[test]
    fn nested_head_domain_queries_do_not_collapse_unknown_to_mismatch() {
        use nir::NominalAdmissionError as Error;
        let id = |local| DeclarationId { package: 93, local };
        let var = |local| Term::Rigid {
            declaration: id(local),
            sort: Sort::Type,
        };
        let nf = |input| Term::NormalForm {
            head: id(10),
            sort: Sort::Type,
            arguments: vec![input],
        };
        let expected = nf(var(1));
        let actual = nf(var(2));
        let value = Term::Rigid {
            declaration: id(3),
            sort: Sort::ComptimeValue,
        };
        let domain = Term::Record(vec![("entry".into(), expected)]);
        let argument = Term::RecordValue(vec![("entry".into(), value)]);
        let domains = [domain];
        let arguments = [argument];
        let binders = nir::declaration_parameters(&[id(4)], &domains).unwrap();
        let evidence = BTreeMap::from([(id(3), actual)]);
        let mut context = Context::default();
        context.assume(Formula::equal(var(1), var(2)));
        let check = |context: &Context, fuel: &mut usize| {
            validate_head_arguments_with_domains(
                &binders,
                &domains,
                &arguments,
                &evidence,
                Some((context, 128)),
                None,
                fuel,
            )
        };
        assert!(matches!(
            check(&context, &mut 100_000),
            Err(Error::Unresolved(_))
        ));
        context.admit_congruence(id(10));
        let mut fuel = 100_000;
        check(&context, &mut fuel).unwrap();
        let cost = 100_000 - fuel;
        let mut exhausted = 0;
        for steps in 0..cost {
            let mut remaining = steps;
            match check(&context, &mut remaining) {
                Err(Error::Budget) => exhausted += 1,
                Ok(()) => {}
                result => panic!("unexpected result at {steps}: {result:?}"),
            }
            assert!(remaining <= steps);
        }
        assert!(exhausted > 0);
        check(&context, &mut { cost }).unwrap();
    }

    #[test]
    fn collection_arguments_share_recursive_value_admission_and_layout_evidence() {
        use nir::Primitive as P;
        use nir::normal_forms::{Head, Kind, Parameter, Role};
        let id = |local| DeclarationId { package: 81, local };
        let list = |element| Term::NormalForm {
            head: id(50),
            sort: Sort::Type,
            arguments: vec![element],
        };
        let value = |domain: &Term, fields| Term::NominalValue {
            ty: Box::new(domain.clone()),
            variant: None,
            fields,
        };
        let mut package = nir::program::Package {
            normal_forms: vec![Head {
                declaration: id(50),
                role: Role::TypeList,
                collector: None,
                parameters: vec![Parameter {
                    declaration: id(51),
                    binding: nir::program::LocalId {
                        owner: 50,
                        index: 0,
                    },
                    kind: Kind::Type,
                    ty: Term::Primitive(P::Type),
                }],
                requirements: vec![],
            }]
            .into(),
            ..Default::default()
        };
        let check = |domain: Term,
                     argument: Term,
                     package: Option<&nir::program::Package>,
                     evidence: &BTreeMap<DeclarationId, Term>,
                     fuel: &mut usize| {
            let domains = [domain];
            let binders = nir::declaration_parameters(&[id(1)], &domains).unwrap();
            validate_head_arguments_with_domains(
                &binders,
                &domains,
                &[argument],
                evidence,
                None,
                package,
                fuel,
            )
        };
        let types = list(Term::Primitive(P::Type));
        let bools = list(Term::Primitive(P::Bool));
        let evidence = BTreeMap::from([(id(2), Term::Primitive(P::Bool))]);
        let rigid = Term::Rigid {
            declaration: id(2),
            sort: Sort::ComptimeValue,
        };
        let nested = list(bools.clone());
        let records = Term::Record(vec![("values".into(), types.clone())]);
        let optional = Term::Optional(Box::new(bools.clone()));
        let cases = [
            (types.clone(), value(&types, vec![])),
            (types.clone(), value(&types, vec![Term::Primitive(P::U8)])),
            (bools.clone(), value(&bools, vec![])),
            (
                bools.clone(),
                value(&bools, vec![Term::Bool(true), rigid.clone()]),
            ),
            (
                nested.clone(),
                value(&nested, vec![value(&bools, vec![rigid.clone()])]),
            ),
            (
                records,
                Term::RecordValue(vec![(
                    "values".into(),
                    value(&types, vec![Term::Primitive(P::Bool)]),
                )]),
            ),
            (
                optional.clone(),
                Term::OptionalValue {
                    ty: Box::new(optional),
                    value: Some(Box::new(value(&bools, vec![Term::Bool(false)]))),
                },
            ),
        ];
        for (domain, argument) in &cases {
            check(
                domain.clone(),
                argument.clone(),
                Some(&package),
                &evidence,
                &mut 10000,
            )
            .unwrap();
            assert!(matches!(
                check(
                    domain.clone(),
                    argument.clone(),
                    Some(&package),
                    &evidence,
                    &mut 0
                ),
                Err(nir::NominalAdmissionError::Budget)
            ));
            check(
                domain.clone(),
                argument.clone(),
                Some(&package),
                &evidence,
                &mut 10000,
            )
            .unwrap();
            assert!(
                check(
                    domain.clone(),
                    argument.clone(),
                    None,
                    &evidence,
                    &mut 10000
                )
                .is_err()
            );
        }
        for invalid in [
            value(&bools, vec![Term::Primitive(P::Bool)]),
            value(&types, vec![Term::Bool(true)]),
            value(
                &bools,
                vec![Term::Bound {
                    depth: 0,
                    index: 0,
                    sort: Sort::ComptimeValue,
                }],
            ),
            Term::TupleValue(vec![Term::Primitive(P::Bool)]),
        ] {
            assert!(
                check(
                    bools.clone(),
                    invalid,
                    Some(&package),
                    &evidence,
                    &mut 10000
                )
                .is_err()
            );
        }
        assert!(
            check(
                bools.clone(),
                value(&bools, vec![rigid]),
                Some(&package),
                &BTreeMap::new(),
                &mut 10000
            )
            .is_err()
        );
        package.normal_forms[0].role = Role::Opaque;
        assert!(
            check(
                types.clone(),
                value(&types, vec![]),
                Some(&package),
                &evidence,
                &mut 10000
            )
            .is_err()
        );
        package.normal_forms[0].role = Role::TypeList;
        let duplicate_head = package.normal_forms[0].clone();
        package.normal_forms.push(duplicate_head);
        assert!(
            check(
                types.clone(),
                value(&types, vec![]),
                Some(&package),
                &evidence,
                &mut 10000
            )
            .is_err()
        );
    }

    #[test]
    fn completed_domains_admit_type_valued_indices_and_later_parameters() {
        let ids: Vec<_> = (1..=3)
            .map(|local| DeclarationId { package: 81, local })
            .collect();
        let type_domain = Term::Primitive(nir::Primitive::Type);
        let boolean = Term::Primitive(nir::Primitive::Bool);
        let domains = [
            type_domain.clone(),
            Term::Rigid {
                declaration: ids[0],
                sort: Sort::Type,
            },
            type_domain.clone(),
        ];
        let binders = nir::declaration_parameters(&ids, &domains).unwrap();
        let arguments = [type_domain.clone(), boolean.clone(), boolean.clone()];
        assert!(validate_head_arguments(&binders, &domains, &arguments, &mut 1000).is_ok());
        for invalid in [Term::Char('x'), Term::Bool(true)] {
            let arguments = [type_domain.clone(), boolean.clone(), invalid];
            assert!(validate_head_arguments(&binders, &domains, &arguments, &mut 1000).is_err());
        }
        let invalid = [type_domain, Term::Bool(true), Term::Bool(true)];
        assert!(validate_head_arguments(&binders, &domains, &invalid, &mut 1000).is_err());
        assert!(matches!(
            validate_head_arguments(&binders, &domains, &arguments, &mut 0),
            Err(nir::NominalAdmissionError::Budget)
        ));
        assert!(validate_head_arguments(&binders, &domains, &arguments, &mut 1000).is_ok());
    }

    #[test]
    fn symbolic_admission_requires_the_same_binder_and_unchanged_domain() {
        let t = nir::DeclarationParameter {
            declaration: DeclarationId {
                package: 81,
                local: 1,
            },
            sort: Sort::Type,
        };
        let v = nir::DeclarationParameter {
            declaration: DeclarationId {
                package: 81,
                local: 2,
            },
            sort: Sort::ComptimeValue,
        };
        let rigid = |parameter: nir::DeclarationParameter| Term::Rigid {
            declaration: parameter.declaration,
            sort: parameter.sort,
        };
        let binders = [t, v];
        let domains = [Term::Primitive(nir::Primitive::Type), rigid(t)];
        let symbolic = [rigid(t), rigid(v)];
        assert!(validate_head_arguments(&binders, &domains, &symbolic, &mut 1000).is_ok());
        assert!(
            validate_head_arguments(
                &binders,
                &domains,
                &[Term::Primitive(nir::Primitive::Bool), rigid(v)],
                &mut 1000
            )
            .is_err()
        );
        assert!(
            validate_head_arguments(
                &binders,
                &domains,
                &[
                    rigid(t),
                    Term::Rigid {
                        declaration: DeclarationId {
                            package: 81,
                            local: 3
                        },
                        sort: Sort::ComptimeValue
                    }
                ],
                &mut 1000
            )
            .is_err()
        );
        assert!(
            validate_head_arguments(
                &binders,
                &domains,
                &[Term::Primitive(nir::Primitive::Bool), Term::Bool(true)],
                &mut 1000
            )
            .is_ok()
        );
        assert!(
            validate_head_arguments(
                &binders,
                &domains,
                &[Term::Primitive(nir::Primitive::Bool), Term::Char('x')],
                &mut 1000
            )
            .is_err()
        );
        assert!(matches!(
            validate_head_arguments(&binders, &domains, &symbolic, &mut 0),
            Err(nir::NominalAdmissionError::Budget)
        ));
        assert!(validate_head_arguments(&binders, &domains, &symbolic, &mut 1000).is_ok());
    }
}

#[cfg(test)]
mod shared_requirement_budget {
    use super::*;

    fn matched(requirements: Vec<TypePredicate>) -> HeadMatch {
        HeadMatch {
            evidence: TypeEvidence {
                implementation: DeclarationId {
                    package: 92,
                    local: 1,
                },
                type_arguments: vec![],
                head_proofs: vec![],
                requirement_proofs: vec![],
                eligibility_proof: None,
            },
            requirements,
            requirement_budget: Budget {
                steps: 10,
                ..Default::default()
            },
        }
    }

    #[test]
    fn unused_negative_and_positive_work_reaches_later_requirements() {
        let context = Context::default();
        let mut allowances = Vec::new();
        let assessment =
            matched(vec![TypePredicate::Bool(true); 2]).discharge_metered_with(|goal, budget| {
                allowances.push(budget.steps);
                let cost = if allowances.len() == 1 { 3 } else { 30 };
                budget.steps = budget
                    .steps
                    .checked_sub(cost)
                    .expect("shared work available");
                context.prove(goal, Budget::default())
            });
        assert!(matches!(assessment, TypeAssessment::Applicable(_)));
        assert_eq!(allowances, [20, 37]);
    }

    #[test]
    fn negative_proof_uses_only_the_unspent_requirement_share() {
        let context = Context::default();
        let mut allowances = Vec::new();
        let assessment =
            matched(vec![TypePredicate::Bool(false)]).discharge_metered_with(|goal, budget| {
                allowances.push(budget.steps);
                budget.steps -= 5;
                context.prove(goal, Budget::default())
            });
        assert!(matches!(assessment, TypeAssessment::Excluded(_)));
        assert_eq!(allowances, [20, 15]);
    }

    #[test]
    fn queries_cannot_mint_work_or_publish_partial_evidence() {
        let context = Context::default();
        let predicates = vec![TypePredicate::Bool(true); 2];
        let inflated = matched(predicates.clone()).discharge_metered_with(|goal, budget| {
            budget.steps += 1;
            context.prove(goal, Budget::default())
        });
        assert!(matches!(inflated, TypeAssessment::Invalid(_)));
        let exhausted = matched(predicates.clone()).discharge_metered_with(|goal, budget| {
            budget.steps = 0;
            Outcome::Unknown {
                reason: crate::ptc::UnknownReason::BudgetExhausted,
                residual: goal,
            }
        });
        assert!(matches!(exhausted, TypeAssessment::BudgetExhausted));
        assert_eq!(exhausted.to_string(), "(pending (budget-exhausted))");
        let recovered = matched(predicates)
            .discharge_metered_with(|goal, budget| context.prove_metered(goal, budget));
        assert!(matches!(recovered, TypeAssessment::Applicable(_)));
    }

    #[test]
    fn independent_refutation_survives_an_earlier_resource_failure() {
        let context = Context::default();
        let mut calls = 0;
        let assessment = matched(vec![TypePredicate::Bool(true), TypePredicate::Bool(false)])
            .discharge_metered_with(|goal, budget| {
                calls += 1;
                if calls <= 2 {
                    budget.steps -= 1;
                    Outcome::Unknown {
                        reason: crate::ptc::UnknownReason::BudgetExhausted,
                        residual: goal,
                    }
                } else {
                    // Inject a checked independent proof at a known callback
                    // cost; PTC's own resource limits are tested separately.
                    budget.steps -= 1;
                    context.prove(goal, Budget::default())
                }
            });
        let TypeAssessment::Excluded(proof) = assessment else {
            panic!("independent negative evidence must still exclude: {assessment:?}");
        };
        context.verify_proof(&proof, Budget::default()).unwrap();
    }

    #[test]
    fn outer_disjointness_matches_ptc_for_unit_empty_errors_and_opaque_heads() {
        let mut context = Context::default();
        let tuple_head = DeclarationId {
            package: 93,
            local: 1,
        };
        let list_head = DeclarationId {
            package: 93,
            local: 2,
        };
        let opaque_head = DeclarationId {
            package: 94,
            local: 1,
        };
        context.admit_tuple_head(tuple_head);
        context.admit_list_inference_head(list_head);

        let head_for = |local, subject| ImplementationHead {
            parameter_types: Vec::new(),
            type_parameters: Vec::new(),
            requirements: Vec::new(),
            declaration: DeclarationId { package: 95, local },
            interface: None,
            interface_arguments: Vec::new(),
            subject,
        };

        let empty_tuple = Term::NormalForm {
            head: tuple_head,
            sort: Sort::Type,
            arguments: vec![Term::TupleValue(vec![])],
        };
        let unit = Term::Primitive(nir::Primitive::Unit);
        assert!(!matches!(
            head_for(1, Term::Tuple(Vec::new())).match_subject_types(
                &unit,
                &[],
                &context,
                Budget::default()
            ),
            Err(TypeAssessment::Excluded(_))
        ));
        assert!(!matches!(
            head_for(1, empty_tuple.clone()).match_subject_types(
                &unit,
                &[],
                &context,
                Budget::default()
            ),
            Err(TypeAssessment::Excluded(_))
        ));
        assert!(matches!(
            head_for(1, empty_tuple).match_subject_types(
                &Term::Primitive(nir::Primitive::Bool),
                &[],
                &context,
                Budget::default()
            ),
            Err(TypeAssessment::Excluded(_))
        ));

        let list_bool = Term::NormalForm {
            head: list_head,
            sort: Sort::Type,
            arguments: vec![Term::Primitive(nir::Primitive::Bool)],
        };
        assert!(matches!(
            head_for(2, list_bool).match_subject_types(&unit, &[], &context, Budget::default()),
            Err(TypeAssessment::Excluded(_))
        ));

        let opaque = Term::NormalForm {
            head: opaque_head,
            sort: Sort::Type,
            arguments: vec![Term::Primitive(nir::Primitive::Bool)],
        };
        assert!(matches!(
            head_for(3, opaque).match_subject_types(
                &Term::Primitive(nir::Primitive::Bool),
                &[],
                &context,
                Budget::default()
            ),
            Err(TypeAssessment::Pending(_))
        ));

        let empty_error = Term::ErrorResult {
            errors: Vec::new(),
            result: Box::new(Term::Primitive(nir::Primitive::Bool)),
        };
        assert!(!matches!(
            head_for(4, empty_error).match_subject_types(
                &Term::Primitive(nir::Primitive::Bool),
                &[],
                &context,
                Budget::default()
            ),
            Err(TypeAssessment::Excluded(_))
        ));
    }

    #[test]
    fn pending_value_fields_do_not_hide_later_value_index_mismatch() {
        let id = |local| DeclarationId { package: 96, local };
        let value = |local| Term::Rigid {
            declaration: id(local),
            sort: Sort::ComptimeValue,
        };
        let record = |enabled, tag| {
            Term::RecordValue(vec![("enabled".into(), enabled), ("tag".into(), tag)])
        };
        let domains = BTreeMap::from([(id(2), Term::Primitive(nir::Primitive::Bool))]);
        let context = Context::default();

        let head = ImplementationHead {
            parameter_types: Vec::new(),
            type_parameters: Vec::new(),
            requirements: Vec::new(),
            declaration: id(10),
            interface: Some(id(100)),
            interface_arguments: vec![record(Term::Bool(true), Term::Bool(false))],
            subject: Term::Primitive(nir::Primitive::Bool),
        };
        assert!(matches!(
            head.match_types_with_domains(
                &Term::Primitive(nir::Primitive::Bool),
                &[record(value(2), Term::Bool(true))],
                &context,
                Budget::default(),
                &domains,
            ),
            Err(TypeAssessment::ValueIndexMismatch { .. })
        ));

        let generic = ImplementationHead {
            parameter_types: vec![Term::Primitive(nir::Primitive::Bool)],
            type_parameters: vec![id(1)],
            requirements: Vec::new(),
            declaration: id(11),
            interface: Some(id(100)),
            interface_arguments: vec![record(value(1), Term::Bool(true))],
            subject: Term::Primitive(nir::Primitive::Bool),
        };
        let matched = generic
            .match_types_with_domains(
                &Term::Primitive(nir::Primitive::Bool),
                &[record(value(2), Term::Bool(true))],
                &context,
                Budget::default(),
                &domains,
            )
            .expect("symbolic record field binder should match caller rigid");
        assert_eq!(matched.type_arguments(), &[value(2)]);

        let repeated = ImplementationHead {
            parameter_types: vec![Term::Primitive(nir::Primitive::Bool)],
            type_parameters: vec![id(1)],
            requirements: Vec::new(),
            declaration: id(12),
            interface: Some(id(100)),
            interface_arguments: vec![
                value(1),
                Term::TupleValue(vec![value(1), Term::Bool(false)]),
            ],
            subject: Term::Primitive(nir::Primitive::Bool),
        };
        assert!(matches!(
            repeated.match_types_with_domains(
                &Term::Primitive(nir::Primitive::Bool),
                &[
                    value(2),
                    Term::TupleValue(vec![Term::Bool(true), Term::Bool(true)]),
                ],
                &context,
                Budget::default(),
                &domains,
            ),
            Err(TypeAssessment::ValueIndexMismatch { .. })
        ));

        let outer_rigid = ImplementationHead {
            parameter_types: Vec::new(),
            type_parameters: Vec::new(),
            requirements: Vec::new(),
            declaration: id(13),
            interface: Some(id(100)),
            interface_arguments: vec![record(value(2), Term::Bool(true))],
            subject: Term::Primitive(nir::Primitive::Bool),
        };
        outer_rigid
            .match_types_with_domains(
                &Term::Primitive(nir::Primitive::Bool),
                &[record(value(2), Term::Bool(true))],
                &context,
                Budget::default(),
                &domains,
            )
            .expect("matching identical outer rigid value field should succeed");

        let mixed_type_mismatch = ImplementationHead {
            parameter_types: Vec::new(),
            type_parameters: Vec::new(),
            requirements: Vec::new(),
            declaration: id(14),
            interface: Some(id(100)),
            interface_arguments: vec![
                record(Term::Bool(true), Term::Bool(true)),
                Term::Primitive(nir::Primitive::Char),
            ],
            subject: Term::Primitive(nir::Primitive::Bool),
        };
        assert!(matches!(
            mixed_type_mismatch.match_types_with_domains(
                &Term::Primitive(nir::Primitive::Bool),
                &[
                    record(value(2), Term::Bool(true)),
                    Term::Primitive(nir::Primitive::Bool),
                ],
                &context,
                Budget::default(),
                &domains,
            ),
            Err(TypeAssessment::Excluded(_))
        ));
    }
}
