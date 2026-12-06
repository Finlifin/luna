//! Field membership and field-type resolution queries for `Type.predicates.has_field`
//! and `Term::FieldType` over structural records (`Term::Record`) and checked structs.
use crate::DeclarationTheory;
use nir::{NominalKind, Term};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HasFieldQuery {
    pub ty: Term,
    pub field: Term,
}

impl HasFieldQuery {
    pub fn evaluate_in(&self, theory: &DeclarationTheory) -> Option<bool> {
        if let Term::Symbol(name) = &self.field {
            return has_field_known(theory, &self.ty, name.as_ref());
        }
        has_no_fields(theory, &self.ty).then_some(false)
    }
}

pub(crate) fn has_no_fields(theory: &DeclarationTheory, ty: &Term) -> bool {
    match ty {
        Term::Record(fields) => fields.is_empty(),
        Term::Nominal { declaration, .. } => {
            if let Some(summary) = theory.struct_fields.get(declaration) {
                summary.fields.is_empty()
            } else {
                matches!(
                    theory.constructors.nominal_constructors.get(declaration),
                    Some(Some(NominalKind::Enum | NominalKind::Newtype))
                )
            }
        }
        Term::NormalForm {
            head,
            sort: nir::Sort::Type,
            ..
        } if theory.constructors.tuple_heads.contains(head)
            || theory.list_inference_heads.contains(head)
            || theory.constructors.array_heads.contains(head)
            || theory.constructors.storage_heads.contains(head) =>
        {
            true
        }
        Term::ErrorResult { errors, result } if errors.is_empty() => has_no_fields(theory, result),
        Term::Computation { effects, result } if effects.is_empty() => {
            has_no_fields(theory, result)
        }
        Term::Closure {
            environment,
            signature,
        } if environment.is_empty() => has_no_fields(theory, signature),
        Term::Primitive(_)
        | Term::Tuple(_)
        | Term::Function { .. }
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(..)
        | Term::UnsafeFunction(_)
        | Term::PureFunction(_)
        | Term::Pointer(_)
        | Term::Optional(_)
        | Term::Lift(_)
        | Term::TraitObject { .. }
        | Term::Closure { .. }
        | Term::ClosureContextType
        | Term::AnyType
        | Term::EffectRowType
        | Term::ErrorRowType
        | Term::ReachabilityType
        | Term::ErrorResult { .. }
        | Term::Computation { .. }
        | Term::Unit => true,
        _ => false,
    }
}

pub(crate) fn has_field_known(theory: &DeclarationTheory, ty: &Term, field: &str) -> Option<bool> {
    match ty {
        Term::Record(fields) => Some(fields.iter().any(|(name, _)| name == field)),
        Term::Nominal { declaration, .. } => {
            if let Some(summary) = theory.struct_fields.get(declaration) {
                Some(summary.fields.iter().any(|(name, _)| name == field))
            } else if matches!(
                theory.constructors.nominal_constructors.get(declaration),
                Some(Some(NominalKind::Enum | NominalKind::Newtype))
            ) {
                Some(false)
            } else {
                None
            }
        }
        Term::NormalForm {
            head,
            sort: nir::Sort::Type,
            ..
        } if theory.constructors.tuple_heads.contains(head)
            || theory.list_inference_heads.contains(head)
            || theory.constructors.array_heads.contains(head)
            || theory.constructors.storage_heads.contains(head) =>
        {
            Some(false)
        }
        Term::ErrorResult { errors, result } if errors.is_empty() => {
            has_field_known(theory, result, field)
        }
        Term::Computation { effects, result } if effects.is_empty() => {
            has_field_known(theory, result, field)
        }
        Term::Closure {
            environment,
            signature,
        } if environment.is_empty() => has_field_known(theory, signature, field),
        Term::Primitive(_)
        | Term::Tuple(_)
        | Term::Function { .. }
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(..)
        | Term::UnsafeFunction(_)
        | Term::PureFunction(_)
        | Term::Pointer(_)
        | Term::Optional(_)
        | Term::Lift(_)
        | Term::TraitObject { .. }
        | Term::Closure { .. }
        | Term::ClosureContextType
        | Term::AnyType
        | Term::EffectRowType
        | Term::ErrorRowType
        | Term::ReachabilityType
        | Term::ErrorResult { .. }
        | Term::Computation { .. }
        | Term::Unit => Some(false),
        _ => None,
    }
}

pub(crate) fn resolve_field_type(
    theory: &DeclarationTheory,
    ty: &Term,
    field: &str,
) -> Option<Term> {
    match ty {
        Term::Record(fields) => fields
            .iter()
            .find(|(name, _)| name == field)
            .map(|(_, field_ty)| field_ty.clone()),
        Term::Nominal {
            declaration,
            arguments,
        } => {
            let summary = theory.struct_fields.get(declaration)?;
            let (_, raw_ty) = summary.fields.iter().find(|(name, _)| name == field)?;
            if summary.binders.is_empty() {
                return Some(raw_ty.clone());
            }
            raw_ty
                .instantiate_parameters(&summary.binders, arguments)
                .ok()
        }
        _ => None,
    }
}

impl fmt::Display for HasFieldQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(has-field {} {})", self.ty, self.field)
    }
}
