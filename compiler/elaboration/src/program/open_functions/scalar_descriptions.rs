//! Scalar description rules share the ordinary checker without retaining the
//! large call/control dispatcher frame at every operand nesting level.
use super::*;

impl Checker<'_, '_> {
    #[inline(never)]
    pub(super) fn describe_open_scalar(
        &mut self,
        expr: &Expr<'_>,
        locals: &mut BTreeMap<n::LocalId, D>,
        returns: Option<&D>,
        expected: Option<&D>,
        depth: usize,
    ) -> Result<D, Error> {
        stacker::maybe_grow(512 * 1024, 4 * 1024 * 1024, || {
            self.describe_open_scalar_step(expr, locals, returns, expected, depth)
        })
    }

    #[inline(never)]
    fn describe_open_scalar_step(
        &mut self,
        expr: &Expr<'_>,
        locals: &mut BTreeMap<n::LocalId, D>,
        returns: Option<&D>,
        expected: Option<&D>,
        depth: usize,
    ) -> Result<D, Error> {
        let result = match &expr.kind {
            H::Unary(UnOp::Not | UnOp::Neg, operand)
                if !is_numeric_literal(operand)
                    && !matches!(
                        expr.kind,
                        H::Unary(UnOp::Neg, _)
                            if self
                                .atomic_negative_signed_literal(operand, None, expr.span)?
                                .is_some()
                    ) =>
            {
                self.describe_open_unary(expr, locals, returns, expected, depth)?
            }
            H::Binary(BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem, _, _) => {
                self.describe_arithmetic(expr, locals, returns, expected, depth)?
            }
            H::Binary(
                op @ (BinOp::Eq
                | BinOp::Ne
                | BinOp::Lt
                | BinOp::Le
                | BinOp::Gt
                | BinOp::Ge
                | BinOp::Concat),
                left,
                right,
            ) if !self.open_condition_has_type_evidence(expr, 0)
                && !(is_numeric_literal(left) && is_numeric_literal(right)) =>
            {
                // Keep numeric literals in the probe so peer inference, exact
                // range checks and signed literal formation remain unchanged.
                if is_numeric_literal(left) {
                    let description =
                        self.describe_open_expression(right, locals, returns, None, depth + 1)?;
                    let D::Known(ty) = description else {
                        return Err(error(
                            right.span,
                            "binary operation requires established operand types",
                        ));
                    };
                    self.with_open_operand(ty, right.span, |this, right| {
                        let probe = Expr {
                            hir_id: expr.hir_id,
                            span: expr.span,
                            kind: H::Binary(*op, left, right),
                        };
                        this.describe_known_region(&probe, expected)
                    })?
                } else {
                    let description =
                        self.describe_open_expression(left, locals, returns, None, depth + 1)?;
                    let D::Known(left_type) = description else {
                        return Err(error(
                            left.span,
                            "binary operation requires established operand types",
                        ));
                    };
                    if left_type == p(P::Type) {
                        return self.describe_known_region(expr, expected);
                    }
                    if is_numeric_literal(right) {
                        self.with_open_operand(left_type, left.span, |this, left| {
                            let probe = Expr {
                                hir_id: expr.hir_id,
                                span: expr.span,
                                kind: H::Binary(*op, left, right),
                            };
                            this.describe_known_region(&probe, expected)
                        })?
                    } else {
                        let context = (*op != BinOp::Concat && !is_never(&left_type))
                            .then(|| D::Known(left_type.clone()));
                        let description = self.with_open_reachability(
                            !is_never(&left_type),
                            right.span,
                            |this| {
                                this.describe_open_expression(
                                    right,
                                    locals,
                                    returns,
                                    context.as_ref(),
                                    depth + 1,
                                )
                            },
                        )?;
                        let D::Known(right_type) = description else {
                            return Err(error(
                                right.span,
                                "binary operation requires established operand types",
                            ));
                        };
                        self.with_open_operand(left_type, left.span, |this, left| {
                            this.with_open_operand(right_type, right.span, |this, right| {
                                let probe = Expr {
                                    hir_id: expr.hir_id,
                                    span: expr.span,
                                    kind: H::Binary(*op, left, right),
                                };
                                this.describe_known_region(&probe, expected)
                            })
                        })?
                    }
                }
            }
            H::Binary(op @ (BinOp::And | BinOp::Or | BinOp::Implies), left, right) => {
                let left_description = if *op == BinOp::Implies {
                    match self.describe_open_expression(left, locals, returns, None, depth + 1) {
                        Ok(desc) => desc,
                        Err(err) => {
                            if expected == Some(&D::Known(p(P::Bool))) {
                                self.describe_open_expression(
                                    left,
                                    locals,
                                    returns,
                                    expected,
                                    depth + 1,
                                )?
                            } else {
                                return Err(err);
                            }
                        }
                    }
                } else {
                    self.describe_open_expression(left, locals, returns, expected, depth + 1)?
                };
                let D::Known(left_type) = left_description else {
                    return Err(error(
                        left.span,
                        "logical operator requires established operand types",
                    ));
                };
                let shape = self.structural_type(&left_type, left.span)?;
                if *op == BinOp::Implies && shape != p(P::Bool) && !is_never(&shape) {
                    let protocol = self.selected_implies_protocol(&left_type, expr.span)?;
                    let context = self
                        .protocol_argument_context(&left_type, protocol, expr.span)?
                        .map(D::Known);
                    let description = self.with_open_reachability(true, right.span, |this| {
                        this.describe_open_expression(
                            right,
                            locals,
                            returns,
                            context.as_ref(),
                            depth + 1,
                        )
                    })?;
                    let D::Known(right_type) = description else {
                        return Err(error(
                            right.span,
                            "implication requires established operand types",
                        ));
                    };
                    self.with_open_operand(left_type, left.span, |this, left| {
                        this.with_open_operand(right_type, right.span, |this, right| {
                            let probe = Expr {
                                hir_id: expr.hir_id,
                                span: expr.span,
                                kind: H::Binary(*op, left, right),
                            };
                            this.describe_known_region(&probe, expected)
                        })
                    })?
                } else {
                    if !matches!(shape, Term::Primitive(P::Bool | P::BitVec(_) | P::Never)) {
                        return Err(error(
                            expr.span,
                            "and/or require bool or equal-width BitVec operands",
                        ));
                    }
                    let choice = control::source_boolean(left, &mut self.required_steps, 0);
                    self.required_steps = self
                        .required_steps
                        .checked_sub(self.open_loop_transfers.len() as u64)
                        .ok_or_else(|| {
                            error(expr.span, "loop completion description budget exhausted")
                        })?;
                    let left_transfers = self.open_loop_transfers.clone();
                    let right_type = if is_never(&shape) {
                        p(P::Bool)
                    } else {
                        shape.clone()
                    };
                    let mut check = |this: &mut Self| {
                        this.describe_open_expression(
                            right,
                            locals,
                            returns,
                            Some(&D::Known(right_type.clone())),
                            depth + 1,
                        )
                    };
                    let right_description =
                        if shape == p(P::Bool) && self.open_condition_has_type_evidence(left, 0) {
                            let positive = matches!(op, BinOp::And | BinOp::Implies);
                            let scope = if self.in_staged_input {
                                let fact = self.staged_condition_fact(left, positive, 0)?;
                                self.enter_condition_fact(fact)
                            } else {
                                let predicate = self.expr(left, Some(&p(P::Bool)))?;
                                self.enter_source_type_condition(
                                    Some(left),
                                    &predicate,
                                    positive,
                                    right.span,
                                )?
                            };
                            let result = check(self);
                            scope.leave(self);
                            result?
                        } else {
                            check(self)?
                        };
                    let D::Known(right_description) = right_description else {
                        return Err(error(
                            right.span,
                            "logical operator requires established operand types",
                        ));
                    };
                    let short_choice = !matches!(op, BinOp::And | BinOp::Implies);
                    if is_never(&shape) || (shape == p(P::Bool) && choice == Some(short_choice)) {
                        self.open_loop_transfers = left_transfers;
                    }
                    let guaranteed_right = matches!(shape, Term::Primitive(P::BitVec(_)))
                        || choice == Some(matches!(op, BinOp::And | BinOp::Implies));
                    D::Known(
                        if is_never(&shape) || (guaranteed_right && is_never(&right_description)) {
                            p(P::Never)
                        } else {
                            shape
                        },
                    )
                }
            }
            _ => self.describe_known_region(expr, expected)?,
        };
        self.require_description(&result, expected, expr.span)?;
        Ok(result)
    }

    // Keep the literal itself for exact formation and range checking. Other
    // operands contribute their checked domain and control transfers. Their
    // producers remain in source order for instance elaboration.
    #[inline(never)]
    fn describe_arithmetic(
        &mut self,
        expr: &Expr<'_>,
        locals: &mut BTreeMap<n::LocalId, D>,
        returns: Option<&D>,
        expected: Option<&D>,
        depth: usize,
    ) -> Result<D, Error> {
        stacker::maybe_grow(512 * 1024, 4 * 1024 * 1024, || {
            self.describe_arithmetic_step(expr, locals, returns, expected, depth)
        })
    }

    #[inline(never)]
    fn describe_arithmetic_step(
        &mut self,
        expr: &Expr<'_>,
        locals: &mut BTreeMap<n::LocalId, D>,
        returns: Option<&D>,
        expected: Option<&D>,
        depth: usize,
    ) -> Result<D, Error> {
        let expected = match expected {
            Some(D::Known(ty)) => Some(ty),
            _ => None,
        };
        let mut produce = |checker: &mut Self, hint: Option<&Term>| {
            checker.arithmetic_witness(expr, locals, returns, hint, depth)
        };
        let value = match expected {
            Some(target) if !matches!(target, Term::Primitive(_)) => {
                self.check_delivery_with(expr, target, |checker, hint, _| produce(checker, hint))?
            }
            _ => produce(self, expected)?,
        };
        Ok(D::Known(value.ty))
    }

    #[inline(never)]
    fn arithmetic_witness(
        &mut self,
        expr: &Expr<'_>,
        locals: &mut BTreeMap<n::LocalId, D>,
        returns: Option<&D>,
        expected: Option<&Term>,
        depth: usize,
    ) -> Result<n::Expr, Error> {
        stacker::maybe_grow(512 * 1024, 4 * 1024 * 1024, || {
            self.arithmetic_witness_step(expr, locals, returns, expected, depth)
        })
    }

    #[inline(never)]
    fn arithmetic_witness_step(
        &mut self,
        expr: &Expr<'_>,
        locals: &mut BTreeMap<n::LocalId, D>,
        returns: Option<&D>,
        expected: Option<&Term>,
        depth: usize,
    ) -> Result<n::Expr, Error> {
        let mut staged = Vec::new();
        let mut transfers = [None, None];
        let mut left_diverges = false;
        let value =
            block_regions::arithmetic::describe(self, expr, expected, |this, input, hint, slot| {
                let hint = hint
                    .map(|ty| this.copy_alias_type(ty, input.span).map(D::Known))
                    .transpose()?;
                if is_numeric_literal(input) {
                    return this.elaborate_known_region(input, hint.as_ref());
                }
                // Peers can be inspected out of order and contextual probes can
                // fail. Publish only the selected operands' reachable transfers.
                this.required_steps = this
                    .required_steps
                    .checked_sub(this.open_loop_transfers.len() as u64)
                    .ok_or_else(|| {
                        error(input.span, "arithmetic loop observation budget exhausted")
                    })?;
                let incoming = this.open_loop_transfers.clone();
                let domain =
                    this.describe_open_expression(input, locals, returns, hint.as_ref(), depth + 1);
                let observed = std::mem::replace(&mut this.open_loop_transfers, incoming);
                let D::Known(ty) = domain? else {
                    return Err(error(
                        input.span,
                        "binary operation requires established operand types",
                    ));
                };
                transfers[slot] = Some(observed);
                if slot == 0 {
                    left_diverges = is_never(&ty);
                }
                if ty == p(P::Type) {
                    // A Type-valued operand can supply a dependent method input.
                    return this.elaborate_known_region(input, hint.as_ref());
                }
                let binding = this.spread_binding(input.span)?;
                if this.in_staged_input {
                    this.locals.insert(binding, ty.clone());
                    this.open_staged_locals.insert(binding);
                    staged.push(binding);
                }
                Ok(n::Expr {
                    source: source(input.span),
                    ty,
                    kind: K::Local(binding),
                })
            })
            .and_then(|value| {
                self.check_open_fragment(&value, expr.span, false)?;
                Ok(value)
            });
        for binding in staged {
            self.locals.remove(&binding);
            self.open_staged_locals.remove(&binding);
        }
        let result = value?;
        for observed in transfers
            .into_iter()
            .take(if left_diverges { 1 } else { 2 })
            .flatten()
        {
            for (target, found) in observed {
                if let Some(outer) = self.open_loop_transfers.get_mut(&target) {
                    outer.include(found);
                }
            }
        }
        Ok(result)
    }
}
