//! Declaration domains for trait indices. Identity and domain formation do not
//! establish an implementation, a runtime environment, or a program contract.
use crate::NominalAdmissionError as AdmissionError;
use crate::{DeclarationParameter, Primitive, Sort, Term, program::Trait};
use std::collections::{BTreeMap, BTreeSet};

impl Term {
    /// Structural index values have scalar or Type leaves. Only Type leaves
    /// participate in type equality; the enclosing record is a program value.
    pub fn is_structural_index_value(&self) -> bool {
        self.index_value_shape(false)
    }

    /// Shape only: symbolic leaves still require declaration-domain admission.
    pub fn is_symbolic_index_value(&self) -> bool {
        self.index_value_shape(true)
    }

    fn index_value_shape(&self, symbolic: bool) -> bool {
        let mut pending = vec![(self, 0usize)];
        let mut remaining = 100_000usize;
        while let Some((value, depth)) = pending.pop() {
            if remaining == 0 || depth >= 128 {
                return false;
            }
            remaining -= 1;
            if symbolic
                && matches!(
                    value,
                    Self::Rigid {
                        sort: Sort::ComptimeValue | Sort::Runtime,
                        ..
                    }
                )
            {
                continue;
            }
            if matches!(value, Self::Runtime(_))
                || value.scalar_index_domain().is_some()
                || (depth > 0 && value.sort() == Sort::Type)
            {
                continue;
            }
            match value {
                Self::ClosureContextValue(fields) => {
                    if fields.len() > remaining.saturating_sub(pending.len())
                        || fields.iter().any(|field| field.sort() != Sort::Type)
                    {
                        return false;
                    }
                    pending.extend(fields.iter().map(|field| (field, depth + 1)));
                }
                Self::RecordValue(fields) => {
                    if fields.len() > remaining.saturating_sub(pending.len()) {
                        return false;
                    }
                    pending.extend(fields.iter().map(|(_, value)| (value, depth + 1)));
                }
                Self::OptionalValue { ty, value } => {
                    pending.push((ty, depth + 1));
                    if let Some(value) = value {
                        pending.push((value, depth + 1));
                    }
                }
                Self::ErrorValue { ty, label, value } => {
                    pending.push((ty, depth + 1));
                    if let Some(label) = label {
                        pending.push((label, depth + 1));
                    }
                    pending.push((value, depth + 1));
                }
                Self::TupleValue(fields) | Self::NominalValue { fields, .. } => {
                    if fields.len() > remaining.saturating_sub(pending.len()) {
                        return false;
                    }
                    pending.extend(fields.iter().map(|value| (value, depth + 1)));
                }
                _ => return false,
            }
        }
        true
    }

    /// Compare value structure with caller-owned fuel. An unfinished traversal
    /// cannot be used as evidence that no Type relations exist.
    pub fn index_type_relations_budgeted<'a>(
        &'a self,
        other: &'a Self,
        fuel: &mut usize,
    ) -> Result<Option<Vec<(&'a Term, &'a Term)>>, crate::type_computations::Error> {
        let mut pending = vec![(self, other, 0usize)];
        let mut relations = Vec::new();
        crate::type_computations::charge_term(self, fuel)?;
        crate::type_computations::charge_term(other, fuel)?;
        while let Some((left, right, depth)) = pending.pop() {
            if *fuel == 0 || depth >= 128 {
                return Err(crate::type_computations::Error::Budget);
            }
            *fuel -= 1;
            if depth > 0 && left.sort() == Sort::Type && right.sort() == Sort::Type {
                relations.push((left, right));
            } else if let (
                Self::NominalValue {
                    ty: a,
                    variant: av,
                    fields: af,
                },
                Self::NominalValue {
                    ty: b,
                    variant: bv,
                    fields: bf,
                },
            ) = (left, right)
            {
                if av != bv || af.len() != bf.len() {
                    return Ok(None);
                }
                pending.push((a, b, depth + 1));
                pending.extend(af.iter().zip(bf).rev().map(|(a, b)| (a, b, depth + 1)));
            } else if let (
                Self::OptionalValue { ty: a, value: av },
                Self::OptionalValue { ty: b, value: bv },
            ) = (left, right)
            {
                if av.is_some() != bv.is_some() {
                    return Ok(None);
                }
                pending.push((a, b, depth + 1));
                if let (Some(a), Some(b)) = (av, bv) {
                    pending.push((a, b, depth + 1));
                }
            } else if let (
                Self::ErrorValue {
                    ty: a,
                    label: al,
                    value: av,
                },
                Self::ErrorValue {
                    ty: b,
                    label: bl,
                    value: bv,
                },
            ) = (left, right)
            {
                if al.is_some() != bl.is_some() {
                    return Ok(None);
                }
                pending.push((a, b, depth + 1));
                if let (Some(a), Some(b)) = (al, bl) {
                    pending.push((a, b, depth + 1));
                }
                pending.push((av, bv, depth + 1));
            } else if let (Self::TupleValue(a), Self::TupleValue(b)) = (left, right) {
                if a.len() != b.len() {
                    return Ok(None);
                }
                pending.extend(a.iter().zip(b).rev().map(|(a, b)| (a, b, depth + 1)));
            } else if let (Self::RecordValue(a), Self::RecordValue(b)) = (left, right) {
                if a.len() != b.len() {
                    return Ok(None);
                }
                for ((name, a), (other_name, b)) in a.iter().zip(b).rev() {
                    if name != other_name {
                        return Ok(None);
                    }
                    pending.push((a, b, depth + 1));
                }
            } else if left == right
                && matches!(
                    left,
                    Self::Runtime(_)
                        | Self::Rigid {
                            sort: Sort::ComptimeValue | Sort::Runtime,
                            ..
                        }
                )
            {
                continue;
            } else if left.scalar_index_domain().is_none() || left != right {
                return Ok(None);
            }
        }
        Ok(Some(relations))
    }

    /// Refute value identity using only known scalar or record-shape differences.
    /// Unknown value leaves and Type relations cannot establish a mismatch.
    /// Exhaustion is distinct from completed non-refutation; candidate search
    /// must propagate it instead of publishing a partial result.
    pub fn index_values_definitely_differ_budgeted(
        &self,
        other: &Self,
        fuel: &mut usize,
    ) -> Result<bool, crate::type_computations::Error> {
        crate::type_computations::charge_term(self, fuel)?;
        crate::type_computations::charge_term(other, fuel)?;
        let mut pending = vec![(self, other)];
        while let Some((left, right)) = pending.pop() {
            let Some(remaining) = fuel.checked_sub(1) else {
                return Err(crate::type_computations::Error::Budget);
            };
            *fuel = remaining;
            if left.sort() == Sort::Type || right.sort() == Sort::Type {
                continue;
            }
            if left.has_pending_error_branch() || right.has_pending_error_branch() {
                // Unknown inner branches cannot establish disjoint indices.
                continue;
            }
            match (left, right) {
                (
                    Self::NominalValue {
                        variant: av,
                        fields: a,
                        ..
                    },
                    Self::NominalValue {
                        variant: bv,
                        fields: b,
                        ..
                    },
                ) => {
                    if av != bv || a.len() != b.len() {
                        return Ok(true);
                    }
                    if a.len() > fuel.saturating_sub(pending.len()) {
                        return Err(crate::type_computations::Error::Budget);
                    }
                    pending.extend(a.iter().zip(b));
                }
                (
                    Self::OptionalValue { ty: a, value: av },
                    Self::OptionalValue { ty: b, value: bv },
                ) => {
                    if av.is_some() != bv.is_some() {
                        return Ok(true);
                    }
                    if a == b {
                        if let (Some(a), Some(b)) = (av, bv) {
                            pending.push((a, b));
                        }
                    }
                }
                (
                    Self::ErrorValue {
                        label: a,
                        value: av,
                        ..
                    },
                    Self::ErrorValue {
                        label: b,
                        value: bv,
                        ..
                    },
                ) => {
                    if a.is_some() != b.is_some() {
                        return Ok(true);
                    }
                    // Distinct-looking labels may be equal by type evidence.
                    // Payload mismatches refute only an identical branch domain.
                    if a == b {
                        pending.push((av, bv));
                    }
                }
                (Self::TupleValue(a), Self::TupleValue(b)) => {
                    if a.len() != b.len() {
                        return Ok(true);
                    }
                    if a.len() > fuel.saturating_sub(pending.len()) {
                        return Err(crate::type_computations::Error::Budget);
                    }
                    pending.extend(a.iter().zip(b));
                }
                (Self::RecordValue(a), Self::RecordValue(b)) => {
                    if a.len() != b.len() {
                        return Ok(true);
                    }
                    if a.len() > fuel.saturating_sub(pending.len()) {
                        return Err(crate::type_computations::Error::Budget);
                    }
                    for ((name, a), (other_name, b)) in a.iter().zip(b) {
                        if name != other_name {
                            return Ok(true);
                        }
                        pending.push((a, b));
                    }
                }
                (Self::RecordValue(_), value) | (value, Self::RecordValue(_))
                    if value.scalar_index_domain().is_some() =>
                {
                    return Ok(true);
                }
                (a, b)
                    if a.scalar_index_domain().is_some() && b.scalar_index_domain().is_some() =>
                {
                    if a != b {
                        return Ok(true);
                    }
                }
                (Self::Runtime(left), Self::Runtime(right)) => {
                    if left != right {
                        return Ok(true);
                    }
                }
                _ => {}
            }
        }
        Ok(false)
    }

    /// Intrinsic domain evidence for closed scalar interface indices. Equality
    /// of these indices is value identity, never a program equation sent to PTC.
    pub fn scalar_index_domain(&self) -> Option<Primitive> {
        Some(match self {
            Self::Symbol(_) => Primitive::Symbol,
            Self::String(_) => Primitive::Str,
            Self::Char(_) => Primitive::Char,
            Self::Bool(_) => Primitive::Bool,
            Self::Integer(_) => Primitive::Integer,
            Self::Float(_) => Primitive::Float,
            Self::Float16(_) => Primitive::F16,
            Self::BFloat16(_) => Primitive::Bf16,
            Self::Float32(_) => Primitive::F32,
            Self::Float64(_) => Primitive::F64,
            Self::BitVec(value) => Primitive::BitVec(value.width()),
            Self::Unit => Primitive::Void,
            _ => return None,
        })
    }
}

impl Trait {
    pub fn parameter_binders(&self, fuel: &mut usize) -> Result<Vec<DeclarationParameter>, String> {
        self.parameter_binders_checked(fuel)
            .map_err(|error| error.to_string())
    }

    pub fn binders_with_self(&self, fuel: &mut usize) -> Result<Vec<DeclarationParameter>, String> {
        self.binders_with_self_checked(fuel)
            .map_err(|error| error.to_string())
    }

    pub fn parameter_binders_checked(
        &self,
        fuel: &mut usize,
    ) -> Result<Vec<DeclarationParameter>, crate::type_computations::Error> {
        *fuel = fuel
            .checked_sub(self.type_parameters.len().saturating_add(1))
            .ok_or(crate::type_computations::Error::Budget)?;
        if !self.parameter_types.is_empty()
            && self.parameter_types.len() != self.type_parameters.len()
        {
            return Err(crate::type_computations::Error::Structure(
                "trait parameter domain count mismatch".into(),
            ));
        }
        let mut seen = BTreeSet::from([self.self_parameter]);
        let mut result = Vec::new();
        for (index, declaration) in self.type_parameters.iter().enumerate() {
            if !seen.insert(*declaration) {
                return Err(crate::type_computations::Error::Structure(
                    "duplicate trait parameter identity".into(),
                ));
            }
            let domain = self
                .parameter_types
                .get(index)
                .unwrap_or(&Term::Primitive(Primitive::Type));
            crate::type_computations::charge_term(domain, fuel)?;
            if domain.sort() != Sort::Type {
                return Err(crate::type_computations::Error::Structure(
                    "trait parameter domain must be a Type".into(),
                ));
            }
            result.push(DeclarationParameter {
                declaration: *declaration,
                sort: Sort::of_comptime_domain(domain),
            });
        }
        Ok(result)
    }

    pub fn binders_with_self_checked(
        &self,
        fuel: &mut usize,
    ) -> Result<Vec<DeclarationParameter>, crate::type_computations::Error> {
        let parameters = self.parameter_binders_checked(fuel)?;
        Ok(std::iter::once(DeclarationParameter {
            declaration: self.self_parameter,
            sort: Sort::Type,
        })
        .chain(parameters)
        .collect())
    }

    /// Structural substitution for Self followed by interface inputs. The
    /// caller separately admits values and establishes trait obligations.
    pub fn input_substitution<'a>(
        &self,
        arguments: &'a [Term],
        frames: &'a [Vec<Sort>],
        fuel: &mut usize,
    ) -> Result<crate::DeclarationSubstitution<'a>, crate::type_computations::Error> {
        use crate::type_computations::{Error, charge_term};
        *fuel = fuel
            .checked_sub(self.type_parameters.len().saturating_add(1))
            .ok_or(Error::Budget)?;
        let parameters = self.parameters_with_self();
        let mut domains = vec![Term::Primitive(Primitive::Type)];
        for index in 0..self.type_parameters.len() {
            let domain = self
                .parameter_types
                .get(index)
                .unwrap_or(&Term::Primitive(Primitive::Type));
            charge_term(domain, fuel)?;
            domains.push(domain.clone());
        }
        if !self.parameter_types.is_empty()
            && self.parameter_types.len() != self.type_parameters.len()
        {
            return Err(Error::Scope(crate::TypeError::ArgumentCount {
                expected: self.type_parameters.len(),
                actual: self.parameter_types.len(),
            }));
        }
        crate::DeclarationSubstitution::bounded(&parameters, &domains, arguments, frames, fuel)
    }

    /// Validate completed input domains in order. An untyped store handle or
    /// symbolic value is not guessed to inhabit the requested source type.
    pub fn validate_arguments(
        &self,
        arguments: &[Term],
        scope: &[Vec<Sort>],
        fuel: &mut usize,
    ) -> Result<(), AdmissionError> {
        self.validate_arguments_in_declarations(arguments, scope, &[], fuel)
    }

    /// Open trait definitions may supply rigid value indices. Their domains must
    /// come from a unique declaration, never from the demanded interface slot.
    pub fn validate_arguments_in_declarations(
        &self,
        arguments: &[Term],
        scope: &[Vec<Sort>],
        declarations: &[Trait],
        fuel: &mut usize,
    ) -> Result<(), AdmissionError> {
        self.validate_argument_domains(
            None,
            arguments,
            scope,
            declarations,
            &BTreeMap::new(),
            fuel,
            &mut |_, _, _| Ok(false),
            None,
        )
    }

    /// Validate an interface instance with its actual Self type. The subject is
    /// type evidence supplied by the caller, not inferred from a value index.
    pub fn validate_arguments_for_subject(
        &self,
        subject: &Term,
        arguments: &[Term],
        scope: &[Vec<Sort>],
        declarations: &[Trait],
        fuel: &mut usize,
    ) -> Result<(), AdmissionError> {
        crate::type_computations::charge_term(subject, fuel)?;
        subject.check_scope(scope).map_err(|e| e.to_string())?;
        if subject.sort() != Sort::Type {
            return Err("trait subject must be a Type".into());
        }
        self.validate_argument_domains(
            Some(subject),
            arguments,
            scope,
            declarations,
            &BTreeMap::new(),
            fuel,
            &mut |_, _, _| Ok(false),
            None,
        )
    }

    /// Validate rigid value indices using the caller's declaration-domain table.
    /// Evidence is keyed by declaration identity, never inferred from this slot.
    pub fn validate_arguments_with_domains(
        &self,
        subject: &Term,
        arguments: &[Term],
        scope: &[Vec<Sort>],
        declarations: &[Trait],
        domains: &BTreeMap<crate::DeclarationId, Term>,
        fuel: &mut usize,
    ) -> Result<(), AdmissionError> {
        self.validate_arguments_with_domain_relations(
            subject,
            arguments,
            scope,
            declarations,
            domains,
            fuel,
            |_, _, _| Ok(false),
        )
    }

    /// The caller may discharge equality of Type domains using its checked context.
    /// This callback never establishes equality of value indices. Lookup and
    /// proof resource failures must remain errors, even if fuel remains.
    pub fn validate_arguments_with_domain_relations(
        &self,
        subject: &Term,
        arguments: &[Term],
        scope: &[Vec<Sort>],
        declarations: &[Trait],
        domains: &BTreeMap<crate::DeclarationId, Term>,
        fuel: &mut usize,
        mut equivalent: impl FnMut(&Term, &Term, &mut usize) -> Result<bool, AdmissionError>,
    ) -> Result<(), AdmissionError> {
        self.validate_arguments_with_layouts(
            subject,
            arguments,
            scope,
            declarations,
            domains,
            fuel,
            &mut equivalent,
            None,
        )
    }

    /// Validate immutable nominal payloads against the supplied declaration world.
    /// Domain relations apply only to Types; payload identity remains structural.
    pub fn validate_arguments_with_layouts(
        &self,
        subject: &Term,
        arguments: &[Term],
        scope: &[Vec<Sort>],
        declarations: &[Trait],
        domains: &BTreeMap<crate::DeclarationId, Term>,
        fuel: &mut usize,
        mut equivalent: impl FnMut(&Term, &Term, &mut usize) -> Result<bool, AdmissionError>,
        layouts: Option<&crate::program::Package>,
    ) -> Result<(), AdmissionError> {
        crate::type_computations::charge_term(subject, fuel)?;
        subject.check_scope(scope).map_err(|e| e.to_string())?;
        if subject.sort() != Sort::Type {
            return Err("trait subject must be a Type".into());
        }
        self.validate_argument_domains(
            Some(subject),
            arguments,
            scope,
            declarations,
            domains,
            fuel,
            &mut equivalent,
            layouts,
        )
    }

    fn validate_argument_domains(
        &self,
        subject: Option<&Term>,
        arguments: &[Term],
        scope: &[Vec<Sort>],
        declarations: &[Trait],
        domains: &BTreeMap<crate::DeclarationId, Term>,
        fuel: &mut usize,
        equivalent: &mut impl FnMut(&Term, &Term, &mut usize) -> Result<bool, AdmissionError>,
        layouts: Option<&crate::program::Package>,
    ) -> Result<(), AdmissionError> {
        let target = layouts.and_then(|package| package.target);
        if self.type_parameters.is_empty() && self.parameter_types.is_empty() {
            *fuel = fuel.checked_sub(1).ok_or(AdmissionError::Budget)?;
            if !arguments.is_empty() {
                return Err("trait interface argument count mismatch".into());
            }
            return Ok(());
        }
        let binders = self.parameter_binders_checked(fuel)?;
        if arguments.len() != binders.len() {
            return Err("trait interface argument count mismatch".into());
        }
        if binders.iter().all(|binder| binder.sort == Sort::Type) {
            for argument in arguments {
                crate::type_computations::charge_term(argument, fuel)?;
                argument.check_scope(scope).map_err(|e| e.to_string())?;
                if argument.sort() != Sort::Type {
                    return Err("trait interface argument sort mismatch".into());
                }
            }
            return Ok(());
        }
        let mut ids = Vec::with_capacity(binders.len() + 1);
        let mut declared_domains = Vec::with_capacity(binders.len() + 1);
        let mut inputs = Vec::with_capacity(binders.len() + 1);
        ids.push(self.self_parameter);
        declared_domains.push(Term::Primitive(Primitive::Type));
        inputs.push(if let Some(subject) = subject {
            crate::type_computations::charge_term(subject, fuel)?;
            subject.clone()
        } else {
            Term::Rigid {
                declaration: self.self_parameter,
                sort: Sort::Type,
            }
        });
        for (index, argument) in arguments.iter().enumerate() {
            let domain = self
                .parameter_types
                .get(index)
                .unwrap_or(&Term::Primitive(Primitive::Type));
            crate::type_computations::charge_term(domain, fuel)?;
            crate::type_computations::charge_term(argument, fuel)?;
            ids.push(self.type_parameters[index]);
            declared_domains.push(domain.clone());
            inputs.push(argument.clone());
        }
        let substitution =
            crate::DeclarationSubstitution::bounded(&ids, &declared_domains, &inputs, scope, fuel)?;
        for (index, argument) in arguments.iter().enumerate() {
            let domain = substitution.instantiate_bounded(&declared_domains[index + 1], fuel)?;
            if domain == Term::Primitive(Primitive::Type) {
                continue;
            }
            if matches!(
                argument,
                Term::OptionalValue { .. }
                    | Term::ErrorValue { .. }
                    | Term::NominalValue { .. }
                    | Term::TupleValue(_)
            ) {
                crate::nominal_parameters::validate_symbolic_value_in(
                    argument,
                    &domain,
                    scope,
                    fuel,
                    |ty, variant, fuel| {
                        let package = layouts.ok_or_else(|| {
                            crate::NominalAdmissionError::from(
                                "nominal value admission requires declaration layout evidence",
                            )
                        })?;
                        crate::normal_forms::query_value_fields(package, ty, variant, fuel)
                    },
                    |value, expected, fuel| {
                        let Term::Rigid {
                            declaration,
                            sort: Sort::ComptimeValue | Sort::Runtime,
                        } = value
                        else {
                            return Ok(false);
                        };
                        let actual = declared_value_domain(
                            *declaration,
                            declarations,
                            domains,
                            scope,
                            fuel,
                        )?;
                        Ok(actual == *expected || equivalent(&actual, expected, fuel)?)
                    },
                    target,
                )?;
                continue;
            }
            if matches!(argument, Term::RecordValue(_)) && argument.is_symbolic_index_value() {
                validate_record_index_with_admission_in(
                    argument,
                    &domain,
                    fuel,
                    |value, expected, fuel| {
                        if matches!(value, Term::NominalValue { .. }) {
                            crate::nominal_parameters::validate_symbolic_value_in(
                                value,
                                expected,
                                scope,
                                fuel,
                                |ty, variant, fuel| {
                                    let package = layouts.ok_or_else(|| {
                                        crate::NominalAdmissionError::from(
                                            "nominal record index requires declaration layouts",
                                        )
                                    })?;
                                    crate::normal_forms::query_value_fields(
                                        package, ty, variant, fuel,
                                    )
                                },
                                |value, expected, fuel| {
                                    let Term::Rigid {
                                        declaration,
                                        sort: Sort::ComptimeValue | Sort::Runtime,
                                    } = value
                                    else {
                                        return Ok(false);
                                    };
                                    let actual = declared_value_domain(
                                        *declaration,
                                        declarations,
                                        domains,
                                        scope,
                                        fuel,
                                    )?;
                                    Ok(actual == *expected || equivalent(&actual, expected, fuel)?)
                                },
                                target,
                            )?;
                            return Ok(true);
                        }
                        let Term::Rigid {
                            declaration,
                            sort: Sort::ComptimeValue | Sort::Runtime,
                        } = value
                        else {
                            return Ok(false);
                        };
                        let actual = declared_value_domain(
                            *declaration,
                            declarations,
                            domains,
                            scope,
                            fuel,
                        )?;
                        Ok(actual == *expected || equivalent(&actual, expected, fuel)?)
                    },
                    target,
                )?;
                continue;
            }
            // Fixed-width proxies freeze to the same exact integer payload as
            // Integer. The declared domain supplies width and signedness; the
            // payload must fit exactly, without truncation or host-size guesses.
            if let (Term::Integer(value), Term::Primitive(primitive)) = (argument, &domain) {
                if let Some((signed, width)) = target.map_or_else(
                    || primitive.fixed_integer_layout(),
                    |target| target.integer_layout(*primitive),
                ) {
                    let fits = if signed {
                        value.to_signed(width).is_ok()
                    } else {
                        value.to_unsigned(width).is_ok()
                    };
                    if !fits {
                        return Err("trait integer argument is outside its declared domain".into());
                    }
                    continue;
                }
            }
            let actual = match argument {
                value if value.scalar_index_domain().is_some() => {
                    Term::Primitive(value.scalar_index_domain().unwrap())
                }
                Term::RuntimeField { .. } => crate::runtime_fields::domain(
                    argument,
                    fuel,
                    |root, fuel| match root {
                        Term::Runtime(id) => {
                            let domain = layouts.and_then(|pkg| pkg.runtime_domains.get(id));
                            if let Some(ty) = domain {
                                crate::type_computations::charge_term(ty, fuel)?;
                            }
                            Ok(domain.cloned())
                        }
                        Term::Rigid {
                            declaration,
                            sort: Sort::Runtime,
                        } => {
                            declared_value_domain(*declaration, declarations, domains, scope, fuel)
                                .map(Some)
                        }
                        _ => Ok(None),
                    },
                    |ty, index, fuel| {
                        crate::runtime_fields::struct_field(ty, index, layouts, scope, fuel)
                    },
                )?
                .ok_or("trait runtime field requires declared domain evidence")?,
                Term::Runtime(id) => layouts
                    .and_then(|package| package.runtime_domains.get(id))
                    .cloned()
                    .ok_or_else(|| {
                        AdmissionError::from(
                            "trait runtime argument requires declared domain evidence",
                        )
                    })?,
                Term::Rigid {
                    declaration,
                    sort: Sort::ComptimeValue | Sort::Runtime,
                } => declared_value_domain(*declaration, declarations, domains, scope, fuel)?,
                _ => return Err("trait value argument requires declared domain evidence".into()),
            };
            if domain != actual && !equivalent(&domain, &actual, fuel)? {
                return Err("trait value argument domain mismatch".into());
            }
        }
        Ok(())
    }
}

fn declared_value_domain(
    declaration: crate::DeclarationId,
    declarations: &[Trait],
    domains: &BTreeMap<crate::DeclarationId, Term>,
    scope: &[Vec<Sort>],
    fuel: &mut usize,
) -> Result<Term, AdmissionError> {
    let mut found = None;
    for owner in declarations {
        let binders = owner.parameter_binders_checked(fuel)?;
        for (slot, binder) in binders.iter().enumerate() {
            if binder.declaration == declaration {
                if found.is_some() || binder.sort == Sort::Type {
                    return Err("ambiguous or mismatched trait value declaration".into());
                }
                crate::type_computations::charge_term(&owner.parameter_types[slot], fuel)?;
                found = Some(owner.parameter_types[slot].clone());
            }
        }
    }
    if let Some(domain) = domains.get(&declaration) {
        crate::type_computations::charge_term(domain, fuel)?;
        if domain.sort() != Sort::Type || found.as_ref().is_some_and(|old| old != domain) {
            return Err("conflicting trait value declaration domain".into());
        }
        domain.check_scope(scope).map_err(|e| e.to_string())?;
        found = Some(domain.clone());
    }
    found.ok_or_else(|| "trait value argument requires declared domain evidence".into())
}

/// Check record shape and concrete leaves; the callback admits only symbolic
/// leaves whose declaration domain is established by the caller.
pub fn validate_record_index_with(
    value: &Term,
    domain: &Term,
    fuel: &mut usize,
    mut symbolic: impl FnMut(&Term, &Term, &mut usize) -> bool,
) -> Result<(), crate::nominal_parameters::AdmissionError> {
    validate_record_index_with_admission(value, domain, fuel, |value, domain, fuel| {
        Ok(symbolic(value, domain, fuel))
    })
}

/// Ordered structural index validation with fallible declaration-backed leaf admission.
pub fn validate_record_index_with_admission(
    value: &Term,
    domain: &Term,
    fuel: &mut usize,
    admit: impl FnMut(&Term, &Term, &mut usize) -> Result<bool, crate::NominalAdmissionError>,
) -> Result<(), crate::NominalAdmissionError> {
    validate_record_index_with_admission_in(value, domain, fuel, admit, None)
}

pub fn validate_record_index_with_admission_in(
    value: &Term,
    domain: &Term,
    fuel: &mut usize,
    mut admit: impl FnMut(&Term, &Term, &mut usize) -> Result<bool, crate::NominalAdmissionError>,
    target: Option<crate::target::TargetData>,
) -> Result<(), crate::NominalAdmissionError> {
    let mut pending = vec![(value, domain)];
    while let Some((value, domain)) = pending.pop() {
        *fuel = fuel
            .checked_sub(1)
            .ok_or(crate::nominal_parameters::AdmissionError::Budget)?;
        if let (Term::RecordValue(values), Term::Record(types)) = (value, domain) {
            if values.len() != types.len() {
                return Err("trait record index field count mismatch".into());
            }
            *fuel = fuel
                .checked_sub(values.len())
                .ok_or(crate::nominal_parameters::AdmissionError::Budget)?;
            for ((name, value), (expected, ty)) in values.iter().zip(types) {
                *fuel = fuel
                    .checked_sub(name.len().saturating_add(expected.len()))
                    .ok_or(crate::nominal_parameters::AdmissionError::Budget)?;
                if name != expected {
                    return Err("trait record index field mismatch".into());
                }
                pending.push((value, ty));
            }
            continue;
        }
        if let Term::OptionalValue { ty, value } = value {
            let Term::Optional(payload) = domain else {
                return Err("trait optional index requires an optional domain".into());
            };
            if ty.as_ref() != domain {
                return Err("trait optional index domain mismatch".into());
            }
            if let Some(value) = value {
                pending.push((value, payload));
            }
            continue;
        }
        if let Term::ErrorValue {
            value: payload_value,
            ..
        } = value
        {
            let payload = crate::error_results::frozen_payload_domain(value, domain, fuel)
                .map_err(|error| {
                    if error == crate::error_results::Error::Budget {
                        crate::NominalAdmissionError::Budget
                    } else {
                        crate::NominalAdmissionError::from(
                            "trait error index domain or branch mismatch",
                        )
                    }
                })?;
            pending.push((payload_value, payload));
            continue;
        }
        if let (Term::TupleValue(values), Term::Tuple(types)) = (value, domain) {
            if values.len() != types.len() {
                return Err("trait tuple index arity mismatch".into());
            }
            *fuel = fuel
                .checked_sub(values.len())
                .ok_or(crate::nominal_parameters::AdmissionError::Budget)?;
            pending.extend(values.iter().zip(types));
            continue;
        }
        if *domain == Term::Primitive(Primitive::Type) && value.sort() == Sort::Type {
            continue;
        }
        if let (Term::Integer(value), Term::Primitive(primitive)) = (value, domain) {
            if let Some((signed, width)) = target.map_or_else(
                || primitive.fixed_integer_layout(),
                |target| target.integer_layout(*primitive),
            ) {
                if if signed {
                    value.to_signed(width).is_ok()
                } else {
                    value.to_unsigned(width).is_ok()
                } {
                    continue;
                }
                return Err("trait integer argument is outside its declared domain".into());
            }
        }
        if admit(value, domain, fuel)? {
            continue;
        }
        if value.scalar_index_domain().map(Term::Primitive).as_ref() != Some(domain) {
            return Err("trait record index field domain mismatch".into());
        }
    }
    Ok(())
}

impl DeclarationParameter {
    /// Read the ordered binders from declaration domains. Historical declarations
    /// without explicit domain metadata bind Type.
    pub fn from_domains(
        parameters: &[crate::DeclarationId],
        domains: &BTreeMap<crate::DeclarationId, Term>,
    ) -> Vec<Self> {
        parameters
            .iter()
            .map(|id| {
                Self::comptime(
                    *id,
                    domains.get(id).unwrap_or(&Term::Primitive(Primitive::Type)),
                )
            })
            .collect()
    }
}

impl crate::program::Package {
    /// Recover declaration sorts for substitution, including legacy Type-only
    /// binders without explicit domain metadata. Supplied values are not evidence.
    pub fn declaration_binders(
        &self,
        parameters: &[crate::DeclarationId],
        fuel: &mut usize,
    ) -> Result<Vec<DeclarationParameter>, String> {
        *fuel = fuel
            .checked_sub(parameters.len())
            .ok_or("declaration binder budget exhausted")?;
        if parameters.is_empty() {
            return Ok(vec![]);
        }
        let domains = self.declaration_parameter_domains(fuel)?;
        Ok(DeclarationParameter::from_domains(parameters, &domains))
    }

    /// Sort evidence inherited from trait, nominal and impl declarations, keyed by stable binder
    /// identity. Never infer a binder's sort from a supplied argument.
    pub fn declaration_parameter_sorts(
        &self,
        fuel: &mut usize,
    ) -> Result<std::collections::BTreeMap<crate::DeclarationId, Sort>, String> {
        Ok(self
            .declaration_parameter_domains(fuel)?
            .into_iter()
            .map(|(id, domain)| (id, Sort::of_comptime_domain(&domain)))
            .collect())
    }

    /// Domains retain the declaration telescope, including value dependencies.
    pub fn declaration_parameter_domains(
        &self,
        fuel: &mut usize,
    ) -> Result<std::collections::BTreeMap<crate::DeclarationId, Term>, String> {
        self.declaration_parameter_domains_checked(fuel)
            .map_err(|error| error.to_string())
    }

    /// Preserve budget exhaustion separately from malformed declaration domains.
    pub fn declaration_parameter_domains_checked(
        &self,
        fuel: &mut usize,
    ) -> Result<
        std::collections::BTreeMap<crate::DeclarationId, Term>,
        crate::type_computations::Error,
    > {
        let mut result = (*self.declaration_parameter_domains_base_arc_checked(fuel)?).clone();
        Self::merge_function_parameter_domains(&mut result, &self.function_parameters, fuel)?;
        Ok(result)
    }

    /// Share the validated declaration parameter domains behind an `Arc`, avoiding
    /// cloning the base map when the package's `SharedVec` declaration tables
    /// match a cached entry while preserving exact fuel accounting.
    pub fn declaration_parameter_domains_arc_checked(
        &self,
        fuel: &mut usize,
    ) -> Result<
        std::sync::Arc<std::collections::BTreeMap<crate::DeclarationId, Term>>,
        crate::type_computations::Error,
    > {
        if self.function_parameters.is_empty() {
            return self.declaration_parameter_domains_base_arc_checked(fuel);
        }
        struct FullDomainsKey {
            traits: crate::SharedVecKey<crate::program::Trait>,
            structs: crate::SharedVecKey<crate::program::Struct>,
            enums: crate::SharedVecKey<crate::program::Enum>,
            implementations: crate::SharedVecKey<crate::program::Implementation>,
            newtypes: crate::SharedVecKey<crate::newtypes::Newtype>,
            alias_contracts: crate::SharedVecKey<crate::type_aliases::Contract>,
            function_parameters: crate::SharedVecKey<crate::function_parameters::Declaration>,
        }
        impl FullDomainsKey {
            fn from_package(pkg: &crate::program::Package) -> Self {
                Self {
                    traits: pkg.traits.weak_key(),
                    structs: pkg.structs.weak_key(),
                    enums: pkg.enums.weak_key(),
                    implementations: pkg.implementations.weak_key(),
                    newtypes: pkg.newtypes.weak_key(),
                    alias_contracts: pkg.alias_contracts.weak_key(),
                    function_parameters: pkg.function_parameters.weak_key(),
                }
            }
            fn is_alive(&self) -> bool {
                self.traits.is_alive()
                    && self.structs.is_alive()
                    && self.enums.is_alive()
                    && self.implementations.is_alive()
                    && self.newtypes.is_alive()
                    && self.alias_contracts.is_alive()
                    && self.function_parameters.is_alive()
            }
            fn matches(&self, pkg: &crate::program::Package) -> bool {
                self.function_parameters.matches(&pkg.function_parameters)
                    && self.traits.matches(&pkg.traits)
                    && self.structs.matches(&pkg.structs)
                    && self.enums.matches(&pkg.enums)
                    && self.implementations.matches(&pkg.implementations)
                    && self.newtypes.matches(&pkg.newtypes)
                    && self.alias_contracts.matches(&pkg.alias_contracts)
            }
        }
        struct FullDomainsEntry {
            key: FullDomainsKey,
            domains: std::sync::Arc<std::collections::BTreeMap<crate::DeclarationId, Term>>,
            fuel_cost: usize,
        }
        const MAX_FULL_DOMAINS_CACHE: usize = 32;
        thread_local! {
            static FULL_DOMAINS_CACHE: std::cell::RefCell<Vec<FullDomainsEntry>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        let cached = FULL_DOMAINS_CACHE.with(|cell| {
            let Ok(mut entries) = cell.try_borrow_mut() else {
                return None;
            };
            entries.retain(|entry| entry.key.is_alive());
            let pos = entries.iter().position(|entry| entry.key.matches(self))?;
            if *fuel < entries[pos].fuel_cost {
                return None;
            }
            let hit = (
                std::sync::Arc::clone(&entries[pos].domains),
                entries[pos].fuel_cost,
            );
            if pos > 0 {
                let entry = entries.remove(pos);
                entries.insert(0, entry);
            }
            Some(hit)
        });
        if let Some((domains, fuel_cost)) = cached {
            *fuel -= fuel_cost;
            return Ok(domains);
        }

        let before = *fuel;
        let base = self.declaration_parameter_domains_base_arc_checked(fuel)?;
        let mut result = (*base).clone();
        Self::merge_function_parameter_domains(&mut result, &self.function_parameters, fuel)?;
        let fuel_cost = before - *fuel;
        let computed = std::sync::Arc::new(result);
        FULL_DOMAINS_CACHE.with(|cell| {
            if let Ok(mut entries) = cell.try_borrow_mut() {
                entries.retain(|entry| entry.key.is_alive() && !entry.key.matches(self));
                if entries.len() >= MAX_FULL_DOMAINS_CACHE {
                    entries.pop();
                }
                entries.insert(
                    0,
                    FullDomainsEntry {
                        key: FullDomainsKey::from_package(self),
                        domains: std::sync::Arc::clone(&computed),
                        fuel_cost,
                    },
                );
            }
        });
        Ok(computed)
    }

    fn declaration_parameter_domains_base_arc_checked(
        &self,
        fuel: &mut usize,
    ) -> Result<
        std::sync::Arc<std::collections::BTreeMap<crate::DeclarationId, Term>>,
        crate::type_computations::Error,
    > {
        struct BaseDomainsKey {
            traits: crate::SharedVecKey<crate::program::Trait>,
            structs: crate::SharedVecKey<crate::program::Struct>,
            enums: crate::SharedVecKey<crate::program::Enum>,
            implementations: crate::SharedVecKey<crate::program::Implementation>,
            newtypes: crate::SharedVecKey<crate::newtypes::Newtype>,
            alias_contracts: crate::SharedVecKey<crate::type_aliases::Contract>,
        }
        impl BaseDomainsKey {
            fn from_package(pkg: &crate::program::Package) -> Self {
                Self {
                    traits: pkg.traits.weak_key(),
                    structs: pkg.structs.weak_key(),
                    enums: pkg.enums.weak_key(),
                    implementations: pkg.implementations.weak_key(),
                    newtypes: pkg.newtypes.weak_key(),
                    alias_contracts: pkg.alias_contracts.weak_key(),
                }
            }
            fn is_alive(&self) -> bool {
                self.traits.is_alive()
                    && self.structs.is_alive()
                    && self.enums.is_alive()
                    && self.implementations.is_alive()
                    && self.newtypes.is_alive()
                    && self.alias_contracts.is_alive()
            }
            fn matches(&self, pkg: &crate::program::Package) -> bool {
                self.traits.matches(&pkg.traits)
                    && self.structs.matches(&pkg.structs)
                    && self.enums.matches(&pkg.enums)
                    && self.implementations.matches(&pkg.implementations)
                    && self.newtypes.matches(&pkg.newtypes)
                    && self.alias_contracts.matches(&pkg.alias_contracts)
            }
        }
        struct BaseDomainsEntry {
            key: BaseDomainsKey,
            domains: std::sync::Arc<std::collections::BTreeMap<crate::DeclarationId, Term>>,
            fuel_cost: usize,
        }
        const MAX_BASE_DOMAINS_CACHE: usize = 32;
        thread_local! {
            static BASE_DOMAINS_CACHE: std::cell::RefCell<Vec<BaseDomainsEntry>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }

        let cached = BASE_DOMAINS_CACHE.with(|cell| {
            let Ok(mut entries) = cell.try_borrow_mut() else {
                return None;
            };
            entries.retain(|entry| entry.key.is_alive());
            let pos = entries.iter().position(|entry| entry.key.matches(self))?;
            if *fuel < entries[pos].fuel_cost {
                return None;
            }
            let hit = (
                std::sync::Arc::clone(&entries[pos].domains),
                entries[pos].fuel_cost,
            );
            if pos > 0 {
                let entry = entries.remove(pos);
                entries.insert(0, entry);
            }
            Some(hit)
        });
        if let Some((domains, fuel_cost)) = cached {
            *fuel -= fuel_cost;
            return Ok(domains);
        }

        let before = *fuel;
        let computed = std::sync::Arc::new(self.declaration_parameter_domains_base_checked(fuel)?);
        let fuel_cost = before - *fuel;
        BASE_DOMAINS_CACHE.with(|cell| {
            if let Ok(mut entries) = cell.try_borrow_mut() {
                entries.retain(|entry| entry.key.is_alive() && !entry.key.matches(self));
                if entries.len() >= MAX_BASE_DOMAINS_CACHE {
                    entries.pop();
                }
                entries.insert(
                    0,
                    BaseDomainsEntry {
                        key: BaseDomainsKey::from_package(self),
                        domains: std::sync::Arc::clone(&computed),
                        fuel_cost,
                    },
                );
            }
        });
        Ok(computed)
    }

    /// Validate and collect parameter domains from `traits` and `implementations`
    /// only, returning `(merged_domains, trait_parameter_ids)` so callers can
    /// cache the large trait/implementation base across nominal additions.
    pub(crate) fn declaration_parameter_domains_traits_impls_checked(
        &self,
        fuel: &mut usize,
    ) -> Result<
        (
            std::collections::BTreeMap<crate::DeclarationId, Term>,
            BTreeSet<crate::DeclarationId>,
        ),
        crate::type_computations::Error,
    > {
        let mut result = std::collections::BTreeMap::new();
        let mut trait_ids = BTreeSet::new();
        for declaration in &self.traits {
            *fuel = fuel
                .checked_sub(declaration.type_parameters.len().saturating_add(1))
                .ok_or(crate::type_computations::Error::Budget)?;
            if !declaration.parameter_types.is_empty()
                && declaration.parameter_types.len() != declaration.type_parameters.len()
            {
                return Err(crate::type_computations::Error::Structure(
                    "trait parameter domain count mismatch".into(),
                ));
            }
            if declaration.type_parameters.len() <= 16 {
                for (index, &param_id) in declaration.type_parameters.iter().enumerate() {
                    if param_id == declaration.self_parameter
                        || declaration.type_parameters[..index].contains(&param_id)
                    {
                        return Err(crate::type_computations::Error::Structure(
                            "duplicate trait parameter identity".into(),
                        ));
                    }
                    let domain = declaration
                        .parameter_types
                        .get(index)
                        .unwrap_or(&Term::Primitive(Primitive::Type));
                    crate::type_computations::charge_term(domain, fuel)?;
                    if !matches!(domain, Term::Primitive(Primitive::Type))
                        && domain.sort() != Sort::Type
                    {
                        return Err(crate::type_computations::Error::Structure(
                            "trait parameter domain must be a Type".into(),
                        ));
                    }
                }
            } else {
                let mut seen = BTreeSet::from([declaration.self_parameter]);
                for (index, &param_id) in declaration.type_parameters.iter().enumerate() {
                    if !seen.insert(param_id) {
                        return Err(crate::type_computations::Error::Structure(
                            "duplicate trait parameter identity".into(),
                        ));
                    }
                    let domain = declaration
                        .parameter_types
                        .get(index)
                        .unwrap_or(&Term::Primitive(Primitive::Type));
                    crate::type_computations::charge_term(domain, fuel)?;
                    if !matches!(domain, Term::Primitive(Primitive::Type))
                        && domain.sort() != Sort::Type
                    {
                        return Err(crate::type_computations::Error::Structure(
                            "trait parameter domain must be a Type".into(),
                        ));
                    }
                }
            }
            *fuel = fuel
                .checked_sub(1)
                .ok_or(crate::type_computations::Error::Budget)?;
            if result
                .insert(declaration.self_parameter, Term::Primitive(Primitive::Type))
                .is_some()
            {
                return Err(crate::type_computations::Error::Structure(
                    "duplicate trait parameter identity across declarations".into(),
                ));
            }
            trait_ids.insert(declaration.self_parameter);
            for (index, &param_id) in declaration.type_parameters.iter().enumerate() {
                let domain = declaration
                    .parameter_types
                    .get(index)
                    .unwrap_or(&Term::Primitive(Primitive::Type));
                crate::type_computations::charge_term(domain, fuel)?;
                if result.insert(param_id, domain.clone()).is_some() {
                    return Err(crate::type_computations::Error::Structure(
                        "duplicate trait parameter identity across declarations".into(),
                    ));
                }
                trait_ids.insert(param_id);
            }
        }
        for declaration in &self.implementations {
            let ids = &declaration.type_parameters;
            let domains = &declaration.parameter_types;
            *fuel = fuel
                .checked_sub(ids.len().saturating_add(1))
                .ok_or(crate::type_computations::Error::Budget)?;
            if ids.is_empty() && domains.is_empty() {
                continue;
            }
            for domain in domains {
                crate::type_computations::charge_term(domain, fuel)?;
            }
            Self::validate_declaration_parameters(ids, domains)
                .map_err(crate::type_computations::Error::Scope)?;
            for (index, &id) in ids.iter().enumerate() {
                let domain = domains
                    .get(index)
                    .unwrap_or(&Term::Primitive(Primitive::Type));
                if trait_ids.contains(&id) {
                    return Err(crate::type_computations::Error::Structure(
                        "duplicate declaration parameter identity".into(),
                    ));
                }
                if let Some(previous) = result.get(&id) {
                    if previous != domain {
                        return Err(crate::type_computations::Error::Structure(
                            "conflicting inherited declaration parameter domain".into(),
                        ));
                    }
                    continue;
                }
                result.insert(id, domain.clone());
            }
        }
        Ok((result, trait_ids))
    }

    /// Validate `structs`, `enums`, `newtypes`, and `alias_contracts` against a
    /// pre-validated `(trait_impl_domains, trait_ids)` base without cloning the
    /// base map, returning only newly introduced nominal/alias parameter domains.
    pub(crate) fn collect_nominal_parameter_domains_overlay(
        &self,
        trait_impl_domains: &std::collections::BTreeMap<crate::DeclarationId, Term>,
        trait_ids: &BTreeSet<crate::DeclarationId>,
        fuel: &mut usize,
    ) -> Result<
        std::collections::BTreeMap<crate::DeclarationId, Term>,
        crate::type_computations::Error,
    > {
        let mut overlay = std::collections::BTreeMap::new();
        for (ids, domains) in self
            .structs
            .iter()
            .map(|d| (&d.type_parameters, &d.parameter_types))
            .chain(
                self.enums
                    .iter()
                    .map(|d| (&d.type_parameters, &d.parameter_types)),
            )
        {
            *fuel = fuel
                .checked_sub(ids.len().saturating_add(1))
                .ok_or(crate::type_computations::Error::Budget)?;
            if ids.is_empty() && domains.is_empty() {
                continue;
            }
            for domain in domains {
                crate::type_computations::charge_term(domain, fuel)?;
            }
            Self::validate_declaration_parameters(ids, domains)
                .map_err(crate::type_computations::Error::Scope)?;
            for (index, &id) in ids.iter().enumerate() {
                let domain = domains
                    .get(index)
                    .unwrap_or(&Term::Primitive(Primitive::Type));
                if trait_ids.contains(&id) {
                    return Err(crate::type_computations::Error::Structure(
                        "duplicate declaration parameter identity".into(),
                    ));
                }
                if let Some(previous) = overlay.get(&id).or_else(|| trait_impl_domains.get(&id)) {
                    if previous != domain {
                        return Err(crate::type_computations::Error::Structure(
                            "conflicting inherited declaration parameter domain".into(),
                        ));
                    }
                    continue;
                }
                overlay.insert(id, domain.clone());
            }
        }
        for (ids, domains) in self
            .newtypes
            .iter()
            .map(|d| (&d.type_parameters, &d.parameter_types))
            .chain(
                self.alias_contracts
                    .iter()
                    .map(|d| (&d.parameters, &d.parameter_types)),
            )
        {
            *fuel = fuel
                .checked_sub(ids.len().saturating_add(1))
                .ok_or(crate::type_computations::Error::Budget)?;
            if ids.is_empty() && domains.is_empty() {
                continue;
            }
            for domain in domains {
                crate::type_computations::charge_term(domain, fuel)?;
            }
            Self::validate_declaration_parameters(ids, domains)
                .map_err(crate::type_computations::Error::Scope)?;
            for (index, &id) in ids.iter().enumerate() {
                let domain = domains
                    .get(index)
                    .unwrap_or(&Term::Primitive(Primitive::Type));
                if let Some(previous) = overlay.get(&id).or_else(|| trait_impl_domains.get(&id)) {
                    if previous != domain {
                        return Err(crate::type_computations::Error::Structure(
                            "conflicting captured declaration parameter domain".into(),
                        ));
                    }
                } else {
                    overlay.insert(id, domain.clone());
                }
            }
        }
        Ok(overlay)
    }

    /// Validate per-package `function_parameters` against the two-tier base maps
    /// without cloning either base map, returning only newly introduced function
    /// parameter domains.
    pub(crate) fn collect_function_parameter_domains_overlay(
        trait_impl_domains: &std::collections::BTreeMap<crate::DeclarationId, Term>,
        nominal_domains: &std::collections::BTreeMap<crate::DeclarationId, Term>,
        function_parameters: &[crate::function_parameters::Declaration],
        fuel: &mut usize,
    ) -> Result<
        std::collections::BTreeMap<crate::DeclarationId, Term>,
        crate::type_computations::Error,
    > {
        let mut overlay = std::collections::BTreeMap::new();
        if function_parameters.is_empty() {
            return Ok(overlay);
        }
        let mut seen_callables = BTreeSet::new();
        for declaration in function_parameters {
            *fuel = fuel
                .checked_sub(declaration.parameters.len().saturating_add(1))
                .ok_or(crate::type_computations::Error::Budget)?;
            if !seen_callables.insert(declaration.declaration) {
                return Err(crate::type_computations::Error::Structure(
                    "duplicate function parameter declaration".into(),
                ));
            }
            for domain in &declaration.domains {
                crate::type_computations::charge_term(domain, fuel)?;
            }
            Self::validate_declaration_parameters(&declaration.parameters, &declaration.domains)
                .map_err(crate::type_computations::Error::Scope)?;
        }
        for declaration in function_parameters {
            let ids = &declaration.parameters;
            let domains = &declaration.domains;
            *fuel = fuel
                .checked_sub(ids.len().saturating_add(1))
                .ok_or(crate::type_computations::Error::Budget)?;
            if ids.is_empty() && domains.is_empty() {
                continue;
            }
            for domain in domains {
                crate::type_computations::charge_term(domain, fuel)?;
            }
            for (index, &id) in ids.iter().enumerate() {
                let domain = domains
                    .get(index)
                    .unwrap_or(&Term::Primitive(Primitive::Type));
                if let Some(previous) = overlay
                    .get(&id)
                    .or_else(|| nominal_domains.get(&id))
                    .or_else(|| trait_impl_domains.get(&id))
                {
                    if previous != domain {
                        return Err(crate::type_computations::Error::Structure(
                            "conflicting captured declaration parameter domain".into(),
                        ));
                    }
                } else {
                    overlay.insert(id, domain.clone());
                }
            }
        }
        Ok(overlay)
    }

    pub(crate) fn declaration_parameter_domains_base_checked(
        &self,
        fuel: &mut usize,
    ) -> Result<
        std::collections::BTreeMap<crate::DeclarationId, Term>,
        crate::type_computations::Error,
    > {
        let mut result = std::collections::BTreeMap::new();
        for declaration in &self.traits {
            *fuel = fuel
                .checked_sub(declaration.type_parameters.len().saturating_add(1))
                .ok_or(crate::type_computations::Error::Budget)?;
            if !declaration.parameter_types.is_empty()
                && declaration.parameter_types.len() != declaration.type_parameters.len()
            {
                return Err(crate::type_computations::Error::Structure(
                    "trait parameter domain count mismatch".into(),
                ));
            }
            if declaration.type_parameters.len() <= 16 {
                for (index, &param_id) in declaration.type_parameters.iter().enumerate() {
                    if param_id == declaration.self_parameter
                        || declaration.type_parameters[..index].contains(&param_id)
                    {
                        return Err(crate::type_computations::Error::Structure(
                            "duplicate trait parameter identity".into(),
                        ));
                    }
                    let domain = declaration
                        .parameter_types
                        .get(index)
                        .unwrap_or(&Term::Primitive(Primitive::Type));
                    crate::type_computations::charge_term(domain, fuel)?;
                    if !matches!(domain, Term::Primitive(Primitive::Type))
                        && domain.sort() != Sort::Type
                    {
                        return Err(crate::type_computations::Error::Structure(
                            "trait parameter domain must be a Type".into(),
                        ));
                    }
                }
            } else {
                let mut seen = BTreeSet::from([declaration.self_parameter]);
                for (index, &param_id) in declaration.type_parameters.iter().enumerate() {
                    if !seen.insert(param_id) {
                        return Err(crate::type_computations::Error::Structure(
                            "duplicate trait parameter identity".into(),
                        ));
                    }
                    let domain = declaration
                        .parameter_types
                        .get(index)
                        .unwrap_or(&Term::Primitive(Primitive::Type));
                    crate::type_computations::charge_term(domain, fuel)?;
                    if !matches!(domain, Term::Primitive(Primitive::Type))
                        && domain.sort() != Sort::Type
                    {
                        return Err(crate::type_computations::Error::Structure(
                            "trait parameter domain must be a Type".into(),
                        ));
                    }
                }
            }
            // Charge and insert Self parameter, matching binders_with_self_checked + loop.
            *fuel = fuel
                .checked_sub(1)
                .ok_or(crate::type_computations::Error::Budget)?;
            if result
                .insert(declaration.self_parameter, Term::Primitive(Primitive::Type))
                .is_some()
            {
                return Err(crate::type_computations::Error::Structure(
                    "duplicate trait parameter identity across declarations".into(),
                ));
            }
            for (index, &param_id) in declaration.type_parameters.iter().enumerate() {
                let domain = declaration
                    .parameter_types
                    .get(index)
                    .unwrap_or(&Term::Primitive(Primitive::Type));
                crate::type_computations::charge_term(domain, fuel)?;
                if result.insert(param_id, domain.clone()).is_some() {
                    return Err(crate::type_computations::Error::Structure(
                        "duplicate trait parameter identity across declarations".into(),
                    ));
                }
            }
        }
        let mut inherited_ids = BTreeSet::new();
        for (ids, domains) in self
            .structs
            .iter()
            .map(|d| (&d.type_parameters, &d.parameter_types))
            .chain(
                self.enums
                    .iter()
                    .map(|d| (&d.type_parameters, &d.parameter_types)),
            )
            .chain(
                self.implementations
                    .iter()
                    .map(|d| (&d.type_parameters, &d.parameter_types)),
            )
        {
            *fuel = fuel
                .checked_sub(ids.len().saturating_add(1))
                .ok_or(crate::type_computations::Error::Budget)?;
            if ids.is_empty() && domains.is_empty() {
                continue;
            }
            for domain in domains {
                crate::type_computations::charge_term(domain, fuel)?;
            }
            Self::validate_declaration_parameters(ids, domains)
                .map_err(crate::type_computations::Error::Scope)?;
            for (index, &id) in ids.iter().enumerate() {
                let domain = domains
                    .get(index)
                    .unwrap_or(&Term::Primitive(Primitive::Type));
                // Synthetic inherent implementations inherit the container's
                // binder identities. Reuse is valid only with the same domain.
                if inherited_ids.contains(&id) {
                    if result.get(&id) != Some(domain) {
                        return Err(crate::type_computations::Error::Structure(
                            "conflicting inherited declaration parameter domain".into(),
                        ));
                    }
                    continue;
                }
                if result.insert(id, domain.clone()).is_some() {
                    return Err(crate::type_computations::Error::Structure(
                        "duplicate declaration parameter identity".into(),
                    ));
                }
                inherited_ids.insert(id);
            }
        }
        // Newtypes and transparent alias guards can repeat lexical captures
        // from traits or nominal containers. Reuse requires the same domain;
        // their own inputs also provide declaration evidence to generated code.
        for (ids, domains) in self
            .newtypes
            .iter()
            .map(|d| (&d.type_parameters, &d.parameter_types))
            .chain(
                self.alias_contracts
                    .iter()
                    .map(|d| (&d.parameters, &d.parameter_types)),
            )
        {
            *fuel = fuel
                .checked_sub(ids.len().saturating_add(1))
                .ok_or(crate::type_computations::Error::Budget)?;
            if ids.is_empty() && domains.is_empty() {
                continue;
            }
            for domain in domains {
                crate::type_computations::charge_term(domain, fuel)?;
            }
            Self::validate_declaration_parameters(ids, domains)
                .map_err(crate::type_computations::Error::Scope)?;
            for (index, &id) in ids.iter().enumerate() {
                let domain = domains
                    .get(index)
                    .unwrap_or(&Term::Primitive(Primitive::Type));
                if let Some(previous) = result.get(&id) {
                    if previous != domain {
                        return Err(crate::type_computations::Error::Structure(
                            "conflicting captured declaration parameter domain".into(),
                        ));
                    }
                } else {
                    result.insert(id, domain.clone());
                }
            }
        }
        Ok(result)
    }

    #[inline]
    fn validate_declaration_parameters(
        ids: &[crate::DeclarationId],
        domains: &[Term],
    ) -> Result<(), crate::TypeError> {
        if !domains.is_empty() && domains.len() != ids.len() {
            return Err(crate::TypeError::ArgumentCount {
                expected: ids.len(),
                actual: domains.len(),
            });
        }
        if ids.len() <= 16 {
            for (i, &id) in ids.iter().enumerate() {
                if ids[..i].contains(&id) {
                    return Err(crate::TypeError::DuplicateDeclarationParameter(id));
                }
            }
        } else {
            let mut seen = BTreeSet::new();
            for &id in ids {
                if !seen.insert(id) {
                    return Err(crate::TypeError::DuplicateDeclarationParameter(id));
                }
            }
        }
        for domain in domains {
            if matches!(domain, Term::Primitive(Primitive::Type)) {
                continue;
            }
            let sort = domain.sort();
            if sort != Sort::Type {
                return Err(crate::TypeError::WrongSort {
                    expected: Sort::Type,
                    actual: sort,
                });
            }
            domain.check_scope(&[])?;
        }
        Ok(())
    }

    fn merge_function_parameter_domains(
        result: &mut std::collections::BTreeMap<crate::DeclarationId, Term>,
        function_parameters: &[crate::function_parameters::Declaration],
        fuel: &mut usize,
    ) -> Result<(), crate::type_computations::Error> {
        if function_parameters.is_empty() {
            return Ok(());
        }
        let mut callable_ids = BTreeSet::new();
        for declaration in function_parameters {
            *fuel = fuel
                .checked_sub(declaration.parameters.len().saturating_add(1))
                .ok_or(crate::type_computations::Error::Budget)?;
            if !callable_ids.insert(declaration.declaration) {
                return Err(crate::type_computations::Error::Structure(
                    "duplicate function parameter declaration".into(),
                ));
            }
            for domain in &declaration.domains {
                crate::type_computations::charge_term(domain, fuel)?;
            }
            Self::validate_declaration_parameters(&declaration.parameters, &declaration.domains)
                .map_err(crate::type_computations::Error::Scope)?;
        }
        for declaration in function_parameters {
            let ids = &declaration.parameters;
            let domains = &declaration.domains;
            *fuel = fuel
                .checked_sub(ids.len().saturating_add(1))
                .ok_or(crate::type_computations::Error::Budget)?;
            if ids.is_empty() && domains.is_empty() {
                continue;
            }
            for domain in domains {
                crate::type_computations::charge_term(domain, fuel)?;
            }
            for (index, &id) in ids.iter().enumerate() {
                let domain = domains
                    .get(index)
                    .unwrap_or(&Term::Primitive(Primitive::Type));
                if let Some(previous) = result.get(&id) {
                    if previous != domain {
                        return Err(crate::type_computations::Error::Structure(
                            "conflicting captured declaration parameter domain".into(),
                        ));
                    }
                } else {
                    result.insert(id, domain.clone());
                }
            }
        }
        Ok(())
    }
}
