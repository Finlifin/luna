//! Formation contracts for transparent aliases. These declarations create no
//! nominal type identity; a check merely guards evaluation of an alias body.
use crate::program::{TraitRequirement, TypePredicate};
use crate::{DeclarationId, DeclarationParameter, Term, TypeError};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Contract {
    pub declaration: DeclarationId,
    pub parameters: Vec<DeclarationId>,
    /// Empty preserves the all-Type telescope; otherwise one domain per binder.
    pub parameter_types: Vec<Term>,
    pub requirements: Vec<TypePredicate>,
    pub capabilities: Vec<TraitRequirement>,
}

impl Contract {
    pub fn parameter_binders(&self) -> Result<Vec<DeclarationParameter>, TypeError> {
        crate::nominal_parameters::binders(&self.parameters, &self.parameter_types)
    }
}

impl fmt::Display for Contract {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(type-alias-contract (declaration {}) (parameters",
            self.declaration
        )?;
        for parameter in &self.parameters {
            write!(f, " {parameter}")?;
        }
        f.write_str(") (domains")?;
        for domain in &self.parameter_types {
            write!(f, " {domain}")?;
        }
        f.write_str(") (requires")?;
        for requirement in &self.requirements {
            write!(f, " {requirement}")?;
        }
        f.write_str(") (capabilities")?;
        for capability in &self.capabilities {
            write!(f, " {capability}")?;
        }
        f.write_str("))")
    }
}

/// Resource failure does not establish that a formation contract is invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationError {
    Budget,
    Invalid(&'static str),
}

impl ValidationError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Budget => "alias contract validation budget exhausted",
            Self::Invalid(message) => message,
        }
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ValidationError {}

/// Compatibility entry for callers that do not yet own a shared allowance.
pub fn validate(contracts: &[Contract]) -> Result<(), &'static str> {
    validate_in(contracts, &mut 100_000).map_err(ValidationError::message)
}

/// Validate formation evidence using the caller's allowance, including failure.
pub fn validate_in(contracts: &[Contract], fuel: &mut usize) -> Result<(), ValidationError> {
    admit_in(contracts, fuel).map(drop)
}

/// Positions refer to the declaration snapshot that admitted these contracts.
/// A dependent slot still needs substitution and admission at the use site.
pub(crate) struct AdmittedContract {
    pub position: usize,
    pub dependent_slots: BTreeSet<usize>,
}

pub(crate) fn admit_in(
    contracts: &[Contract],
    fuel: &mut usize,
) -> Result<BTreeMap<DeclarationId, AdmittedContract>, ValidationError> {
    use ValidationError::Invalid;
    charge(fuel, contracts.len())?;
    let mut admitted = BTreeMap::new();
    for (position, contract) in contracts.iter().enumerate() {
        charge(fuel, contract.parameters.len())?;
        charge(fuel, contract.parameter_types.len())?;
        if admitted.contains_key(&contract.declaration) {
            return Err(Invalid("duplicate alias contract identity"));
        }
        let parameters: BTreeSet<_> = contract.parameters.iter().copied().collect();
        if parameters.len() != contract.parameters.len() {
            return Err(Invalid("duplicate alias contract parameter"));
        }
        for domain in &contract.parameter_types {
            charge_term(domain, fuel)?;
        }
        let binders = contract
            .parameter_binders()
            .map_err(|_| Invalid("invalid alias contract parameter domains"))?;
        let positions: std::collections::BTreeMap<_, _> = binders
            .iter()
            .enumerate()
            .map(|(index, binder)| (binder.declaration, (binder.sort, index)))
            .collect();
        // Domains form a telescope: only earlier binders are in scope.
        let mut dependent_slots = BTreeSet::new();
        for (index, domain) in contract.parameter_types.iter().enumerate() {
            let references = domain
                .rigid_parameters()
                .map_err(|_| Invalid("invalid alias contract parameter sorts"))?;
            if !references.is_empty() {
                dependent_slots.insert(index);
            }
            if references.into_iter().any(|(id, sort)| {
                !positions
                    .get(&id)
                    .is_some_and(|(expected, position)| *expected == sort && *position < index)
            }) {
                return Err(Invalid(
                    "alias contract domain has an unavailable parameter",
                ));
            }
        }
        enum Work<'a> {
            Term(&'a Term),
            Predicate(&'a TypePredicate),
            MatchPattern(&'a crate::MatchPattern),
            Capability(&'a TraitRequirement),
        }
        charge(fuel, contract.capabilities.len())?;
        charge(fuel, contract.requirements.len())?;
        let mut pending: Vec<_> = contract
            .capabilities
            .iter()
            .map(Work::Capability)
            .chain(contract.requirements.iter().map(Work::Predicate))
            .collect();
        while let Some(node) = pending.pop() {
            match node {
                Work::Term(term) => {
                    charge_term(term, fuel)?;
                    term.check_scope(&[])
                        .map_err(|_| Invalid("invalid alias contract scope"))?;
                    if term
                        .rigid_parameters()
                        .map_err(|_| Invalid("invalid alias contract parameter sorts"))?
                        .into_iter()
                        .any(|(id, sort)| {
                            !positions
                                .get(&id)
                                .is_some_and(|(expected, _)| *expected == sort)
                        })
                    {
                        return Err(Invalid("alias contract has an undeclared parameter"));
                    }
                }
                Work::Capability(capability) => {
                    charge(fuel, capability.interface_arguments.len().saturating_add(1))?;
                    pending.push(Work::Term(&capability.subject));
                    pending.extend(capability.interface_arguments.iter().map(Work::Term));
                }
                Work::Predicate(predicate) => match predicate {
                    TypePredicate::Bool(_) => {}
                    TypePredicate::Equal(a, b) => {
                        charge(fuel, 2)?;
                        pending.extend([Work::Term(a), Work::Term(b)]);
                    }
                    TypePredicate::IntLe(a, b) => {
                        for id in [a.variable, b.variable].into_iter().flatten() {
                            charge(fuel, 1)?;
                            if !positions.get(&id).is_some_and(|(expected, _)| {
                                *expected == crate::Sort::ComptimeValue
                            }) {
                                return Err(Invalid("alias contract has an undeclared parameter"));
                            }
                        }
                    }
                    TypePredicate::Kind(ty, _)
                    | TypePredicate::NotSized(ty)
                    | TypePredicate::InUniverse(ty, _)
                    | TypePredicate::Qualified(ty, _)
                    | TypePredicate::HasSlot { subject: ty, .. } => {
                        charge(fuel, 1)?;
                        pending.push(Work::Term(ty));
                    }
                    TypePredicate::HasField { subject, field } => {
                        charge(fuel, 2)?;
                        pending.extend([Work::Term(subject), Work::Term(field)]);
                    }
                    TypePredicate::Matches {
                        subject, pattern, ..
                    } => {
                        charge(fuel, 2)?;
                        pending.push(Work::Term(subject));
                        pending.push(Work::MatchPattern(pattern));
                    }
                    TypePredicate::Compatible { left, right, .. }
                    | TypePredicate::Subtype {
                        sub: left,
                        sup: right,
                    }
                    | TypePredicate::BvUnsignedLe { left, right, .. }
                    | TypePredicate::BvSignedLe { left, right, .. }
                    | TypePredicate::RowSubset { left, right, .. }
                    | TypePredicate::RowDisjoint { left, right, .. } => {
                        charge(fuel, 2)?;
                        pending.extend([Work::Term(left), Work::Term(right)]);
                    }
                    TypePredicate::HasHeadShape { subject, .. } => {
                        charge(fuel, 1)?;
                        pending.push(Work::Term(subject));
                    }
                    TypePredicate::IntCongruent { .. } => {}
                    TypePredicate::RowContains { row, label, .. } => {
                        charge(fuel, 1)?;
                        pending.push(Work::Term(row));
                        match label {
                            crate::RowLabel::Error(ty) => {
                                charge(fuel, 1)?;
                                pending.push(Work::Term(ty));
                            }
                            crate::RowLabel::Effect(op) => {
                                charge(fuel, op.arguments.len())?;
                                pending.extend(op.arguments.iter().map(Work::Term));
                            }
                        }
                    }
                    TypePredicate::PredicateCall { arguments, .. } => {
                        charge(fuel, arguments.len().saturating_add(1))?;
                        pending.extend(arguments.iter().map(Work::Term));
                    }
                    TypePredicate::Trait(capability) => {
                        charge(fuel, 1)?;
                        pending.push(Work::Capability(capability));
                    }
                    TypePredicate::Not(inner) => {
                        charge(fuel, 1)?;
                        pending.push(Work::Predicate(inner));
                    }
                    TypePredicate::And(parts) | TypePredicate::Or(parts) => {
                        charge(fuel, parts.len())?;
                        pending.extend(parts.iter().map(Work::Predicate));
                    }
                },
                Work::MatchPattern(pattern) => match pattern {
                    crate::MatchPattern::Wild | crate::MatchPattern::Head(_) => {}
                    crate::MatchPattern::Exact(term) => {
                        charge(fuel, 1)?;
                        pending.push(Work::Term(term));
                    }
                    crate::MatchPattern::Tuple(items) | crate::MatchPattern::Or(items) => {
                        charge(fuel, items.len())?;
                        pending.extend(items.iter().map(Work::MatchPattern));
                    }
                },
            }
        }
        admitted.insert(
            contract.declaration,
            AdmittedContract {
                position,
                dependent_slots,
            },
        );
    }
    Ok(admitted)
}

fn charge(fuel: &mut usize, amount: usize) -> Result<(), ValidationError> {
    *fuel = fuel.checked_sub(amount).ok_or(ValidationError::Budget)?;
    Ok(())
}

fn charge_term(term: &Term, fuel: &mut usize) -> Result<(), ValidationError> {
    crate::type_computations::charge_term(term, fuel).map_err(|_| ValidationError::Budget)
}
