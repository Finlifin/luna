//! A05 `HasSlot(T, s)` member-slot existence predicate
//! (`docs/type/propositional-constraints/atoms.md`).
//!
//! Discriminates selector kinds:
//! - `Field(name)`: checked struct descriptors and structural records (bridged with `HasField`).
//! - `Index(idx)`: tuples and normal-form tuple heads with known element lists.
//! - `Variant(name)`: checked enum descriptors.
//! Non-applicable closed heads refute; open rigids and opaque descriptors stay `Unknown`.
use crate::{DeclarationTheory, has_field};
pub use nir::SlotSelector;
use nir::{NominalKind, Sort, Term};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SlotQuery {
    pub ty: Term,
    pub slot: SlotSelector,
}

impl SlotQuery {
    pub fn validate(&self, scope: &[Vec<Sort>]) -> Result<(), String> {
        if self.ty.sort() != Sort::Type {
            return Err("HasSlot requires a Type subject".into());
        }
        self.ty
            .check_scope(scope)
            .map_err(|e| format!("invalid HasSlot subject: {e:?}"))
    }

    pub fn evaluate_in(&self, theory: &DeclarationTheory) -> Option<bool> {
        evaluate_term(theory, &self.ty, &self.slot)
    }
}

pub(crate) fn evaluate_term(
    theory: &DeclarationTheory,
    ty: &Term,
    slot: &SlotSelector,
) -> Option<bool> {
    match slot {
        SlotSelector::Field(name) => evaluate_field(theory, ty, name.as_ref()),
        SlotSelector::Index(index) => evaluate_index(theory, ty, *index),
        SlotSelector::Variant(name) => evaluate_variant(theory, ty, name.as_ref()),
    }
}

fn evaluate_field(theory: &DeclarationTheory, ty: &Term, name: &str) -> Option<bool> {
    if let Some(known) = has_field::has_field_known(theory, ty, name) {
        return Some(known);
    }
    match ty {
        Term::NormalForm {
            head,
            sort: Sort::Type,
            ..
        } if is_closed_builtin_nf_head(theory, *head) => Some(false),
        Term::ErrorResult { errors, result } if errors.is_empty() => {
            evaluate_field(theory, result, name)
        }
        Term::Computation { effects, result } if effects.is_empty() => {
            evaluate_field(theory, result, name)
        }
        Term::Closure {
            environment,
            signature,
        } if environment.is_empty() => evaluate_field(theory, signature, name),
        Term::Lift(_)
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(..)
        | Term::UnsafeFunction(_)
        | Term::PureFunction(_)
        | Term::TraitObject { .. }
        | Term::Closure { .. }
        | Term::ClosureContextType
        | Term::AnyType
        | Term::EffectRowType
        | Term::ErrorRowType
        | Term::ReachabilityType => Some(false),
        _ => None,
    }
}

fn evaluate_index(theory: &DeclarationTheory, ty: &Term, index: usize) -> Option<bool> {
    match ty {
        Term::Tuple(elements) => Some(index < elements.len()),
        Term::NormalForm {
            head,
            sort: Sort::Type,
            arguments,
        } => {
            if theory.constructors.tuple_heads.contains(head) {
                if let Some(elements) =
                    nir::normal_forms::type_list_fields_with_layouts(arguments, &|id| {
                        theory.list_inference_heads.contains(&id)
                    })
                {
                    return Some(index < elements.len());
                }
                if let [Term::TupleValue(elements)] = arguments.as_slice() {
                    return Some(index < elements.len());
                }
                if let [
                    Term::NominalValue {
                        variant: None,
                        fields,
                        ..
                    },
                ] = arguments.as_slice()
                {
                    return Some(index < fields.len());
                }
                return None;
            }
            if is_closed_builtin_nf_head(theory, *head) {
                return Some(false);
            }
            None
        }
        Term::ErrorResult { errors, result } => {
            if errors.is_empty() {
                evaluate_index(theory, result, index)
            } else {
                Some(false)
            }
        }
        Term::Computation { effects, result } => {
            if effects.is_empty() {
                evaluate_index(theory, result, index)
            } else {
                Some(false)
            }
        }
        Term::Closure {
            environment,
            signature,
        } => {
            if environment.is_empty() {
                evaluate_index(theory, signature, index)
            } else {
                Some(false)
            }
        }
        Term::Primitive(_)
        | Term::Record(_)
        | Term::Nominal { .. }
        | Term::Pointer(_)
        | Term::Optional(_)
        | Term::Function { .. }
        | Term::Lift(_)
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(..)
        | Term::UnsafeFunction(_)
        | Term::PureFunction(_)
        | Term::TraitObject { .. }
        | Term::ClosureContextType
        | Term::AnyType
        | Term::EffectRowType
        | Term::ErrorRowType
        | Term::ReachabilityType
        | Term::Unit => Some(false),
        _ => None,
    }
}

fn evaluate_variant(theory: &DeclarationTheory, ty: &Term, name: &str) -> Option<bool> {
    match ty {
        Term::Nominal { declaration, .. } => {
            if let Some(summary) = theory.enum_variants.get(declaration) {
                Some(summary.variants.iter().any(|v| v == name))
            } else if matches!(
                theory.constructors.nominal_constructors.get(declaration),
                Some(Some(NominalKind::Struct | NominalKind::Newtype))
            ) || theory.struct_fields.contains_key(declaration)
            {
                Some(false)
            } else {
                None
            }
        }
        Term::NormalForm {
            head,
            sort: Sort::Type,
            ..
        } if is_closed_builtin_nf_head(theory, *head) => Some(false),
        Term::ErrorResult { errors, result } => {
            if errors.is_empty() {
                evaluate_variant(theory, result, name)
            } else {
                Some(false)
            }
        }
        Term::Computation { effects, result } => {
            if effects.is_empty() {
                evaluate_variant(theory, result, name)
            } else {
                Some(false)
            }
        }
        Term::Closure {
            environment,
            signature,
        } => {
            if environment.is_empty() {
                evaluate_variant(theory, signature, name)
            } else {
                Some(false)
            }
        }
        Term::Primitive(_)
        | Term::Tuple(_)
        | Term::Record(_)
        | Term::Pointer(_)
        | Term::Optional(_)
        | Term::Function { .. }
        | Term::Lift(_)
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(..)
        | Term::UnsafeFunction(_)
        | Term::PureFunction(_)
        | Term::TraitObject { .. }
        | Term::ClosureContextType
        | Term::AnyType
        | Term::EffectRowType
        | Term::ErrorRowType
        | Term::ReachabilityType
        | Term::Unit => Some(false),
        _ => None,
    }
}

fn is_closed_builtin_nf_head(theory: &DeclarationTheory, head: nir::DeclarationId) -> bool {
    theory.constructors.tuple_heads.contains(&head)
        || theory.list_inference_heads.contains(&head)
        || theory.constructors.array_heads.contains(&head)
        || theory.constructors.storage_heads.contains(&head)
}

impl fmt::Display for SlotQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(has-slot {} {})", self.ty, self.slot)
    }
}
