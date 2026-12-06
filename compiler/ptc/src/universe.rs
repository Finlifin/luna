//! A03 `InUniverse(T, u)` language-universe membership predicate
//! (`docs/type/propositional-constraints/atoms.md`).
//!
//! Universes are not mutually exclusive:
//! - `Runtime` implies `Comptime` and `not TypeLevel`.
//! - `TypeLevel` implies `Comptime` and `not Runtime`.
//! - `Comptime` does NOT imply `not Runtime` or `not TypeLevel`.
//! Open rigids and unresolved heads stay `Unknown`.
use crate::DeclarationTheory;
pub use nir::Universe;
use nir::{Primitive, Sort, Term};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct UniverseQuery {
    pub ty: Term,
    pub universe: Universe,
}

impl UniverseQuery {
    pub fn validate(&self, scope: &[Vec<Sort>]) -> Result<(), String> {
        if self.ty.sort() != Sort::Type {
            return Err("InUniverse requires a Type term".into());
        }
        self.ty
            .check_scope(scope)
            .map_err(|e| format!("invalid InUniverse type: {e:?}"))
    }

    pub fn evaluate_in(&self, theory: &DeclarationTheory) -> Option<bool> {
        evaluate_term(&self.ty, self.universe, theory)
    }
}

/// Evaluate known universe membership for a concrete type term.
/// Returns `None` for open rigids, bound variables, or opaque heads.
pub(crate) fn evaluate_term(
    ty: &Term,
    universe: Universe,
    theory: &DeclarationTheory,
) -> Option<bool> {
    evaluate_at(ty, universe, theory, 0)
}

fn evaluate_at(
    ty: &Term,
    universe: Universe,
    theory: &DeclarationTheory,
    depth: usize,
) -> Option<bool> {
    if depth >= 128 {
        return None;
    }
    match ty {
        Term::Primitive(Primitive::Type) => Some(match universe {
            Universe::TypeLevel | Universe::Comptime => true,
            Universe::Runtime => false,
        }),
        Term::Primitive(
            Primitive::Integer
            | Primitive::Float
            | Primitive::Object
            | Primitive::Unit
            | Primitive::MemoryView
            | Primitive::MemoryEffect,
        )
        | Term::AnyType
        | Term::ClosureContextType
        | Term::EffectRowType
        | Term::ErrorRowType
        | Term::ReachabilityType
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(..)
        | Term::Lift(_) => Some(match universe {
            Universe::Comptime => true,
            Universe::Runtime | Universe::TypeLevel => false,
        }),
        Term::Primitive(
            Primitive::Bool
            | Primitive::Char
            | Primitive::Symbol
            | Primitive::Str
            | Primitive::Void
            | Primitive::Never
            | Primitive::Continuation
            | Primitive::I8
            | Primitive::I16
            | Primitive::I32
            | Primitive::I64
            | Primitive::I128
            | Primitive::Isize
            | Primitive::U8
            | Primitive::U16
            | Primitive::U32
            | Primitive::U64
            | Primitive::U128
            | Primitive::Usize
            | Primitive::F16
            | Primitive::Bf16
            | Primitive::F32
            | Primitive::F64
            | Primitive::BitVec(_),
        ) => Some(match universe {
            Universe::Runtime | Universe::Comptime => true,
            Universe::TypeLevel => false,
        }),
        Term::Pointer(_) | Term::TraitObject { .. } => Some(match universe {
            Universe::Runtime | Universe::Comptime => true,
            Universe::TypeLevel => false,
        }),
        Term::Optional(inner) => match universe {
            Universe::TypeLevel => Some(false),
            Universe::Runtime | Universe::Comptime => {
                evaluate_at(inner, universe, theory, depth + 1)
            }
        },
        Term::Tuple(elems) => match universe {
            Universe::TypeLevel => Some(false),
            Universe::Runtime | Universe::Comptime => {
                evaluate_components(elems.iter(), universe, theory, depth + 1)
            }
        },
        Term::Record(fields) => match universe {
            Universe::TypeLevel => Some(false),
            Universe::Runtime | Universe::Comptime => {
                evaluate_components(fields.iter().map(|(_, ty)| ty), universe, theory, depth + 1)
            }
        },
        Term::ErrorResult { errors, result } => match universe {
            Universe::TypeLevel => {
                if errors.is_empty() {
                    evaluate_at(result, universe, theory, depth + 1)
                } else {
                    Some(false)
                }
            }
            Universe::Runtime | Universe::Comptime => evaluate_components(
                errors.iter().chain(std::iter::once(result.as_ref())),
                universe,
                theory,
                depth + 1,
            ),
        },
        Term::DeferredErrorResult { result, .. } => match universe {
            Universe::TypeLevel => Some(false),
            Universe::Runtime => {
                if evaluate_at(result, Universe::Runtime, theory, depth + 1) == Some(false) {
                    Some(false)
                } else {
                    None
                }
            }
            Universe::Comptime => None,
        },
        Term::Computation { effects, result } => match universe {
            Universe::TypeLevel => {
                if effects.is_empty() {
                    evaluate_at(result, universe, theory, depth + 1)
                } else {
                    Some(false)
                }
            }
            Universe::Runtime | Universe::Comptime => {
                evaluate_at(result, universe, theory, depth + 1)
            }
        },
        Term::UnsafeFunction(inner) | Term::PureFunction(inner) => {
            evaluate_at(inner, universe, theory, depth + 1)
        }
        Term::Function { parameters, result } => match universe {
            Universe::TypeLevel => Some(false),
            Universe::Runtime => {
                if parameters.iter().any(|p| p.sort != Sort::Runtime) {
                    return Some(false);
                }
                evaluate_components(
                    parameters
                        .iter()
                        .map(|p| &p.ty)
                        .chain(std::iter::once(result.as_ref())),
                    Universe::Runtime,
                    theory,
                    depth + 1,
                )
            }
            Universe::Comptime => evaluate_components(
                parameters
                    .iter()
                    .map(|p| &p.ty)
                    .chain(std::iter::once(result.as_ref())),
                Universe::Comptime,
                theory,
                depth + 1,
            ),
        },
        Term::Closure {
            environment,
            signature,
        } => match universe {
            Universe::TypeLevel => Some(false),
            Universe::Runtime | Universe::Comptime => evaluate_components(
                environment
                    .iter()
                    .chain(std::iter::once(signature.as_ref())),
                universe,
                theory,
                depth + 1,
            ),
        },
        Term::ContextualClosure { signature, .. } => match universe {
            Universe::TypeLevel => Some(false),
            Universe::Runtime => {
                if evaluate_at(signature, Universe::Runtime, theory, depth + 1) == Some(false) {
                    Some(false)
                } else {
                    None
                }
            }
            Universe::Comptime => None,
        },
        Term::Nominal {
            declaration,
            arguments,
        } => match universe {
            Universe::TypeLevel => Some(false),
            Universe::Runtime | Universe::Comptime => {
                if arguments.is_empty() {
                    if theory
                        .constructors
                        .comptime_only_nominals
                        .contains(declaration)
                    {
                        return Some(matches!(universe, Universe::Comptime));
                    }
                    if theory.constructors.sized_nominals.contains(declaration) {
                        return Some(true);
                    }
                }
                if let Some(summary) = theory.struct_fields.get(declaration) {
                    if summary.binders.is_empty() && arguments.is_empty() {
                        return evaluate_components(
                            summary.fields.iter().map(|(_, ty)| ty),
                            universe,
                            theory,
                            depth + 1,
                        );
                    }
                    if summary.binders.len() == arguments.len() {
                        let mut instantiated = Vec::with_capacity(summary.fields.len());
                        for (_, field_ty) in &summary.fields {
                            let Ok(ty) =
                                field_ty.instantiate_parameters(&summary.binders, arguments)
                            else {
                                return None;
                            };
                            instantiated.push(ty);
                        }
                        return evaluate_components(
                            instantiated.iter(),
                            universe,
                            theory,
                            depth + 1,
                        );
                    }
                }
                None
            }
        },
        Term::NormalForm {
            head,
            sort: Sort::Type,
            arguments,
        } => {
            if theory.list_inference_heads.contains(head) {
                return Some(match universe {
                    Universe::Comptime => true,
                    Universe::Runtime | Universe::TypeLevel => false,
                });
            }
            if theory.constructors.tuple_heads.contains(head) {
                if universe == Universe::TypeLevel {
                    return Some(false);
                }
                if let Some(elements) =
                    nir::normal_forms::type_list_fields_with_layouts(arguments, &|id| {
                        theory.list_inference_heads.contains(&id)
                    })
                {
                    return evaluate_components(elements.iter(), universe, theory, depth + 1);
                }
                if let [Term::TupleValue(elements)] = arguments.as_slice() {
                    return evaluate_components(elements.iter(), universe, theory, depth + 1);
                }
                return None;
            }
            if theory.constructors.array_heads.contains(head) && arguments.len() == 2 {
                return match universe {
                    Universe::TypeLevel => Some(false),
                    Universe::Runtime | Universe::Comptime => {
                        evaluate_at(&arguments[0], universe, theory, depth + 1)
                    }
                };
            }
            if theory.constructors.storage_heads.contains(head) && arguments.len() == 1 {
                return match universe {
                    Universe::TypeLevel => Some(false),
                    Universe::Runtime | Universe::Comptime => {
                        evaluate_at(&arguments[0], universe, theory, depth + 1)
                    }
                };
            }
            None
        }
        _ => None,
    }
}

fn evaluate_components<'a>(
    components: impl Iterator<Item = &'a Term>,
    universe: Universe,
    theory: &DeclarationTheory,
    depth: usize,
) -> Option<bool> {
    let mut saw_unknown = false;
    for component in components {
        match evaluate_at(component, universe, theory, depth) {
            Some(false) => return Some(false),
            Some(true) => {}
            None => saw_unknown = true,
        }
    }
    if saw_unknown { None } else { Some(true) }
}

/// Sound cross-universe implication on the same EUF class:
/// - `Runtime = true` => `Comptime = true`, `TypeLevel = false`.
/// - `TypeLevel = true` => `Comptime = true`, `Runtime = false`.
/// - `Comptime = false` => `Runtime = false`, `TypeLevel = false`.
/// `Comptime = true` never excludes `Runtime` or `TypeLevel`.
pub(crate) fn consequence(known: Universe, truth: bool, target: Universe) -> Option<bool> {
    if known == target {
        return Some(truth);
    }
    match (known, truth, target) {
        (Universe::Runtime, true, Universe::TypeLevel) => Some(false),
        (Universe::Runtime, true, Universe::Comptime) => Some(true),
        (Universe::TypeLevel, true, Universe::Runtime) => Some(false),
        (Universe::TypeLevel, true, Universe::Comptime) => Some(true),
        (Universe::Comptime, false, Universe::Runtime) => Some(false),
        (Universe::Comptime, false, Universe::TypeLevel) => Some(false),
        _ => None,
    }
}

/// Concrete witness seeds covering all three universe profiles:
/// - `Bool`: Runtime + Comptime (not TypeLevel)
/// - `Integer`: Comptime only (not Runtime, not TypeLevel)
/// - `Type`: TypeLevel + Comptime (not Runtime)
pub(crate) fn witnesses() -> [Term; 3] {
    [
        Term::Primitive(Primitive::Bool),
        Term::Primitive(Primitive::Integer),
        Term::Primitive(Primitive::Type),
    ]
}

impl fmt::Display for UniverseQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(in-universe {} {})", self.ty, self.universe)
    }
}
