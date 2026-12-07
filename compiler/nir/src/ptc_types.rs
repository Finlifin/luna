//! Supporting types for PTC type predicates (A03, A04, A05, A07, A08).
use crate::{DeclarationId, Term};
use std::{fmt, sync::Arc};

/// Language universe membership for PTC `InUniverse` predicates (A03).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Universe {
    Comptime,
    Runtime,
    TypeLevel,
}

impl fmt::Display for Universe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Comptime => "comptime",
            Self::Runtime => "runtime",
            Self::TypeLevel => "type-level",
        })
    }
}

/// Outer type qualification axis for PTC `Qualified` predicates (A04).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TypeQualifier {
    Optional,
    ErrorResult,
    Effectful,
    Closure,
    Lifted,
}

impl TypeQualifier {
    /// Evaluate outer qualification for a concrete type term.
    /// Open rigids, bound slots, holes, and unresolved projections return `None`.
    pub fn evaluate_term(self, ty: &crate::Term) -> Option<bool> {
        use crate::Term;
        match ty {
            Term::Optional(_) => Some(self == Self::Optional),
            Term::ErrorResult { errors, result } => {
                if errors.is_empty() {
                    self.evaluate_term(result)
                } else {
                    Some(self == Self::ErrorResult)
                }
            }
            Term::DeferredErrorResult { .. } => Some(self == Self::ErrorResult),
            Term::Computation { effects, result } => {
                if effects.is_empty() {
                    self.evaluate_term(result)
                } else {
                    Some(self == Self::Effectful)
                }
            }
            Term::ContextualClosure { .. } | Term::ClosureContextType => {
                Some(self == Self::Closure)
            }
            Term::Closure {
                environment,
                signature,
            } => {
                if environment.is_empty() {
                    self.evaluate_term(signature)
                } else {
                    Some(self == Self::Closure)
                }
            }
            Term::Lift(_) => Some(self == Self::Lifted),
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
}

impl fmt::Display for TypeQualifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Optional => "optional",
            Self::ErrorResult => "error-result",
            Self::Effectful => "effectful",
            Self::Closure => "closure",
            Self::Lifted => "lifted",
        })
    }
}

/// Member slot selector for PTC `HasSlot` predicates (A05).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlotSelector {
    Field(Arc<str>),
    Index(usize),
    Variant(Arc<str>),
}

impl fmt::Display for SlotSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Field(name) => {
                f.write_str("(field ")?;
                crate::display::string(f, name)?;
                f.write_str(")")
            }
            Self::Index(index) => write!(f, "(index {index})"),
            Self::Variant(name) => {
                f.write_str("(variant ")?;
                crate::display::string(f, name)?;
                f.write_str(")")
            }
        }
    }
}

/// Matching domain for PTC `Matches` predicates (A07).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MatchDomain {
    Type,
    Value,
}

impl fmt::Display for MatchDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Type => "type",
            Self::Value => "value",
        })
    }
}

/// Structural pattern for PTC `Matches` predicates (A07).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MatchPattern {
    Wild,
    Exact(Term),
    Head(DeclarationId),
    Tuple(Vec<MatchPattern>),
    Or(Vec<MatchPattern>),
}

impl MatchPattern {
    pub(crate) fn try_map_types<E>(
        &self,
        transform: &mut impl FnMut(&Term) -> Result<Term, E>,
    ) -> Result<Self, E> {
        Ok(match self {
            Self::Wild => Self::Wild,
            Self::Exact(term) => Self::Exact(transform(term)?),
            Self::Head(declaration) => Self::Head(*declaration),
            Self::Tuple(elements) => Self::Tuple(
                elements
                    .iter()
                    .map(|elem| elem.try_map_types(transform))
                    .collect::<Result<_, _>>()?,
            ),
            Self::Or(alternatives) => Self::Or(
                alternatives
                    .iter()
                    .map(|alt| alt.try_map_types(transform))
                    .collect::<Result<_, _>>()?,
            ),
        })
    }

    pub(crate) fn collect_terms<'a>(&'a self, out: &mut Vec<&'a Term>) {
        let mut stack = vec![self];
        while let Some(pattern) = stack.pop() {
            match pattern {
                Self::Wild | Self::Head(_) => {}
                Self::Exact(term) => out.push(term),
                Self::Tuple(items) | Self::Or(items) => stack.extend(items),
            }
        }
    }
}

impl fmt::Display for MatchPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wild => f.write_str("(wild)"),
            Self::Exact(term) => write!(f, "(exact {term})"),
            Self::Head(declaration) => write!(f, "(head {declaration})"),
            Self::Tuple(elements) => {
                f.write_str("(tuple")?;
                for element in elements {
                    write!(f, " {element}")?;
                }
                f.write_str(")")
            }
            Self::Or(alternatives) => {
                f.write_str("(or")?;
                for alt in alternatives {
                    write!(f, " {alt}")?;
                }
                f.write_str(")")
            }
        }
    }
}

/// Partial-information compatibility domain for PTC `Compatible` predicates (A08).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CompatibilityDomain {
    Type,
    Value,
}

impl fmt::Display for CompatibilityDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Type => "type",
            Self::Value => "value",
        })
    }
}

/// Row axis for PTC row predicates (`RowContains`, `RowSubset`, `RowDisjoint`, A16–A18).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RowKind {
    Error,
    Effect,
}

impl fmt::Display for RowKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Error => "error",
            Self::Effect => "effect",
        })
    }
}

/// Row element label for PTC `RowContains` predicates (A16).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RowLabel {
    Error(Term),
    Effect(crate::effects::Operation),
}

impl fmt::Display for RowLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error(ty) => ty.fmt(f),
            Self::Effect(op) => op.fmt(f),
        }
    }
}

impl RowLabel {
    pub fn try_map_types<E>(
        &self,
        transform: &mut impl FnMut(&Term) -> Result<Term, E>,
    ) -> Result<Self, E> {
        Ok(match self {
            Self::Error(ty) => Self::Error(transform(ty)?),
            Self::Effect(op) => Self::Effect(crate::effects::Operation {
                declaration: op.declaration,
                arguments: op
                    .arguments
                    .iter()
                    .map(&mut *transform)
                    .collect::<Result<_, _>>()?,
            }),
        })
    }

    pub fn collect_terms<'a>(&'a self, out: &mut Vec<&'a Term>) {
        match self {
            Self::Error(ty) => out.push(ty),
            Self::Effect(op) => out.extend(&op.arguments),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Primitive;
    use std::collections::HashSet;

    #[test]
    fn ptc_types_format_as_sexprs_and_hash() {
        assert_eq!(Universe::Comptime.to_string(), "comptime");
        assert_eq!(Universe::Runtime.to_string(), "runtime");
        assert_eq!(Universe::TypeLevel.to_string(), "type-level");

        assert_eq!(TypeQualifier::Optional.to_string(), "optional");
        assert_eq!(TypeQualifier::ErrorResult.to_string(), "error-result");
        assert_eq!(TypeQualifier::Effectful.to_string(), "effectful");
        assert_eq!(TypeQualifier::Closure.to_string(), "closure");
        assert_eq!(TypeQualifier::Lifted.to_string(), "lifted");

        assert_eq!(
            SlotSelector::Field(Arc::from("x\"y")).to_string(),
            "(field \"x\\\"y\")"
        );
        assert_eq!(SlotSelector::Index(2).to_string(), "(index 2)");
        assert_eq!(
            SlotSelector::Variant(Arc::from("Some\nTag")).to_string(),
            "(variant \"Some\\nTag\")"
        );

        assert_eq!(MatchDomain::Type.to_string(), "type");
        assert_eq!(MatchDomain::Value.to_string(), "value");
        assert_eq!(CompatibilityDomain::Type.to_string(), "type");
        assert_eq!(CompatibilityDomain::Value.to_string(), "value");

        let pat = MatchPattern::Or(vec![
            MatchPattern::Wild,
            MatchPattern::Head(DeclarationId {
                package: 1,
                local: 4,
            }),
            MatchPattern::Tuple(vec![
                MatchPattern::Exact(Term::Primitive(Primitive::U32)),
                MatchPattern::Wild,
            ]),
        ]);
        assert_eq!(
            pat.to_string(),
            "(or (wild) (head (declaration (package 1) (local 4))) (tuple (exact (primitive u32)) (wild)))"
        );

        let mut set = HashSet::new();
        assert!(set.insert(pat.clone()));
        assert!(!set.insert(pat));
    }

    #[test]
    fn new_type_predicates_format_substitute_and_track_rigids() {
        use crate::Sort;
        use crate::program::TypePredicate;

        let t_id = DeclarationId {
            package: 2,
            local: 10,
        };
        let u_id = DeclarationId {
            package: 2,
            local: 11,
        };
        let pred_id = DeclarationId {
            package: 2,
            local: 12,
        };
        let head_id = DeclarationId {
            package: 2,
            local: 13,
        };
        let t = Term::Rigid {
            declaration: t_id,
            sort: Sort::Type,
        };
        let u = Term::Rigid {
            declaration: u_id,
            sort: Sort::Type,
        };
        let u32_ty = Term::Primitive(Primitive::U32);
        let bool_ty = Term::Primitive(Primitive::Bool);

        let preds = vec![
            (
                TypePredicate::InUniverse(t.clone(), Universe::Comptime),
                "(in-universe (rigid (id (declaration (package 2) (local 10))) (sort type)) comptime)",
            ),
            (
                TypePredicate::Qualified(t.clone(), TypeQualifier::ErrorResult),
                "(qualified (rigid (id (declaration (package 2) (local 10))) (sort type)) error-result)",
            ),
            (
                TypePredicate::HasSlot {
                    subject: t.clone(),
                    slot: SlotSelector::Field(Arc::from("len")),
                },
                "(has-slot (rigid (id (declaration (package 2) (local 10))) (sort type)) (field \"len\"))",
            ),
            (
                TypePredicate::Matches {
                    domain: MatchDomain::Type,
                    subject: t.clone(),
                    pattern: MatchPattern::Tuple(vec![
                        MatchPattern::Head(head_id),
                        MatchPattern::Exact(u.clone()),
                    ]),
                },
                "(matches type (rigid (id (declaration (package 2) (local 10))) (sort type)) (tuple (head (declaration (package 2) (local 13))) (exact (rigid (id (declaration (package 2) (local 11))) (sort type)))))",
            ),
            (
                TypePredicate::Compatible {
                    domain: CompatibilityDomain::Value,
                    left: t.clone(),
                    right: u.clone(),
                },
                "(compatible value (rigid (id (declaration (package 2) (local 10))) (sort type)) (rigid (id (declaration (package 2) (local 11))) (sort type)))",
            ),
            (
                TypePredicate::Subtype {
                    sub: t.clone(),
                    sup: u.clone(),
                },
                "(subtype (rigid (id (declaration (package 2) (local 10))) (sort type)) (rigid (id (declaration (package 2) (local 11))) (sort type)))",
            ),
            (
                TypePredicate::BvUnsignedLe {
                    left: t.clone(),
                    right: u.clone(),
                    width: 8,
                },
                "(bv-unsigned-le 8 (rigid (id (declaration (package 2) (local 10))) (sort type)) (rigid (id (declaration (package 2) (local 11))) (sort type)))",
            ),
            (
                TypePredicate::BvSignedLe {
                    left: t.clone(),
                    right: u.clone(),
                    width: 16,
                },
                "(bv-signed-le 16 (rigid (id (declaration (package 2) (local 10))) (sort type)) (rigid (id (declaration (package 2) (local 11))) (sort type)))",
            ),
            (
                TypePredicate::PredicateCall {
                    definition: pred_id,
                    arguments: vec![t.clone(), u.clone()],
                },
                "(predicate-call (declaration (package 2) (local 12)) (rigid (id (declaration (package 2) (local 10))) (sort type)) (rigid (id (declaration (package 2) (local 11))) (sort type)))",
            ),
        ];

        for (pred, expected) in &preds {
            assert_eq!(pred.to_string(), *expected);
            assert_eq!(pred.trivial_truth(), None);
            assert!(pred.mentions_rigid(t_id));

            let inst = pred
                .instantiate_rigids(&[t_id, u_id], &[u32_ty.clone(), bool_ty.clone()])
                .unwrap();
            assert!(!inst.mentions_rigid(t_id));
            assert!(!inst.mentions_rigid(u_id));

            let mut fuel = 10_000;
            crate::copy_budget::charge_predicate_substitution(pred, &[], &[], &mut fuel).unwrap();
            assert!(fuel < 10_000);
        }

        // Verify rigid inside MatchPattern::Exact is detected and substituted.
        let match_pred = &preds[3].0;
        assert!(match_pred.mentions_rigid(u_id));
        let inst_match = match_pred
            .instantiate_rigids(&[t_id, u_id], &[u32_ty.clone(), bool_ty.clone()])
            .unwrap();
        assert_eq!(
            inst_match,
            TypePredicate::Matches {
                domain: MatchDomain::Type,
                subject: u32_ty,
                pattern: MatchPattern::Tuple(vec![
                    MatchPattern::Head(head_id),
                    MatchPattern::Exact(bool_ty),
                ]),
            }
        );
    }

    #[test]
    fn publish_local_def_display_visit_budget_rewrite_and_contract_rejection() {
        use crate::program::{Expr, ExprKind, LocalId, Rewriter, SourceRange};
        use std::collections::BTreeMap;

        let template = DeclarationId {
            package: 3,
            local: 42,
        };
        let cap_slot = LocalId {
            owner: 42,
            index: 0,
        };
        let outer_local = LocalId { owner: 1, index: 2 };
        let mut expr = Expr {
            source: SourceRange { start: 10, end: 20 },
            ty: Term::Primitive(Primitive::Type),
            kind: ExprKind::PublishLocalDef {
                template,
                captures: vec![(
                    cap_slot,
                    Expr {
                        source: SourceRange { start: 12, end: 15 },
                        ty: Term::Primitive(Primitive::U32),
                        kind: ExprKind::Local(outer_local),
                    },
                )],
            },
        };

        assert_eq!(
            expr.to_string(),
            "(expr (type (primitive Type)) (source 10 20) (publish-local-def (declaration (package 3) (local 42)) (captures ((local 42 0) (expr (type (primitive u32)) (source 12 15) (local 1 2))))))"
        );

        let mut visited_locals = Vec::new();
        crate::visit::expression(&expr, &mut 1_000, |node, _| {
            if let ExprKind::Local(id) = node.kind {
                visited_locals.push(id);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(visited_locals, vec![outer_local]);

        let mut mut_visited = 0usize;
        crate::visit::expression_mut(&mut expr, &mut 1_000, |node, _| {
            if matches!(node.kind, ExprKind::Local(_)) {
                mut_visited += 1;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(mut_visited, 1);

        let mut steps = 1_000;
        crate::copy_budget::charge_expression(&expr, &mut steps).unwrap();
        assert!(steps < 1_000);

        assert!(!crate::program::checkable_predicate(&expr, &mut 1_000).unwrap());
        assert!(crate::contracts::remap_predicate(&mut expr.clone(), &BTreeMap::new()).is_err());

        struct SwapType;
        impl Rewriter for SwapType {
            type Error = ();
            fn ty(&mut self, ty: &mut Term) -> Result<(), ()> {
                if *ty == Term::Primitive(Primitive::U32) {
                    *ty = Term::Primitive(Primitive::U64);
                }
                Ok(())
            }
        }
        expr.rewrite_with(&mut SwapType).unwrap();
        let ExprKind::PublishLocalDef { captures, .. } = &expr.kind else {
            unreachable!()
        };
        assert_eq!(captures[0].1.ty, Term::Primitive(Primitive::U64));
    }
}
