//! Nominal newtype declarations. Representation queries are explicit; they
//! never rewrite a nominal term during equality, member or trait lookup.
use crate::program::{TraitRequirement, TypePredicate};
use crate::{DeclarationId, Sort, Term, TypeError};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Newtype {
    pub declaration: DeclarationId,
    pub name: String,
    pub type_parameters: Vec<DeclarationId>,
    /// Empty retains the all-Type telescope used by existing declarations.
    pub parameter_types: Vec<Term>,
    /// Lexical captures occupy the identity suffix but precede own parameters semantically.
    pub capture_count: usize,
    pub requirements: Vec<TypePredicate>,
    pub capabilities: Vec<TraitRequirement>,
    pub representation: Term,
}

impl Newtype {
    pub fn parameter_binders(&self) -> Result<Vec<crate::DeclarationParameter>, TypeError> {
        if self.capture_count > self.type_parameters.len() {
            return Err(TypeError::ArgumentCount {
                expected: self.type_parameters.len(),
                actual: self.capture_count,
            });
        }
        crate::nominal_parameters::binders(&self.type_parameters, &self.parameter_types)
    }

    pub fn validate_completed_arguments(
        &self,
        arguments: &[Term],
        fuel: &mut usize,
    ) -> Result<(), crate::nominal_parameters::AdmissionError> {
        self.validate_completed_arguments_with_layouts(arguments, fuel, |_, _, _| {
            Err("nominal value admission requires declaration layout evidence".into())
        })
    }

    /// Preserve capture-first domain admission when payload layout evidence is
    /// available. Stored argument order and type identity stay unchanged.
    pub fn validate_completed_arguments_with_layouts(
        &self,
        arguments: &[Term],
        fuel: &mut usize,
        layout: impl FnMut(
            &Term,
            Option<u32>,
            &mut usize,
        ) -> Result<Vec<Term>, crate::NominalAdmissionError>,
    ) -> Result<(), crate::NominalAdmissionError> {
        self.validate_completed_arguments_with_layouts_in(arguments, fuel, layout, None)
    }

    pub fn validate_completed_arguments_with_layouts_in(
        &self,
        arguments: &[Term],
        fuel: &mut usize,
        layout: impl FnMut(
            &Term,
            Option<u32>,
            &mut usize,
        ) -> Result<Vec<Term>, crate::NominalAdmissionError>,
        target: Option<crate::target::TargetData>,
    ) -> Result<(), crate::NominalAdmissionError> {
        self.validate_completed_arguments_with_evidence_in(
            arguments,
            fuel,
            layout,
            |_, _, _| false,
            target,
        )
    }

    /// Residual invocation may supply independent declaration-domain evidence.
    /// Completed admission above remains closed to symbolic value inputs.
    pub fn validate_completed_arguments_with_evidence(
        &self,
        arguments: &[Term],
        fuel: &mut usize,
        layout: impl FnMut(
            &Term,
            Option<u32>,
            &mut usize,
        ) -> Result<Vec<Term>, crate::NominalAdmissionError>,
        declared: impl FnMut(&Term, &Term, &mut usize) -> bool,
    ) -> Result<(), crate::NominalAdmissionError> {
        self.validate_completed_arguments_with_evidence_in(arguments, fuel, layout, declared, None)
    }

    pub fn validate_completed_arguments_with_evidence_in(
        &self,
        arguments: &[Term],
        fuel: &mut usize,
        layout: impl FnMut(
            &Term,
            Option<u32>,
            &mut usize,
        ) -> Result<Vec<Term>, crate::NominalAdmissionError>,
        declared: impl FnMut(&Term, &Term, &mut usize) -> bool,
        target: Option<crate::target::TargetData>,
    ) -> Result<(), crate::NominalAdmissionError> {
        self.validate_completed_arguments_with_collections_in(
            arguments,
            fuel,
            layout,
            declared,
            |_, _| Ok(None),
            target,
        )
    }

    /// Collection domains require independent representation evidence, including
    /// when a captured parameter supplies the element type.
    pub fn validate_completed_arguments_with_collections_in(
        &self,
        arguments: &[Term],
        fuel: &mut usize,
        mut layout: impl FnMut(
            &Term,
            Option<u32>,
            &mut usize,
        ) -> Result<Vec<Term>, crate::NominalAdmissionError>,
        mut declared: impl FnMut(&Term, &Term, &mut usize) -> bool,
        mut collection: impl FnMut(
            &Term,
            &mut usize,
        ) -> Result<Option<Term>, crate::NominalAdmissionError>,
        target: Option<crate::target::TargetData>,
    ) -> Result<(), crate::NominalAdmissionError> {
        self.admit_arguments_in_scope(
            arguments,
            &[],
            fuel,
            &mut crate::value_admission::DomainQueries {
                layout: &mut layout,
                declared: &mut |value, domain, fuel| Ok(declared(value, domain, fuel)),
                collection: &mut collection,
                callable: &mut |_, _, _| Ok(None),
                target,
            },
        )
        .map(|_| ())
    }

    /// Captures occupy trailing slots in the type identity but begin the
    /// declaration sweep. Return the checked inputs in their stored order.
    pub fn admit_arguments_in_scope<'a>(
        &self,
        arguments: &'a [Term],
        frames: &'a [Vec<Sort>],
        fuel: &mut usize,
        queries: &mut crate::value_admission::DomainQueries<'_, '_>,
    ) -> Result<crate::AdmittedArguments<'a>, crate::NominalAdmissionError> {
        let first = self
            .type_parameters
            .len()
            .checked_sub(self.capture_count)
            .ok_or("invalid newtype capture count")?;
        crate::nominal_parameters::admit_in_order(
            &self.type_parameters,
            &self.parameter_types,
            arguments,
            crate::DeclarationInputScope::Caller(frames),
            first,
            fuel,
            queries,
        )
        .map_err(|failure| failure.reason)
    }

    pub fn instantiate_representation(&self, arguments: &[Term]) -> Result<Term, TypeError> {
        self.instantiate_representation_in_scope(arguments, &[])
    }

    pub fn instantiate_representation_in_scope(
        &self,
        arguments: &[Term],
        frames: &[Vec<Sort>],
    ) -> Result<Term, TypeError> {
        let actual = self.representation.sort();
        if actual != Sort::Type {
            return Err(TypeError::WrongSort {
                expected: Sort::Type,
                actual,
            });
        }
        self.parameter_binders()?;
        crate::DeclarationSubstitution::new(
            &self.type_parameters,
            &self.parameter_types,
            arguments,
            frames,
        )?
        .instantiate(&self.representation)
    }
}

impl fmt::Display for Newtype {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(newtype (id {}) (name ", self.declaration)?;
        crate::display::string(f, &self.name)?;
        f.write_str(") (type-parameters")?;
        for parameter in &self.type_parameters {
            write!(f, " {parameter}")?;
        }
        write!(f, ") (captures {}) (parameter-types", self.capture_count)?;
        for domain in &self.parameter_types {
            write!(f, " {domain}")?;
        }
        f.write_str(") (capabilities")?;
        for capability in &self.capabilities {
            write!(f, " {capability}")?;
        }
        f.write_str(") (requires")?;
        for requirement in &self.requirements {
            write!(f, " {requirement}")?;
        }
        write!(f, ") (representation {}))", self.representation)
    }
}

/// Validate declaration metadata independently of executable casts. A newtype
/// cannot borrow the identity of a struct or enum to obtain its operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationError {
    Budget,
    Invalid(&'static str),
}

impl ValidationError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Budget => "newtype metadata validation budget exhausted",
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

/// Compatibility entry for callers without a shared declaration allowance.
pub fn validate(package: &crate::program::Package) -> Result<(), &'static str> {
    validate_in(package, &mut 100_000).map_err(|error| error.message())
}

/// Validate metadata without reducing opaque heads. Index construction, domain
/// inspection, representation substitution and contracts share caller fuel.
pub fn validate_in(
    package: &crate::program::Package,
    fuel: &mut usize,
) -> Result<(), ValidationError> {
    use ValidationError::Invalid;
    metadata_spend(fuel, package.structs.len())?;
    metadata_spend(fuel, package.enums.len())?;
    metadata_spend(fuel, package.newtypes.len())?;
    let mut identities = std::collections::BTreeSet::new();
    for definition in &package.structs {
        identities.insert(definition.declaration);
    }
    for definition in &package.enums {
        identities.insert(definition.declaration);
    }
    for definition in &package.newtypes {
        metadata_spend(fuel, definition.type_parameters.len())?;
        metadata_spend(fuel, definition.parameter_types.len())?;
        for domain in &definition.parameter_types {
            metadata_term(domain, fuel)?;
        }
        if !identities.insert(definition.declaration) {
            return Err(Invalid("duplicate nominal newtype identity"));
        }
        let binders = definition
            .parameter_binders()
            .map_err(|_| Invalid("invalid newtype parameter domains"))?;
        let mut parameters = std::collections::BTreeMap::new();
        let own = binders.len() - definition.capture_count;
        for index in (own..binders.len()).chain(0..own) {
            let parameter = &binders[index];
            if let Some(domain) = definition.parameter_types.get(index) {
                validate_contract_capture(domain, &parameters, fuel)?;
            }
            parameters.insert(parameter.declaration, parameter.sort);
        }
        let arguments = binders
            .iter()
            .map(|parameter| Term::Rigid {
                declaration: parameter.declaration,
                sort: parameter.sort,
            })
            .collect::<Vec<_>>();
        definition
            .representation_budgeted(&arguments, &[], fuel)
            .map_err(|error| match error {
                ConversionError::Budget => ValidationError::Budget,
                _ => Invalid("invalid or excessively large newtype representation or telescope"),
            })?;
        validate_contract_capture(&definition.representation, &parameters, fuel).map_err(
            |reason| {
                if reason == Invalid("newtype contract has an undeclared captured parameter") {
                    Invalid("newtype representation has an undeclared captured parameter")
                } else {
                    reason
                }
            },
        )?;
        // Formation premises are part of the same closed declaration as its
        // representation. Even a constant representation may capture types
        // solely through a capability or requirement.
        metadata_spend(fuel, definition.capabilities.len())?;
        for capability in &definition.capabilities {
            validate_contract_capture(&capability.subject, &parameters, fuel)?;
            metadata_spend(fuel, capability.interface_arguments.len())?;
            for argument in &capability.interface_arguments {
                validate_contract_capture(argument, &parameters, fuel)?;
            }
        }
        metadata_spend(fuel, definition.requirements.len())?;
        let mut predicates: Vec<_> = definition.requirements.iter().collect();
        while let Some(predicate) = predicates.pop() {
            match predicate {
                TypePredicate::Bool(_) => {}
                TypePredicate::Equal(left, right) => {
                    validate_contract_capture(left, &parameters, fuel)?;
                    validate_contract_capture(right, &parameters, fuel)?;
                }
                TypePredicate::IntLe(left, right) => {
                    for id in [left.variable, right.variable].into_iter().flatten() {
                        validate_contract_capture(
                            &Term::Rigid {
                                declaration: id,
                                sort: Sort::ComptimeValue,
                            },
                            &parameters,
                            fuel,
                        )?;
                    }
                }
                TypePredicate::Kind(ty, _)
                | TypePredicate::NotSized(ty)
                | TypePredicate::InUniverse(ty, _)
                | TypePredicate::Qualified(ty, _)
                | TypePredicate::HasSlot { subject: ty, .. } => {
                    validate_contract_capture(ty, &parameters, fuel)?;
                }
                TypePredicate::HasField { subject, field } => {
                    validate_contract_capture(subject, &parameters, fuel)?;
                    validate_contract_capture(field, &parameters, fuel)?;
                }
                TypePredicate::Matches {
                    subject, pattern, ..
                } => {
                    validate_contract_capture(subject, &parameters, fuel)?;
                    let mut patterns = vec![pattern];
                    while let Some(pat) = patterns.pop() {
                        metadata_spend(fuel, 1)?;
                        match pat {
                            crate::MatchPattern::Wild | crate::MatchPattern::Head(_) => {}
                            crate::MatchPattern::Exact(term) => {
                                validate_contract_capture(term, &parameters, fuel)?;
                            }
                            crate::MatchPattern::Tuple(items) | crate::MatchPattern::Or(items) => {
                                metadata_spend(fuel, items.len())?;
                                patterns.extend(items);
                            }
                        }
                    }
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
                    validate_contract_capture(left, &parameters, fuel)?;
                    validate_contract_capture(right, &parameters, fuel)?;
                }
                TypePredicate::HasHeadShape { subject, .. } => {
                    validate_contract_capture(subject, &parameters, fuel)?;
                }
                TypePredicate::IntCongruent { .. } => {}
                TypePredicate::RowContains { row, label, .. } => {
                    validate_contract_capture(row, &parameters, fuel)?;
                    match label {
                        crate::RowLabel::Error(ty) => {
                            validate_contract_capture(ty, &parameters, fuel)?;
                        }
                        crate::RowLabel::Effect(op) => {
                            for arg in &op.arguments {
                                validate_contract_capture(arg, &parameters, fuel)?;
                            }
                        }
                    }
                }
                TypePredicate::PredicateCall { arguments, .. } => {
                    metadata_spend(fuel, arguments.len())?;
                    for argument in arguments {
                        validate_contract_capture(argument, &parameters, fuel)?;
                    }
                }
                TypePredicate::Trait(capability) => {
                    validate_contract_capture(&capability.subject, &parameters, fuel)?;
                    metadata_spend(fuel, capability.interface_arguments.len())?;
                    for argument in &capability.interface_arguments {
                        validate_contract_capture(argument, &parameters, fuel)?;
                    }
                }
                TypePredicate::Not(inner) => {
                    metadata_spend(fuel, 1)?;
                    predicates.push(inner);
                }
                TypePredicate::And(parts) | TypePredicate::Or(parts) => {
                    metadata_spend(fuel, parts.len())?;
                    predicates.extend(parts);
                }
            }
        }
    }
    Ok(())
}

fn validate_contract_capture(
    term: &Term,
    parameters: &std::collections::BTreeMap<DeclarationId, Sort>,
    fuel: &mut usize,
) -> Result<(), ValidationError> {
    let mut free = std::collections::BTreeMap::new();
    let mut inconsistent_sort = false;
    crate::type_computations::visit_expanded_term(
        term,
        fuel,
        128,
        &std::collections::BTreeMap::new(),
        &mut |term| {
            if let Term::Rigid { declaration, sort } = term {
                if free
                    .insert(*declaration, *sort)
                    .is_some_and(|previous| previous != *sort)
                {
                    inconsistent_sort = true;
                }
            }
        },
    )
    .map_err(|_| ValidationError::Budget)?;
    if inconsistent_sort {
        return Err(ValidationError::Invalid(
            "invalid newtype contract parameters",
        ));
    }
    if free
        .into_iter()
        .any(|(parameter, sort)| parameters.get(&parameter) != Some(&sort))
    {
        return Err(ValidationError::Invalid(
            "newtype contract has an undeclared captured parameter",
        ));
    }
    Ok(())
}

fn metadata_spend(fuel: &mut usize, amount: usize) -> Result<(), ValidationError> {
    *fuel = fuel.checked_sub(amount).ok_or(ValidationError::Budget)?;
    Ok(())
}

fn metadata_term(term: &Term, fuel: &mut usize) -> Result<(), ValidationError> {
    crate::type_computations::charge_term(term, fuel).map_err(|_| ValidationError::Budget)
}

/// The operation changes ownership of the whole input value; it neither reads
/// a field nor provides evidence for Copy/Clone/Drop on either endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Wrap,
    Unwrap,
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Wrap => "wrap",
            Self::Unwrap => "unwrap",
        })
    }
}

/// Declaration-side proof of a single representation edge. Private fields
/// prevent assembling a cast from two unrelated types with compatible layouts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversion {
    declaration: DeclarationId,
    direction: Direction,
    source: Term,
    target: Term,
}

impl Conversion {
    pub fn declaration(&self) -> DeclarationId {
        self.declaration
    }

    pub fn direction(&self) -> Direction {
        self.direction
    }

    pub fn source(&self) -> &Term {
        &self.source
    }

    pub fn target(&self) -> &Term {
        &self.target
    }
}

impl fmt::Display for Conversion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(newtype-conversion (declaration {}) (direction {}) (source {}) (target {}))",
            self.declaration, self.direction, self.source, self.target
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConversionError {
    Budget,
    Type(TypeError),
    DuplicateIdentity(DeclarationId),
}

impl fmt::Display for ConversionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Budget => f.write_str("newtype representation query budget exhausted"),
            Self::Type(error) => write!(f, "invalid newtype representation query: {error}"),
            Self::DuplicateIdentity(id) => write!(f, "ambiguous newtype declaration {id}"),
        }
    }
}

impl std::error::Error for ConversionError {}

fn spend(fuel: &mut usize, amount: usize) -> Result<(), ConversionError> {
    match fuel.checked_sub(amount) {
        Some(left) => {
            *fuel = left;
            Ok(())
        }
        None => {
            *fuel = 0;
            Err(ConversionError::Budget)
        }
    }
}

fn charge(ty: &Term, fuel: &mut usize) -> Result<(), ConversionError> {
    crate::type_computations::charge_term(ty, fuel).map_err(|_| {
        *fuel = 0;
        ConversionError::Budget
    })
}

impl Newtype {
    /// Bound validation, substitution and output copying before allocating the
    /// instantiated representation. The caller's frames remain explicit.
    pub fn representation_budgeted(
        &self,
        arguments: &[Term],
        frames: &[Vec<Sort>],
        fuel: &mut usize,
    ) -> Result<Term, ConversionError> {
        let result = self
            .representation_substitution(arguments, frames, fuel)
            .and_then(|substitution| substitution.instantiate_bounded(&self.representation, fuel));
        result.map_err(|error| match error {
            crate::type_computations::Error::Scope(error) => ConversionError::Type(error),
            _ => {
                *fuel = 0;
                ConversionError::Budget
            }
        })
    }

    /// Shared preparation for representation-only queries and complete instance
    /// construction. Argument identity order retains the lexical capture suffix.
    pub(crate) fn representation_substitution<'a>(
        &self,
        arguments: &'a [Term],
        frames: &'a [Vec<Sort>],
        fuel: &mut usize,
    ) -> Result<crate::DeclarationSubstitution<'a>, crate::type_computations::Error> {
        use crate::type_computations::Error;
        if self.capture_count > self.type_parameters.len() {
            return Err(Error::Scope(TypeError::ArgumentCount {
                expected: self.type_parameters.len(),
                actual: self.capture_count,
            }));
        }
        let actual = self.representation.sort();
        if actual != Sort::Type {
            return Err(Error::Scope(TypeError::WrongSort {
                expected: Sort::Type,
                actual,
            }));
        }
        crate::DeclarationSubstitution::bounded(
            &self.type_parameters,
            &self.parameter_types,
            arguments,
            frames,
            fuel,
        )
    }
}

/// Query one explicit edge after endpoint type elaboration. This is not a type
/// equality solver: callers must discharge endpoint formation obligations and
/// retain their usual type-equality evidence. It never unfolds opaque heads,
/// searches a path through multiple wrappers, or compares sizes/alignments.
/// `None` means no direct newtype conversion, while errors are never absence.
pub fn conversion(
    definitions: &[Newtype],
    source: &Term,
    target: &Term,
    frames: &[Vec<Sort>],
    fuel: &mut usize,
) -> Result<Option<Conversion>, ConversionError> {
    conversion_from(definitions.iter(), source, target, frames, fuel)
}

pub fn conversion_from<'a>(
    definitions: impl IntoIterator<Item = &'a Newtype> + Clone,
    source: &Term,
    target: &Term,
    frames: &[Vec<Sort>],
    fuel: &mut usize,
) -> Result<Option<Conversion>, ConversionError> {
    conversion_with(source, target, frames, fuel, |declaration, fuel| {
        let mut found = None;
        for definition in definitions.clone() {
            spend(fuel, 1)?;
            if definition.declaration == declaration {
                if found.is_some() {
                    return Err(ConversionError::DuplicateIdentity(declaration));
                }
                found = Some(definition);
            }
        }
        Ok(found)
    })
}

/// Query only endpoint declarations in an already identity-checked registry.
/// The resolver must return its unique current definition, charge any additional
/// traversal it performs, and propagate failures instead of reporting absence.
/// This does not cache formation evidence or specialize a declaration instance.
pub fn conversion_with<'a>(
    source: &Term,
    target: &Term,
    frames: &[Vec<Sort>],
    fuel: &mut usize,
    mut lookup: impl FnMut(DeclarationId, &mut usize) -> Result<Option<&'a Newtype>, ConversionError>,
) -> Result<Option<Conversion>, ConversionError> {
    for ty in [source, target] {
        charge(ty, fuel)?;
        if ty.sort() != Sort::Type {
            return Err(ConversionError::Type(TypeError::WrongSort {
                expected: Sort::Type,
                actual: ty.sort(),
            }));
        }
    }
    spend(fuel, frames.len())?;
    for frame in frames {
        spend(fuel, frame.len())?;
    }
    source.check_scope(frames).map_err(ConversionError::Type)?;
    target.check_scope(frames).map_err(ConversionError::Type)?;
    // Identity conversions belong to the general conversion layer, not to a
    // representation edge, even if malformed metadata is self-referential.
    if source == target {
        return Ok(None);
    }
    for (nominal, representation, direction) in [
        (source, target, Direction::Unwrap),
        (target, source, Direction::Wrap),
    ] {
        let Term::Nominal {
            declaration,
            arguments,
        } = nominal
        else {
            continue;
        };
        spend(fuel, 1)?;
        if let Some(definition) = lookup(*declaration, fuel)? {
            if definition.declaration != *declaration {
                return Err(ConversionError::DuplicateIdentity(*declaration));
            }
            let instantiated = definition.representation_budgeted(arguments, frames, fuel)?;
            charge(&instantiated, fuel)?;
            charge(representation, fuel)?;
            if instantiated == *representation {
                charge(source, fuel)?;
                charge(target, fuel)?;
                return Ok(Some(Conversion {
                    declaration: *declaration,
                    direction,
                    source: source.clone(),
                    target: target.clone(),
                }));
            }
        }
    }
    Ok(None)
}

/// Recheck a concrete IIR descriptor against its complete nominal instance key.
/// Its representation is already substituted; key arguments must not be applied
/// a second time to the now-empty declaration telescope.
pub fn instance_conversion(
    definition: &Newtype,
    key: &Term,
    source: &Term,
    target: &Term,
    fuel: &mut usize,
) -> Result<Option<Conversion>, ConversionError> {
    for ty in [key, source, target, &definition.representation] {
        charge(ty, fuel)?;
        if ty.sort() != Sort::Type {
            return Err(ConversionError::Type(TypeError::WrongSort {
                expected: Sort::Type,
                actual: ty.sort(),
            }));
        }
        ty.check_scope(&[]).map_err(ConversionError::Type)?;
    }
    if !definition.type_parameters.is_empty() {
        return Err(ConversionError::Type(TypeError::ArgumentCount {
            expected: 0,
            actual: definition.type_parameters.len(),
        }));
    }
    if !matches!(key, Term::Nominal {declaration,..} if *declaration == definition.declaration) {
        return Err(ConversionError::DuplicateIdentity(definition.declaration));
    }
    if source == target {
        return Ok(None);
    }
    let direction = if key == source && definition.representation == *target {
        Direction::Unwrap
    } else if key == target && definition.representation == *source {
        Direction::Wrap
    } else {
        return Ok(None);
    };
    charge(source, fuel)?;
    charge(target, fuel)?;
    Ok(Some(Conversion {
        declaration: definition.declaration,
        direction,
        source: source.clone(),
        target: target.clone(),
    }))
}
