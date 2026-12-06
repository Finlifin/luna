//! Specification-layer memory views, memory effects, conditional `outcomes`
//! contracts, return reachability targets, and visibility contract boundaries.
//!
//! These types belong strictly to the program verification layer (never PTC
//! type atoms or runtime storage layouts).
use super::{Expr, SourceRange};
use crate::display::string;
use crate::types::ParameterSubstitution;
use crate::{Term, TypeError};
use std::fmt;

/// Named abstract memory root regions (`.constant`, `.heap`, `.local`,
/// `.global`, `.tls`, `.external`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MemoryRootKind {
    Constant,
    Heap,
    Local,
    Global,
    Tls,
    External,
}

impl MemoryRootKind {
    pub fn from_symbol_name(name: &str) -> Option<Self> {
        match name {
            "constant" => Some(Self::Constant),
            "heap" => Some(Self::Heap),
            "local" => Some(Self::Local),
            "global" => Some(Self::Global),
            "tls" => Some(Self::Tls),
            "external" => Some(Self::External),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Constant => "constant",
            Self::Heap => "heap",
            Self::Local => "local",
            Self::Global => "global",
            Self::Tls => "tls",
            Self::External => "external",
        }
    }
}

impl fmt::Display for MemoryRootKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The six orthogonal atomic memory effects plus the empty effect identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AtomicMemoryEffectKind {
    Read,
    Write,
    Kill,
    Move,
    Connect,
    System,
    Empty,
}

impl AtomicMemoryEffectKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Kill => "kill",
            Self::Move => "move",
            Self::Connect => "connect",
            Self::System => "system",
            Self::Empty => "empty",
        }
    }
}

impl fmt::Display for AtomicMemoryEffectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One conditional branch of a function or method `outcomes` contract,
/// evaluated in source order against the entry snapshot σ₀.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct OutcomeCase {
    pub label: Option<String>,
    /// `None` represents the `else` complement of preceding case conditions.
    pub condition: Option<Expr>,
    pub effect: Expr,
    pub source: SourceRange,
}

impl OutcomeCase {
    pub(crate) fn with_parameter_substitution(
        &self,
        substitution: &ParameterSubstitution<'_, '_>,
    ) -> Result<Self, TypeError> {
        Ok(Self {
            label: self.label.clone(),
            condition: self
                .condition
                .as_ref()
                .map(|c| c.with_parameter_substitution(substitution))
                .transpose()?,
            effect: self.effect.with_parameter_substitution(substitution)?,
            source: self.source,
        })
    }

    pub fn rewrite_types(
        &mut self,
        transform: &mut impl FnMut(&Term) -> Result<Term, TypeError>,
    ) -> Result<(), TypeError> {
        if let Some(condition) = &mut self.condition {
            condition.rewrite_types(transform)?;
        }
        self.effect.rewrite_types(transform)
    }

    pub fn instantiate_expression(
        &self,
        instantiate: &mut impl FnMut(
            &Expr,
            &mut usize,
        ) -> Result<Expr, crate::ExpressionInstantiationError>,
        fuel: &mut usize,
    ) -> Result<Self, crate::type_computations::Error> {
        use crate::type_computations::Error;
        let condition = self
            .condition
            .as_ref()
            .map(|c| instantiate(c, fuel).map_err(Error::from))
            .transpose()?;
        let effect = instantiate(&self.effect, fuel).map_err(Error::from)?;
        Ok(Self {
            label: self.label.clone(),
            condition,
            effect,
            source: self.source,
        })
    }
}

impl fmt::Display for OutcomeCase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(outcome-case")?;
        if let Some(label) = &self.label {
            f.write_str(" (label ")?;
            string(f, label)?;
            f.write_str(")")?;
        }
        match &self.condition {
            Some(cond) => write!(f, " (condition {cond})")?,
            None => f.write_str(" (else)")?,
        }
        write!(f, " (effect {}) (source {}))", self.effect, self.source)
    }
}

/// Checked `outcomes` clause on a function or trait method contract.
#[derive(Clone, Debug, PartialEq, Hash)]
pub enum OutcomeContract {
    Unconditional {
        effect: Expr,
        source: SourceRange,
    },
    Conditional {
        cases: Vec<OutcomeCase>,
        source: SourceRange,
    },
}

impl OutcomeContract {
    pub fn source(&self) -> SourceRange {
        match self {
            Self::Unconditional { source, .. } | Self::Conditional { source, .. } => *source,
        }
    }

    pub(crate) fn with_parameter_substitution(
        &self,
        substitution: &ParameterSubstitution<'_, '_>,
    ) -> Result<Self, TypeError> {
        match self {
            Self::Unconditional { effect, source } => Ok(Self::Unconditional {
                effect: effect.with_parameter_substitution(substitution)?,
                source: *source,
            }),
            Self::Conditional { cases, source } => Ok(Self::Conditional {
                cases: cases
                    .iter()
                    .map(|c| c.with_parameter_substitution(substitution))
                    .collect::<Result<_, _>>()?,
                source: *source,
            }),
        }
    }

    pub fn rewrite_types(
        &mut self,
        transform: &mut impl FnMut(&Term) -> Result<Term, TypeError>,
    ) -> Result<(), TypeError> {
        match self {
            Self::Unconditional { effect, .. } => effect.rewrite_types(transform),
            Self::Conditional { cases, .. } => {
                for case in cases {
                    case.rewrite_types(transform)?;
                }
                Ok(())
            }
        }
    }

    pub fn instantiate_expression(
        &self,
        instantiate: &mut impl FnMut(
            &Expr,
            &mut usize,
        ) -> Result<Expr, crate::ExpressionInstantiationError>,
        fuel: &mut usize,
    ) -> Result<Self, crate::type_computations::Error> {
        use crate::type_computations::Error;
        match self {
            Self::Unconditional { effect, source } => Ok(Self::Unconditional {
                effect: instantiate(effect, fuel).map_err(Error::from)?,
                source: *source,
            }),
            Self::Conditional { cases, source } => Ok(Self::Conditional {
                cases: cases
                    .iter()
                    .map(|c| c.instantiate_expression(instantiate, fuel))
                    .collect::<Result<_, _>>()?,
                source: *source,
            }),
        }
    }

    pub fn expressions(&self) -> Vec<&Expr> {
        match self {
            Self::Unconditional { effect, .. } => vec![effect],
            Self::Conditional { cases, .. } => {
                let mut out = Vec::with_capacity(cases.len() * 2);
                for case in cases {
                    if let Some(cond) = &case.condition {
                        out.push(cond);
                    }
                    out.push(&case.effect);
                }
                out
            }
        }
    }

    pub fn expressions_mut(&mut self) -> Vec<&mut Expr> {
        match self {
            Self::Unconditional { effect, .. } => vec![effect],
            Self::Conditional { cases, .. } => {
                let mut out = Vec::with_capacity(cases.len() * 2);
                for case in cases {
                    if let Some(cond) = &mut case.condition {
                        out.push(cond);
                    }
                    out.push(&mut case.effect);
                }
                out
            }
        }
    }
}

impl fmt::Display for OutcomeContract {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unconditional { effect, source } => {
                write!(f, "(outcomes (effect {effect}) (source {source}))")
            }
            Self::Conditional { cases, source } => {
                f.write_str("(outcomes (cases")?;
                for case in cases {
                    write!(f, " {case}")?;
                }
                write!(f, ") (source {source}))")
            }
        }
    }
}

/// One reachability dependency target (`&r T`) attached to a return value.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct ReachabilityTarget {
    pub view: Expr,
    pub source: SourceRange,
}

impl ReachabilityTarget {
    pub(crate) fn with_parameter_substitution(
        &self,
        substitution: &ParameterSubstitution<'_, '_>,
    ) -> Result<Self, TypeError> {
        Ok(Self {
            view: self.view.with_parameter_substitution(substitution)?,
            source: self.source,
        })
    }

    pub fn rewrite_types(
        &mut self,
        transform: &mut impl FnMut(&Term) -> Result<Term, TypeError>,
    ) -> Result<(), TypeError> {
        self.view.rewrite_types(transform)
    }

    pub fn instantiate_expression(
        &self,
        instantiate: &mut impl FnMut(
            &Expr,
            &mut usize,
        ) -> Result<Expr, crate::ExpressionInstantiationError>,
        fuel: &mut usize,
    ) -> Result<Self, crate::type_computations::Error> {
        Ok(Self {
            view: instantiate(&self.view, fuel).map_err(crate::type_computations::Error::from)?,
            source: self.source,
        })
    }
}

impl fmt::Display for ReachabilityTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(reachability-target (view {}) (source {}))",
            self.view, self.source
        )
    }
}

/// Visibility boundary controlling whether body-based effect & reachability
/// inference is permitted (`Private`) or strictly forbidden in favor of the
/// declared signature contract (`Public`, `CaseDef`, `TraitMethod`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContractBoundary {
    #[default]
    Private,
    Public,
    CaseDef,
    TraitMethod,
}

impl ContractBoundary {
    pub const fn is_interface_boundary(self) -> bool {
        !matches!(self, Self::Private)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Public => "public",
            Self::CaseDef => "case-def",
            Self::TraitMethod => "trait-method",
        }
    }
}

impl fmt::Display for ContractBoundary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
