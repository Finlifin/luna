//! Resolve phase availability only after the common implementation relationship.
use super::*;
use hir::ImplementationPhase;
use nir::program::TypePredicate;

fn slot(phase: ImplementationPhase) -> usize {
    match phase {
        ImplementationPhase::Runtime => 0,
        ImplementationPhase::Comptime => 1,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhaseSelection {
    Selected {
        relationship: DeclarationId,
        contribution: DeclarationId,
        phase: ImplementationPhase,
    },
    Missing {
        relationship: DeclarationId,
        phase: ImplementationPhase,
    },
    Unselected(Selection),
}

impl fmt::Display for PhaseSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Selected {
                relationship,
                contribution,
                phase,
            } => write!(
                f,
                "(phase-selection (relationship {relationship}) (phase {phase}) (contribution {contribution}))"
            ),
            Self::Missing {
                relationship,
                phase,
            } => write!(
                f,
                "(missing-phase (relationship {relationship}) (phase {phase}))"
            ),
            Self::Unselected(selection) => write!(f, "(phase-unselected {selection})"),
        }
    }
}

/// Alpha-bound head identity. Normal-form bodies are never unfolded and free
/// declaration identities are retained. Only applicability conditions use
/// logical equivalence; heads themselves retain structural identity.
#[derive(PartialEq, Eq)]
struct Relationship {
    interface: Option<DeclarationId>,
    domains: Vec<Term>,
    subject: Term,
    arguments: Vec<Term>,
    requirements: Vec<TypePredicate>,
    sorts: Vec<Sort>,
}

fn predicate_scope(predicate: &TypePredicate) -> Result<(), nir::TypeError> {
    match predicate {
        TypePredicate::Bool(_) | TypePredicate::IntLe(..) => Ok(()),
        TypePredicate::Trait(requirement) => {
            requirement.subject.check_scope(&[])?;
            for argument in &requirement.interface_arguments {
                argument.check_scope(&[])?;
            }
            Ok(())
        }
        TypePredicate::Equal(left, right) => {
            left.check_scope(&[])?;
            right.check_scope(&[])
        }
        TypePredicate::Kind(ty, _)
        | TypePredicate::NotSized(ty)
        | TypePredicate::InUniverse(ty, _)
        | TypePredicate::Qualified(ty, _)
        | TypePredicate::HasSlot { subject: ty, .. } => ty.check_scope(&[]),
        TypePredicate::HasField { subject, field } => {
            subject.check_scope(&[])?;
            field.check_scope(&[])
        }
        TypePredicate::Matches {
            subject, pattern, ..
        } => {
            subject.check_scope(&[])?;
            let mut stack = vec![pattern];
            while let Some(pat) = stack.pop() {
                match pat {
                    nir::MatchPattern::Wild | nir::MatchPattern::Head(_) => {}
                    nir::MatchPattern::Exact(t) => t.check_scope(&[])?,
                    nir::MatchPattern::Tuple(items) | nir::MatchPattern::Or(items) => {
                        stack.extend(items);
                    }
                }
            }
            Ok(())
        }
        TypePredicate::Compatible { left, right, .. }
        | TypePredicate::BvUnsignedLe { left, right, .. }
        | TypePredicate::BvSignedLe { left, right, .. }
        | TypePredicate::RowSubset { left, right, .. }
        | TypePredicate::RowDisjoint { left, right, .. } => {
            left.check_scope(&[])?;
            right.check_scope(&[])
        }
        TypePredicate::HasHeadShape { subject, .. } => subject.check_scope(&[]),
        TypePredicate::IntCongruent { .. } => Ok(()),
        TypePredicate::RowContains { row, label, .. } => {
            row.check_scope(&[])?;
            match label {
                nir::RowLabel::Error(ty) => ty.check_scope(&[]),
                nir::RowLabel::Effect(op) => {
                    for arg in &op.arguments {
                        arg.check_scope(&[])?;
                    }
                    Ok(())
                }
            }
        }
        TypePredicate::Subtype { sub, sup } => {
            sub.check_scope(&[])?;
            sup.check_scope(&[])
        }
        TypePredicate::PredicateCall { arguments, .. } => {
            for argument in arguments {
                argument.check_scope(&[])?;
            }
            Ok(())
        }
        TypePredicate::Not(inner) => predicate_scope(inner),
        TypePredicate::And(parts) | TypePredicate::Or(parts) => {
            for part in parts {
                predicate_scope(part)?;
            }
            Ok(())
        }
    }
}

impl Relationship {
    fn new(head: &ImplementationHead, budget: &mut Budget) -> Result<Self, Error> {
        budget.steps = super::applicability::validate(head, &head.subject, &[], *budget)
            .map_err(|_| Error::BudgetExhausted)?;
        budget.steps = budget
            .steps
            .checked_sub(head.type_parameters.len())
            .ok_or(Error::BudgetExhausted)?;
        let parameters = head
            .parameter_binders()
            .map_err(|e| Error::InvalidPhaseHead(e.to_string()))?;
        let bind = |term: &Term| {
            term.check_scope(&[])
                .map_err(|e| Error::InvalidPhaseHead(e.to_string()))?;
            term.abstract_parameters(&parameters)
                .map_err(|e| Error::InvalidPhaseHead(e.to_string()))
        };
        let arguments: Vec<_> = parameters
            .iter()
            .enumerate()
            .map(|(index, p)| Term::Bound {
                depth: 0,
                index,
                sort: p.sort,
            })
            .collect();
        let frames = vec![parameters.iter().map(|p| p.sort).collect()];
        let requirements = head
            .requirements
            .iter()
            .map(|p| {
                predicate_scope(p).map_err(|e| Error::InvalidPhaseHead(e.to_string()))?;
                p.instantiate_parameters_in_scope(&parameters, &arguments, &frames)
                    .map_err(|e| Error::InvalidPhaseHead(e.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            interface: head.interface,
            domains: if head.parameter_types.is_empty() {
                vec![Term::Primitive(nir::Primitive::Type); parameters.len()]
            } else {
                head.parameter_types
                    .iter()
                    .map(bind)
                    .collect::<Result<_, _>>()?
            },
            subject: bind(&head.subject)?,
            arguments: head
                .interface_arguments
                .iter()
                .map(bind)
                .collect::<Result<_, _>>()?,
            requirements,
            sorts: parameters.iter().map(|parameter| parameter.sort).collect(),
        })
    }

    fn equivalent(&self, other: &Self, budget: &mut Budget) -> Result<bool, Error> {
        if self.interface != other.interface
            || self.domains != other.domains
            || self.subject != other.subject
            || self.arguments != other.arguments
            || self.sorts != other.sorts
        {
            return Ok(false);
        }
        if self.requirements == other.requirements {
            return Ok(true);
        }
        // Only the applicability conditions enter PTC. Head identity remains
        // structural, and no caller premises may make two declarations appear
        // equivalent in just one use site.
        use crate::ptc::{Context, Formula, Outcome, UnknownReason};
        let context = Context::with_scope(vec![self.sorts.clone()]);
        for (premise, conclusion) in [
            (&self.requirements, &other.requirements),
            (&other.requirements, &self.requirements),
        ] {
            for predicate in premise.iter().chain(conclusion) {
                nir::copy_budget::charge_predicate_substitution(
                    predicate,
                    &[],
                    &[],
                    &mut budget.steps,
                )
                .map_err(|_| Error::BudgetExhausted)?;
            }
            let premise = Formula::And(premise.iter().map(Formula::from_predicate).collect());
            let conclusion = Formula::And(conclusion.iter().map(Formula::from_predicate).collect());
            match context.prove_metered(premise.implies(conclusion), budget) {
                Outcome::Entailed(_) => {}
                Outcome::NotEntailed(_) => return Ok(false),
                Outcome::Unknown {
                    reason: UnknownReason::BudgetExhausted,
                    ..
                } => {
                    return Err(Error::BudgetExhausted);
                }
                Outcome::Unknown { reason, .. } => {
                    return Err(Error::UndeterminedPhaseRelationship(format!("{reason:?}")));
                }
                Outcome::IllFormed(message) => return Err(Error::InvalidPhaseHead(message)),
            }
        }
        Ok(true)
    }
}

impl Index {
    /// Admit a contribution to a common relationship. Equivalent normalized
    /// heads with complementary phases share one selection/coherence entry.
    /// Same-phase duplicates remain separate entries for ordinary coherence to
    /// reject. The returned identity names the relationship, not necessarily
    /// this contribution. All validation precedes publication.
    pub fn insert_phase(
        &mut self,
        head: ImplementationHead,
        phase: ImplementationPhase,
        mut budget: Budget,
    ) -> Result<DeclarationId, Error> {
        spend(&mut budget.steps)?;
        if self.contributions.contains(&head.declaration)
            || self.named_contributions.contains(&head.declaration)
        {
            return Err(Error::DuplicateDeclaration(head.declaration));
        }
        self.check_ownership(&head, &mut budget.steps, budget.max_depth)?;
        let identity = Relationship::new(&head, &mut budget)?;
        let wanted = slot(phase);
        let opposite = 1 - wanted;
        // Preserve exact per-entry budget accounting without scanning every
        // unrelated interface and already-paired entry in `self.entries`.
        budget.steps = budget
            .steps
            .checked_sub(self.entries.len())
            .ok_or(Error::BudgetExhausted)?;
        let mut complement = None;
        if let Some(interface) = head.interface
            && let Some(candidates) = self.single_phase_by_interface[opposite].get(&interface)
        {
            for &id in candidates {
                let entry = &self.entries[&id];
                if entry.phases[wanted].is_some() {
                    continue;
                }
                let other = Relationship::new(&entry.head, &mut budget)?;
                if identity.equivalent(&other, &mut budget)? {
                    if complement.replace(id).is_some() {
                        return Err(Error::AmbiguousPhaseRelationship);
                    }
                }
            }
        }
        if let Some(id) = complement {
            let Some(entry) = self.entries.get_mut(&id) else {
                return Err(Error::InvalidPhaseHead(
                    "phase complement relationship missing from index".into(),
                ));
            };
            self.contributions.insert(head.declaration);
            entry.phases[wanted] = Some(head.declaration);
            if let Some(interface) = head.interface
                && let Some(list) = self.single_phase_by_interface[opposite].get_mut(&interface)
            {
                list.retain(|&existing| existing != id);
            }
            self.revision += 1;
            return Ok(id);
        }
        let declaration = head.declaration;
        let interface = head.interface;
        self.insert(head, budget)?;
        let Some(entry) = self.entries.get_mut(&declaration) else {
            return Err(Error::InvalidPhaseHead(
                "inserted implementation missing from index".into(),
            ));
        };
        entry.phases = [None, None];
        entry.phases[wanted] = Some(declaration);
        if wanted != 0
            && let Some(interface) = interface
        {
            if let Some(list) = self.single_phase_by_interface[0].get_mut(&interface) {
                list.retain(|&existing| existing != declaration);
            }
            self.single_phase_by_interface[wanted]
                .entry(interface)
                .or_default()
                .push(declaration);
        }
        Ok(declaration)
    }

    /// Admit a named implementation (`impl:name` / `derive:name`) with its phase,
    /// excluded from global `ImplSlot` / `BlanketList` lookup and global coherence.
    pub fn insert_named_phase(
        &mut self,
        name: impl Into<String>,
        head: ImplementationHead,
        phase: ImplementationPhase,
        mut budget: Budget,
    ) -> Result<DeclarationId, Error> {
        spend(&mut budget.steps)?;
        if self.contributions.contains(&head.declaration)
            || self.named_contributions.contains(&head.declaration)
        {
            return Err(Error::DuplicateDeclaration(head.declaration));
        }
        let declaration = head.declaration;
        self.insert_named_metered(name, head, &mut budget)?;
        let wanted = slot(phase);
        if let Some(entry) = self.named_entries.get_mut(&declaration) {
            entry.phases = [None, None];
            entry.phases[wanted] = Some(declaration);
        }
        Ok(declaration)
    }

    /// Re-insert an already-verified implementation entry during incremental
    /// upstream world hydration, preserving exact phase slots and contribution
    /// identities without re-running phase-complement search.
    pub fn insert_hydrated_entry(
        &mut self,
        head: ImplementationHead,
        phases: nir::program::ImplementationPhases,
        complementary_decl: Option<DeclarationId>,
        budget: Budget,
    ) -> Result<(), Error> {
        let declaration = head.declaration;
        let interface = head.interface;
        self.insert(head, budget)?;
        let Some(entry) = self.entries.get_mut(&declaration) else {
            return Err(Error::InvalidPhaseHead(
                "hydrated implementation missing from index".to_string(),
            ));
        };
        match (phases.runtime, phases.comptime) {
            (true, false) => {
                entry.phases = [Some(declaration), None];
            }
            (false, true) => {
                entry.phases = [None, Some(declaration)];
                if let Some(interface) = interface {
                    if let Some(list) = self.single_phase_by_interface[0].get_mut(&interface) {
                        list.retain(|&existing| existing != declaration);
                    }
                    self.single_phase_by_interface[1]
                        .entry(interface)
                        .or_default()
                        .push(declaration);
                }
            }
            (true, true) => {
                let comp = complementary_decl.unwrap_or(declaration);
                entry.phases = [Some(declaration), Some(comp)];
                self.contributions.insert(comp);
                if let Some(interface) = interface
                    && let Some(list) = self.single_phase_by_interface[0].get_mut(&interface)
                {
                    list.retain(|&existing| existing != declaration);
                }
            }
            (false, false) => {
                entry.phases = [None, None];
                if let Some(interface) = interface
                    && let Some(list) = self.single_phase_by_interface[0].get_mut(&interface)
                {
                    list.retain(|&existing| existing != declaration);
                }
            }
        }
        Ok(())
    }

    /// The type resolver selects across both phases. Never filter candidates
    /// by phase: a missing contribution on that winner is a terminal result.
    /// Returned type arguments belong positionally to either alpha-bound head;
    /// method/associated contracts and phase membership still need checking.
    pub fn select_phase(
        &self,
        resolution: &TypeResolution,
        phase: ImplementationPhase,
    ) -> PhaseSelection {
        if !self.type_resolution_is_current(resolution) {
            return PhaseSelection::Unselected(Selection::StaleIndex);
        }
        let Selection::Selected(relationship) = resolution.selection else {
            return PhaseSelection::Unselected(resolution.selection.clone());
        };
        let Some(entry) = self.entries.get(&relationship) else {
            return PhaseSelection::Unselected(Selection::InvalidCandidate(relationship));
        };
        match entry.phases[slot(phase)] {
            Some(contribution) => PhaseSelection::Selected {
                relationship,
                contribution,
                phase,
            },
            None => PhaseSelection::Missing {
                relationship,
                phase,
            },
        }
    }
}
