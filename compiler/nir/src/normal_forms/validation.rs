//! Metadata checks for opaque definitions. Neither bodies nor heads reduce.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationError {
    Budget,
    Invalid(&'static str),
    Newtype(crate::newtypes::ValidationError),
}

impl ValidationError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Budget => "normal-form metadata validation budget exhausted",
            Self::Invalid(message) => message,
            Self::Newtype(error) => error.message(),
        }
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ValidationError {}

fn spend(fuel: &mut usize, amount: usize) -> Result<(), ValidationError> {
    *fuel = fuel.checked_sub(amount).ok_or(ValidationError::Budget)?;
    Ok(())
}

fn charge_term(term: &Term, fuel: &mut usize) -> Result<(), ValidationError> {
    crate::type_computations::charge_term(term, fuel).map_err(|_| ValidationError::Budget)
}

fn charge_predicate(predicate: &TypePredicate, fuel: &mut usize) -> Result<(), ValidationError> {
    crate::copy_budget::charge_predicate_substitution(predicate, &[], &[], fuel)
        .map_err(|_| ValidationError::Budget)
}

/// Validate the currently supported telescope and its executable-body metadata.
/// External opaque terms need not supply a local body; local head definitions do.
pub fn validate(package: &Package) -> Result<(), &'static str> {
    validate_in(package, &mut 100_000).map_err(|error| error.message())
}

pub fn validate_in(package: &Package, fuel: &mut usize) -> Result<(), ValidationError> {
    validate_declarations_in(package, fuel)?;
    validate_functions_in(package, fuel)
}

pub(crate) fn validate_declarations_in(
    package: &Package,
    fuel: &mut usize,
) -> Result<(), ValidationError> {
    use ValidationError::Invalid;
    crate::newtypes::validate_in(package, fuel).map_err(ValidationError::Newtype)?;
    spend(fuel, package.normal_forms.len())?;
    spend(fuel, package.structs.len())?;
    spend(fuel, package.enums.len())?;
    spend(fuel, package.newtypes.len())?;
    let nominal: BTreeSet<_> = package
        .structs
        .iter()
        .map(|s| s.declaration)
        .chain(package.enums.iter().map(|e| e.declaration))
        .chain(package.newtypes.iter().map(|n| n.declaration))
        .collect();
    let mut descriptors = BTreeMap::new();
    for head in &package.normal_forms {
        if descriptors.insert(head.declaration, head).is_some() {
            return Err(Invalid("duplicate normal-form head metadata"));
        }
    }
    for head in &package.normal_forms {
        spend(fuel, head.parameters.len())?;
        for parameter in &head.parameters {
            charge_term(&parameter.ty, fuel)?;
        }
        if head.role == Role::Tuple
            && (head.parameters.len() != 1
                || head.parameters[0].kind != Kind::Value
                || !matches!(&head.parameters[0].ty, Term::NormalForm { head: list, .. }
                    if descriptors.get(list).is_some_and(|list| list.is_type_list_instance(&head.parameters[0].ty))))
        {
            return Err(Invalid("Tuple head requires exactly one Type-list input"));
        }
        if head.role == Role::TypeList
            && (head.parameters.len() != 1 || head.parameters[0].kind != Kind::Type)
        {
            return Err(Invalid(
                "meta.List binding has an invalid constructor signature: expected exactly one Type input",
            ));
        }
        if head.role == Role::Array
            && (head.parameters.len() != 2
                || head.parameters[0].kind != Kind::Type
                || head.parameters[1].kind != Kind::Value
                || head.parameters[1].ty != Term::Primitive(Primitive::Usize))
        {
            return Err(Invalid(
                "Array binding has an invalid constructor signature: expected (Type, usize)",
            ));
        }
        if matches!(
            head.role,
            Role::MaybeUninitStorage | Role::ManuallyDropStorage
        ) && (head.parameters.len() != 1 || head.parameters[0].kind != Kind::Type)
        {
            return Err(Invalid(
                "storage wrapper binding has an invalid constructor signature: expected (Type)",
            ));
        }
        if head
            .collector
            .as_ref()
            .is_some_and(|entry| entry.slot.checked_add(1) != Some(head.parameters.len()))
        {
            return Err(Invalid("normal-form collector must be the final input"));
        }
        let mut prior = BTreeMap::new();
        let mut bindings = BTreeSet::new();
        for parameter in &head.parameters {
            if prior.contains_key(&parameter.declaration) || !bindings.insert(parameter.binding) {
                return Err(Invalid("duplicate normal-form input identity"));
            }
            match parameter.kind {
                Kind::Type => {
                    if parameter.ty != Term::Primitive(Primitive::Type) {
                        return Err(Invalid("normal-form Type input must have Type type"));
                    }
                }
                Kind::Value => {
                    if matches!(&parameter.ty, Term::Lift(_)) {
                        return Err(Invalid(
                            "normal-form head cannot accept a runtime lift domain",
                        ));
                    }
                    let supported = if head.role == Role::Array
                        && parameter.ty == Term::Primitive(Primitive::Usize)
                    {
                        true
                    } else {
                        supported_input_type_in_scope(
                            &parameter.ty,
                            |id, sort, _| Ok(prior.get(&id) == Some(&sort)),
                            |id| {
                                descriptors
                                    .get(&id)
                                    .is_some_and(|head| head.role == Role::Tuple)
                            },
                            |id| {
                                descriptors
                                    .get(&id)
                                    .is_some_and(|head| head.role == Role::TypeList)
                            },
                            |id| nominal.contains(&id),
                            package.target,
                            fuel,
                        )
                        .map_err(|_| ValidationError::Budget)?
                    };
                    if !supported {
                        return Err(Invalid(
                            "normal-form value input has an unsupported or forward-dependent type",
                        ));
                    }
                }
            }
            prior.insert(
                parameter.declaration,
                if parameter.kind == Kind::Type {
                    Sort::Type
                } else {
                    Sort::of_comptime_domain(&parameter.ty)
                },
            );
        }
        spend(fuel, head.requirements.len())?;
        for predicate in &head.requirements {
            charge_predicate(predicate, fuel)?;
        }
    }
    Ok(())
}

pub(crate) fn validate_functions_in(
    package: &Package,
    fuel: &mut usize,
) -> Result<(), ValidationError> {
    use ValidationError::Invalid;
    spend(fuel, package.functions.len())?;
    if package.functions.len() <= 16 {
        for (i, function) in package.functions.iter().enumerate() {
            if package.functions[..i]
                .iter()
                .any(|prev| prev.declaration == function.declaration)
            {
                return Err(Invalid("duplicate function declaration"));
            }
        }
    } else {
        let mut seen = BTreeSet::new();
        for function in &package.functions {
            if !seen.insert(function.declaration) {
                return Err(Invalid("duplicate function declaration"));
            }
        }
    }
    if package.normal_forms.is_empty() {
        if package
            .functions
            .iter()
            .any(|f| f.phase == FunctionPhase::NormalForm)
        {
            return Err(Invalid(
                "normal-form definition is missing its ordered input metadata",
            ));
        }
        return Ok(());
    }
    // Fast path for required-computation snapshots where functions are small
    // and none of them is a normal-form definition.
    let mut matched_any = false;
    if package.functions.len() <= 8 {
        for function in &package.functions {
            let has_head = package
                .normal_forms
                .iter()
                .any(|h| h.declaration == function.declaration);
            if has_head {
                matched_any = true;
                break;
            }
            if function.phase == FunctionPhase::NormalForm {
                return Err(Invalid(
                    "normal-form definition is missing its ordered input metadata",
                ));
            }
        }
        if !matched_any {
            return Ok(());
        }
    }
    let descriptors: BTreeMap<_, _> = package
        .normal_forms
        .iter()
        .map(|head| (head.declaration, head))
        .collect();
    for function in &package.functions {
        let Some(&head) = descriptors.get(&function.declaration) else {
            if function.phase == FunctionPhase::NormalForm {
                return Err(Invalid(
                    "normal-form definition is missing its ordered input metadata",
                ));
            }
            continue;
        };
        if function.phase != FunctionPhase::NormalForm || !function.pure {
            return Err(Invalid(
                "normal-form metadata requires a pure opaque definition",
            ));
        }
        let mut types = Vec::new();
        let mut values = Vec::new();
        for parameter in &head.parameters {
            match parameter.kind {
                Kind::Type => types.push(parameter.declaration),
                Kind::Value => values.push(parameter),
            }
        }
        // Formation must retain both ordinary predicates and trait capability
        // obligations, including when the non-invocable body is omitted later.
        spend(fuel, function.requirements.len())?;
        for predicate in &function.requirements {
            charge_predicate(predicate, fuel)?;
        }
        spend(fuel, function.capabilities.len())?;
        for capability in &function.capabilities {
            charge_term(&capability.subject, fuel)?;
            spend(fuel, capability.interface_arguments.len())?;
            for argument in &capability.interface_arguments {
                charge_term(argument, fuel)?;
            }
        }
        charge_term(&function.signature, fuel)?;
        spend(fuel, function.type_parameters.len())?;
        spend(fuel, function.parameters.len())?;
        let count = function
            .requirements
            .len()
            .checked_add(function.capabilities.len())
            .ok_or(Invalid("normal-form contract count overflow"))?;
        if head.requirements.len() != count
            || head.requirements[..function.requirements.len()] != function.requirements
            || !head.requirements[function.requirements.len()..].iter().zip(&function.capabilities)
                .all(|(predicate, capability)| matches!(predicate, TypePredicate::Trait(retained) if retained == capability))
        {
            return Err(Invalid("normal-form contracts disagree with the checked definition"));
        }
        if function.type_parameters != types
            || !function
                .parameters
                .iter()
                .copied()
                .eq(values.iter().map(|p| p.binding))
        {
            return Err(Invalid(
                "normal-form input identities disagree with the checked body",
            ));
        }
        let Term::Function { parameters, result } = &function.signature else {
            return Err(Invalid("normal-form body signature is not a function"));
        };
        if (matches!(
            head.role,
            Role::Tuple
                | Role::TypeList
                | Role::Array
                | Role::MaybeUninitStorage
                | Role::ManuallyDropStorage
        ) && **result != Term::Primitive(Primitive::Type))
            || result.sort() != Sort::Type
            || parameters.len() != values.len()
            || parameters
                .iter()
                .zip(values)
                .any(|(actual, input)| actual.sort != Sort::ComptimeValue || actual.ty != input.ty)
        {
            return Err(Invalid(
                "normal-form body signature disagrees with its input telescope",
            ));
        }
    }
    Ok(())
}
