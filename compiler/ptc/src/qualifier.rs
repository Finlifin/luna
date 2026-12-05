//! A04 `Qualified(T, q)` outer type-qualification predicate
//! (`docs/type/propositional-constraints/atoms.md`).
//!
//! Checks the outermost qualification axis (`Optional`, `ErrorResult`,
//! `Effectful`, `Closure`, `Lifted`) without collapsing payloads.
//! Open rigids stay `Unknown`; facts propagate across EUF `Eq` classes.
pub use nir::TypeQualifier;
use nir::{Sort, Term};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QualifiedQuery {
    pub ty: Term,
    pub qualifier: TypeQualifier,
}

impl QualifiedQuery {
    pub fn validate(&self, scope: &[Vec<Sort>]) -> Result<(), String> {
        if self.ty.sort() != Sort::Type {
            return Err("Qualified requires a Type term".into());
        }
        self.ty
            .check_scope(scope)
            .map_err(|e| format!("invalid Qualified type: {e:?}"))
    }

    pub fn evaluate(&self) -> Option<bool> {
        evaluate_term(&self.ty, self.qualifier)
    }
}

/// Evaluate outer qualification for a concrete type term.
/// Open rigids, bound slots, holes, and unresolved projections return `None`.
pub(crate) fn evaluate_term(ty: &Term, qualifier: TypeQualifier) -> Option<bool> {
    match ty {
        Term::Optional(_) => Some(qualifier == TypeQualifier::Optional),
        Term::ErrorResult { errors, result } => {
            if errors.is_empty() {
                evaluate_term(result, qualifier)
            } else {
                Some(qualifier == TypeQualifier::ErrorResult)
            }
        }
        Term::DeferredErrorResult { .. } => Some(qualifier == TypeQualifier::ErrorResult),
        Term::Computation { effects, result } => {
            if effects.is_empty() {
                evaluate_term(result, qualifier)
            } else {
                Some(qualifier == TypeQualifier::Effectful)
            }
        }
        Term::ContextualClosure { .. } | Term::ClosureContextType => {
            Some(qualifier == TypeQualifier::Closure)
        }
        Term::Closure {
            environment,
            signature,
        } => {
            if environment.is_empty() {
                evaluate_term(signature, qualifier)
            } else {
                Some(qualifier == TypeQualifier::Closure)
            }
        }
        Term::Lift(_) => Some(qualifier == TypeQualifier::Lifted),
        Term::Primitive(_)
        | Term::Pointer(_)
        | Term::Tuple(_)
        | Term::Record(_)
        | Term::Nominal { .. }
        | Term::NormalForm { .. }
        | Term::Function { .. }
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(..)
        | Term::UnsafeFunction(_)
        | Term::PureFunction(_)
        | Term::TraitObject { .. }
        | Term::AnyType
        | Term::EffectRowType
        | Term::ErrorRowType
        | Term::ReachabilityType => Some(false),
        _ => None,
    }
}

/// Outermost qualification axes are mutually exclusive on any EUF class:
/// knowing `Qualified(T, q) = true` implies `Qualified(T, q') = false` for `q' != q`.
pub(crate) fn consequence(
    known: TypeQualifier,
    truth: bool,
    target: TypeQualifier,
) -> Option<bool> {
    if known == target {
        return Some(truth);
    }
    if truth { Some(false) } else { None }
}

/// Concrete witness seeds covering unqualified and every outer qualifier axis.
pub(crate) fn witnesses() -> Vec<Term> {
    use nir::Primitive;
    let bool_ty = Term::Primitive(Primitive::Bool);
    let err_ty = Term::Primitive(Primitive::U8);
    let op = nir::effects::Operation {
        declaration: nir::DeclarationId {
            package: u64::MAX - 1,
            local: 0,
        },
        arguments: Vec::new(),
    };
    vec![
        bool_ty.clone(),
        Term::Optional(Box::new(bool_ty.clone())),
        Term::ErrorResult {
            errors: vec![err_ty],
            result: Box::new(bool_ty.clone()),
        },
        Term::Computation {
            effects: vec![op],
            result: Box::new(bool_ty.clone()),
        },
        Term::Closure {
            environment: vec![bool_ty.clone()],
            signature: Box::new(Term::Function {
                parameters: Vec::new(),
                result: Box::new(bool_ty.clone()),
            }),
        },
        Term::Lift(Box::new(bool_ty)),
    ]
}

impl fmt::Display for QualifiedQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(qualified {} {})", self.ty, self.qualifier)
    }
}
