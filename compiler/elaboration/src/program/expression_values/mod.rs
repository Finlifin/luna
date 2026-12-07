//! Small expression dispatcher. Category frames are entered only after special
//! contextual/type-value handling returns, keeping unrelated recursive paths off
//! one another's native stack. Phase and expected-type checks retain their order.
use super::*;

mod aggregates;
mod bindings;
mod literals;
mod places;
mod propagation;
mod special;
mod statements;
mod views;

impl Checker<'_, '_> {
    #[inline(never)]
    pub(super) fn expr_context_inner(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        stacker::maybe_grow(512 * 1024, 4 * 1024 * 1024, || {
            self.expr_context_dispatch(expr, expected, partial)
        })
    }

    #[inline(never)]
    fn expr_context_dispatch(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        if let Some(value) = self.special_value_expression(expr, expected, partial)? {
            return Ok(value);
        }
        match &expr.kind {
            H::UnresolvedIdent(name) => Err(error(
                expr.span,
                format!(
                    "unresolved expression name `{name}`; check lexical imports and package dependencies"
                ),
            )),
            H::LiteralConversion { .. } | H::Lit(_) | H::Null | H::Unit => {
                self.literals_value_expression(expr, expected, partial)
            }
            H::ErrorNew(_) | H::ErrorPropagate(_) | H::OptionPropagate(_) => {
                self.propagation_value_expression(expr, expected, partial)
            }
            H::ContextualExprType(..) | H::ContextualPatternType(..) => {
                let ty = self.form_type_identity(expr)?;
                if let Some(expected) = expected {
                    self.require(&p(P::Type), expected, expr.span)?;
                }
                Ok(n::Expr {
                    ty: p(P::Type),
                    source: source(expr.span),
                    kind: K::TypeValue(ty),
                })
            }
            H::HandlerApplication(value, handler) => {
                self.handler_application(expr, value, handler, expected, partial)
            }
            H::SelfValue
            | H::TacticArgument(_)
            | H::PostLambdaBody(_)
            | H::TacticParameter(_)
            | H::ResolvedLocal(..)
            | H::ResolvedFnParam(..)
            | H::NFApplication(..)
            | H::ResolvedDef { .. }
            | H::Closure(..)
            | H::Item(_) => self.bindings_value_expression(expr, expected, partial),
            H::Ref(_) | H::Deref(_) | H::AssignOp(..) | H::Assign(..) => {
                self.places_value_expression(expr, expected, partial)
            }
            H::Semi(_)
            | H::For { .. }
            | H::Loop(_)
            | H::BreakTo(_)
            | H::ContinueTo(_)
            | H::Break(_)
            | H::Continue(_)
            | H::Let(_)
            | H::Defer(_)
            | H::Assumes(_)
            | H::Asserts(_)
            | H::Invariant(_)
            | H::Decreases(_)
            | H::Return(_) => self.control_value_expression(expr, expected, partial),
            H::CollectedProperties(_)
            | H::Object(_)
            | H::Tuple(_)
            | H::Range { .. }
            | H::InlineControl(_) => self.aggregates_value_expression(expr, expected, partial),
            H::Index(..)
            | H::Cast(..)
            | H::DynCast(..)
            | H::MultiDeref(_)
            | H::TakeOld(_)
            | H::TakeCell(_)
            | H::TakeRefCell { .. }
            | H::TakeTupleEnumerate(_)
            | H::TakeTupleIndexed(_)
            | H::TakeIntrinsic(_)
            | H::TakeTagName(_)
            | H::TakeAttribute(_)
            | H::TakeBitVec(_) => self.views_value_expression(expr, expected, partial),
            _ => {
                return Err(error(
                    expr.span,
                    "expression elaboration requires a protocol or construct not yet implemented",
                ));
            }
        }
    }

    pub(in crate::program) fn finish_value_expression(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        ty: Term,
        kind: K,
    ) -> Result<n::Expr, Error> {
        if let Some(expected) = expected {
            self.require_expression(&ty, expected, expr.span)?;
        }
        Ok(n::Expr {
            ty,
            source: source(expr.span),
            kind,
        })
    }
}
