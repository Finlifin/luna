//! HIR clause declarations (where-clauses / type constraints).

use rustc_span::Span;

use crate::Expr;
use crate::common::Ident;
use crate::hir_id::HirId;

#[derive(Debug, Clone, PartialEq)]
pub struct ClauseParam<'hir> {
    pub hir_id: HirId,
    /// Resolver identity used by ResolvedClauseParam references.
    pub definition: Option<symbol::DefId>,
    pub name: Ident,
    pub kind: ClauseParamKind<'hir>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClauseParamKind<'hir> {
    Type(Ident),
    Positional(Ident, &'hir Expr<'hir>),
    Optional(Ident, &'hir Expr<'hir>, &'hir Expr<'hir>),
    Varadic(Ident, &'hir Expr<'hir>),
    TraitBound(Ident, &'hir Expr<'hir>),
    Quote(Box<ClauseParamKind<'hir>>),
}

impl<'hir> ClauseParamKind<'hir> {
    pub fn is_quote(&self) -> bool {
        matches!(self, Self::Quote(_))
    }

    pub fn unquoted(&self) -> &Self {
        let mut cursor = self;
        while let Self::Quote(inner) = cursor {
            cursor = inner;
        }
        cursor
    }
}

/// A where-clause constraint on a definition.
///
/// Analogous to rustc's `WherePredicate`, but also covers Flurry-specific
/// contract clauses (`requires`, `ensures`, `decreases`).
#[derive(Debug, Clone, PartialEq)]
pub struct ClauseConstraint<'hir> {
    pub label: Option<Ident>,
    pub hir_id: HirId,
    pub kind: ClauseConstraintKind<'hir>,
    pub span: Span,
}

/// A conditional arm inside an `outcomes` clause:
/// `case (:label)? (cond | else) => effect`.
#[derive(Debug, Clone, PartialEq)]
pub struct OutcomeCase<'hir> {
    pub label: Option<Ident>,
    /// `None` represents the `else` fallback arm.
    pub condition: Option<&'hir Expr<'hir>>,
    pub effect: &'hir Expr<'hir>,
    pub span: Span,
}

/// Body of an `outcomes` clause: either an unconditional memory effect
/// expression or ordered conditional `case` arms evaluated at the entry snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OutcomeExpr<'hir> {
    Unconditional(&'hir Expr<'hir>),
    Cases(&'hir [OutcomeCase<'hir>]),
}

/// The specific form of a [`ClauseConstraint`].
#[derive(Debug, Clone, PartialEq)]
pub enum ClauseConstraintKind<'hir> {
    /// Pre-condition (assertion that must hold on entry).
    Requires(&'hir Expr<'hir>),
    /// Post-condition (assertion that must hold on exit).
    Ensures(&'hir Expr<'hir>),
    /// Termination metric for recursive functions.
    Decreases(&'hir Expr<'hir>),
    /// Declared memory effect footprint upper bound (`outcomes`).
    Outcome(OutcomeExpr<'hir>),
}

/// Single `from = to` entry in `where use path as { ... }`.
#[derive(Debug, Clone, PartialEq)]
pub struct WhereUseRename {
    pub from: Ident,
    pub to: Ident,
    pub span: Span,
}

/// One fresh host binding introduced by a `where use` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhereUseBinding {
    pub original_name: symbol::Symbol,
    pub final_name: symbol::Symbol,
    pub def_id: symbol::DefId,
    pub is_fixed: bool,
}

/// A `where use path clause_args? renaming?` clause in a host or `template where`.
#[derive(Debug, Clone, PartialEq)]
pub struct WhereUse<'hir> {
    pub hir_id: HirId,
    /// Number of direct `clause_params` preceding this `use` in source order.
    pub param_index: u32,
    /// Number of direct `clause_constraints` preceding this `use` in source order.
    pub constraint_index: u32,
    /// Resolved `template where` definition identity.
    pub target_def: Option<symbol::DefId>,
    /// Source path display string for diagnostics.
    pub path_text: String,
    /// `None` = no angle brackets (`use p`); `Some(&[])` = explicit empty (`use p<>`);
    /// `Some(&[...])` = explicit args (`use p<u8, .U = bool>`).
    pub explicit_args: Option<&'hir [crate::common::Arg<'hir>]>,
    pub renames: &'hir [WhereUseRename],
    pub introduced: &'hir [WhereUseBinding],
    pub span: Span,
}
