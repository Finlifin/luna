//! Control of the comptime construction program. Runtime control inside a
//! quote remains ordinary NIR and never targets these construction loops.
use super::*;

use comptime_interpretor::CodeValue as CodeWitness;

#[derive(Clone, Copy)]
pub(in crate::program::cmtt) enum ResultInterface<'a> {
    Data(&'a Term),
    Expression(
        Option<&'a Interface>,
        Option<&'a crate::calls::InputContext>,
    ),
    Pattern(
        Option<&'a patterns::PatternInterface>,
        Option<&'a Term>,
        Option<&'a crate::calls::InputContext>,
    ),
    Any,
}

pub(in crate::program::cmtt) enum Control {
    Next,
    DataReturn(Option<comptime_interpretor::Value>),
    Break(n::LocalId),
    Continue(n::LocalId),
    Return(Arc<ExpressionCode>),
    PatternReturn(Arc<patterns::PatternCode>),
    AnyReturn(AnyValue),
    Abstract(Flow),
}

#[derive(Default)]
pub(in crate::program::cmtt) struct Flow {
    pub(in crate::program::cmtt) next: bool,
    data_return: bool,
    breaks: BTreeSet<n::LocalId>,
    continues: BTreeSet<n::LocalId>,
    pub(in crate::program::cmtt) returns: Vec<Arc<ExpressionCode>>,
    pub(in crate::program::cmtt) pattern_returns: Vec<Arc<patterns::PatternCode>>,
}

impl Control {
    pub(in crate::program::cmtt) fn flow(self) -> Flow {
        match self {
            Self::DataReturn(_) => Flow {
                data_return: true,
                ..Default::default()
            },
            Self::Next => Flow {
                next: true,
                ..Default::default()
            },
            Self::Break(target) => Flow {
                breaks: BTreeSet::from([target]),
                ..Default::default()
            },
            Self::Continue(target) => Flow {
                continues: BTreeSet::from([target]),
                ..Default::default()
            },
            Self::Return(code) => Flow {
                returns: vec![code],
                ..Default::default()
            },
            Self::PatternReturn(code) => Flow {
                pattern_returns: vec![code],
                ..Default::default()
            },
            Self::AnyReturn(AnyValue::Expression(code)) => Flow {
                returns: vec![code],
                ..Default::default()
            },
            Self::AnyReturn(AnyValue::Pattern(code)) => Flow {
                pattern_returns: vec![code],
                ..Default::default()
            },
            Self::AnyReturn(AnyValue::AbstractAny | AnyValue::Data(..)) => Flow {
                data_return: true,
                ..Default::default()
            },
            Self::Abstract(flow) => flow,
        }
    }
}

impl Flow {
    pub(in crate::program::cmtt) fn has_transfer(&self) -> bool {
        !self.breaks.is_empty() || !self.continues.is_empty()
    }
}

impl fmt::Display for Flow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(generator-flow (next {}) (breaks", self.next)?;
        for target in &self.breaks {
            write!(f, " {target}")?;
        }
        f.write_str(") (continues")?;
        for target in &self.continues {
            write!(f, " {target}")?;
        }
        f.write_str(") (returns")?;
        for code in &self.returns {
            write!(f, " {code}")?;
        }
        for code in &self.pattern_returns {
            write!(f, " (pattern {code})")?;
        }
        write!(f, ") (data-return {}))", self.data_return)
    }
}

fn known_boolean(value: &n::Expr, depth: usize) -> Option<bool> {
    if depth >= 64 {
        return None;
    }
    match &value.kind {
        K::Literal(n::Literal::Bool(value)) => Some(*value),
        K::Not(value) => Some(!known_boolean(value, depth + 1)?),
        K::And(left, right) => {
            Some(known_boolean(left, depth + 1)? && known_boolean(right, depth + 1)?)
        }
        K::Or(left, right) => {
            Some(known_boolean(left, depth + 1)? || known_boolean(right, depth + 1)?)
        }
        _ => None,
    }
}

// Definition-side flow evidence only: inspect literals without invoking
// endpoints, callbacks, or abstract parameter values.
fn known_integer_literal(
    value: &n::Expr,
    budget: &mut comptime_runtime::Budget,
    depth: usize,
) -> Result<Option<comptime_runtime::Integer>, comptime_runtime::Error> {
    budget.consume(1)?;
    if depth >= 64 {
        return Ok(None);
    }
    Ok(match &value.kind {
        K::Literal(n::Literal::Integer(text)) => {
            let (negative, digits) = text
                .strip_prefix('-')
                .map_or((false, text.as_str()), |digits| (true, digits));
            let value = comptime_runtime::Integer::parse_literal(digits, budget)?;
            Some(if negative {
                value.negate(budget)?
            } else {
                value
            })
        }
        K::Literal(n::Literal::SignedInteger(value)) => {
            Some(comptime_runtime::Integer::from_i128(*value))
        }
        K::Literal(n::Literal::UnsignedInteger(value)) => {
            Some(comptime_runtime::Integer::from_u128(*value))
        }
        K::IntegerNegate(inner) => known_integer_literal(inner, budget, depth + 1)?
            .map(|value| value.negate(budget))
            .transpose()?,
        _ => None,
    })
}

impl Checker<'_, '_> {
    pub(super) fn join_generator_flows(
        &mut self,
        mut left: Flow,
        right: Flow,
        span: Span,
    ) -> Result<Flow, Error> {
        let work = left
            .breaks
            .len()
            .saturating_add(left.continues.len())
            .saturating_add(left.returns.len())
            .saturating_add(right.breaks.len())
            .saturating_add(right.continues.len())
            .saturating_add(right.returns.len())
            .saturating_add(left.pattern_returns.len())
            .saturating_add(right.pattern_returns.len());
        self.required_steps = self
            .required_steps
            .checked_sub(work as u64)
            .ok_or_else(|| error(span, "generator control-flow budget exhausted"))?;
        left.next |= right.next;
        left.data_return |= right.data_return;
        left.breaks.extend(right.breaks);
        left.continues.extend(right.continues);
        left.returns.extend(right.returns);
        left.pattern_returns.extend(right.pattern_returns);
        Ok(left)
    }

    pub(in crate::program::cmtt) fn sequence_generator_control(
        &mut self,
        previous: Control,
        next: Control,
        span: Span,
    ) -> Result<Control, Error> {
        let mut previous = previous.flow();
        if previous.next {
            previous.next = false;
            previous = self.join_generator_flows(previous, next.flow(), span)?;
        }
        Ok(Control::Abstract(previous))
    }

    pub(in crate::program::cmtt) fn generator_statement_with_result(
        &mut self,
        value: &Expr<'_>,
        interface: ResultInterface<'_>,
        depth: usize,
        loops: &mut Vec<n::LocalId>,
    ) -> Result<Control, Error> {
        self.generator_statement_in_sequence(
            value,
            interface,
            depth,
            loops,
            &mut Default::default(),
        )
    }

    pub(in crate::program::cmtt) fn generator_statement_in_sequence(
        &mut self,
        value: &Expr<'_>,
        interface: ResultInterface<'_>,
        depth: usize,
        loops: &mut Vec<n::LocalId>,
        sequence: &mut constants::SchemaSequence,
    ) -> Result<Control, Error> {
        if depth >= 64 {
            return Err(error(
                value.span,
                "generator statement nesting depth exhausted",
            ));
        }
        self.required_steps = self
            .required_steps
            .checked_sub(1)
            .ok_or_else(|| error(value.span, "generator construction step budget exhausted"))?;
        match &value.kind {
            H::Semi(inner) => {
                self.generator_statement_in_sequence(inner, interface, depth + 1, loops, sequence)
            }
            H::InlineControl(inner)
                if matches!(inner.kind, H::If(..) | H::When(..) | H::Match(..)) =>
            {
                self.generator_statement_in_sequence(inner, interface, depth + 1, loops, sequence)
            }
            H::Block(block) | H::ComptimeBlock(block) => {
                self.generator_block_in_sequence(block, interface, depth + 1, loops, sequence)
            }
            H::If(condition, yes, no) => {
                if self.checking_code_generator {
                    let (selected, mut alternative) =
                        self.check_schema_condition(Some(condition), sequence, condition.span)?;
                    let yes = self.generator_block_in_sequence(
                        yes,
                        interface,
                        depth + 1,
                        loops,
                        sequence,
                    )?;
                    let no = if let Some(no) = no {
                        self.generator_statement_in_sequence(
                            no,
                            interface,
                            depth + 1,
                            loops,
                            &mut alternative,
                        )?
                    } else {
                        Control::Next
                    };
                    let yes = yes.flow();
                    let no = no.flow();
                    self.join_generator_schemas(
                        sequence,
                        alternative,
                        yes.next && selected != Some(false),
                        no.next && selected != Some(true),
                        value.span,
                    )?;
                    Ok(Control::Abstract(match selected {
                        Some(true) => yes,
                        Some(false) => no,
                        None => self.join_generator_flows(yes, no, value.span)?,
                    }))
                } else {
                    let (condition_value, _) =
                        self.generator_data_expression(condition, Some(&p(P::Bool)))?;
                    match condition_value {
                        comptime_interpretor::Value::Bool(true) => {
                            self.generator_statement_block(yes, interface, depth + 1, loops)
                        }
                        comptime_interpretor::Value::Bool(false) => match no {
                            Some(no) => self.generator_statement_with_result(
                                no,
                                interface,
                                depth + 1,
                                loops,
                            ),
                            None => Ok(Control::Next),
                        },
                        _ => Err(error(
                            condition.span,
                            "generator branch requires a comptime boolean",
                        )),
                    }
                }
            }
            H::When(arms) => {
                let mut exits = constants::SchemaSequence::default();
                let mut flow = Flow::default();
                let mut pending = true;
                for arm in *arms {
                    if self.checking_code_generator {
                        let (selected, mut branch) =
                            self.check_schema_condition(arm.cond, sequence, arm.span)?;
                        let control = self.generator_scope(arm.span, |this| {
                            this.generator_statement_in_sequence(
                                arm.body,
                                interface,
                                depth + 1,
                                loops,
                                &mut branch,
                            )
                        })?;
                        if pending && selected != Some(false) {
                            self.retain_visible_schema(&mut branch, arm.span)?;
                            let arm_flow = control.flow();
                            self.join_generator_schemas(
                                &mut exits,
                                branch,
                                flow.next,
                                arm_flow.next,
                                arm.span,
                            )?;
                            flow = self.join_generator_flows(flow, arm_flow, arm.span)?;
                        }
                        pending &= selected != Some(true);
                    } else if self.generator_when_condition(arm.cond)? == Some(true) {
                        return self.generator_scope(arm.span, |this| {
                            this.generator_statement_with_result(
                                arm.body,
                                interface,
                                depth + 1,
                                loops,
                            )
                        });
                    }
                }
                if self.checking_code_generator {
                    self.join_generator_schemas(
                        &mut exits,
                        std::mem::take(sequence),
                        flow.next,
                        pending,
                        value.span,
                    )?;
                    *sequence = exits;
                    flow.next |= pending;
                    Ok(Control::Abstract(flow))
                } else {
                    Ok(Control::Next)
                }
            }
            _ => self.with_schema_statement(sequence, value, |this| {
                this.generator_leaf_statement(value, interface, depth, loops)
            }),
        }
    }

    fn generator_leaf_statement(
        &mut self,
        value: &Expr<'_>,
        interface: ResultInterface<'_>,
        depth: usize,
        loops: &mut Vec<n::LocalId>,
    ) -> Result<Control, Error> {
        match &value.kind {
            H::Let(decl) if decl.otherwise.is_some() => {
                self.generator_conditional_binding(value, decl, interface, depth + 1, loops)
            }
            H::Let(decl) => {
                self.generator_binding(decl)?;
                Ok(Control::Next)
            }
            H::Assign(target, right) => {
                self.assign_generator_binding(target, right, depth + 1)?;
                Ok(Control::Next)
            }
            H::AssignOp(op, target, right) => {
                if !matches!(target.kind, H::ResolvedLocal(..) | H::ResolvedFnParam(..)) {
                    self.assign_generator_place(target, right, Some(*op))?;
                    return Ok(Control::Next);
                }
                // Ordinary binary elaboration supplies operator protocols and
                // arithmetic checks; this layer only owns the final local write.
                let expression = Expr {
                    kind: H::Binary(*op, target, right),
                    ..value.clone()
                };
                self.assign_generator_binding(target, &expression, depth + 1)?;
                Ok(Control::Next)
            }
            H::InlineControl(inner) if matches!(inner.kind, H::For { .. }) => {
                self.generator_inline_range(inner, interface, depth + 1, loops)
            }
            H::Match(subject, arms) => {
                let controls =
                    self.generator_match(value, subject, arms, None, |this, _, body| {
                        this.generator_statement_with_result(body, interface, depth + 1, loops)
                    })?;
                if self.checking_code_generator {
                    let mut flow = Flow::default();
                    for control in controls {
                        flow = self.join_generator_flows(flow, control.flow(), value.span)?;
                    }
                    Ok(Control::Abstract(flow))
                } else {
                    controls
                        .into_iter()
                        .next()
                        .ok_or_else(|| error(value.span, "generator match selected no arm"))
                }
            }
            H::Loop(body) => {
                let identity = local(value.hir_id);
                loops.push(identity);
                let result = (|| {
                    if self.checking_code_generator {
                        let mut flow = self
                            .generator_statement_block(body, interface, depth + 1, loops)?
                            .flow();
                        // Backedges do not finish the enclosing block. Only a
                        // break targeting this loop reaches its successor.
                        flow.next = flow.breaks.remove(&identity);
                        flow.continues.remove(&identity);
                        return Ok(Control::Abstract(flow));
                    }
                    loop {
                        self.required_steps =
                            self.required_steps.checked_sub(1).ok_or_else(|| {
                                error(value.span, "generator construction step budget exhausted")
                            })?;
                        match self.generator_statement_block(body, interface, depth + 1, loops)? {
                            Control::Next => {}
                            Control::Continue(target) if target == identity => {}
                            Control::Break(target) if target == identity => {
                                return Ok(Control::Next);
                            }
                            transfer => return Ok(transfer),
                        }
                    }
                })();
                loops.pop();
                result
            }
            H::BreakTo(id) | H::ContinueTo(id) => {
                let target = local(*id);
                if !loops.contains(&target) {
                    return Err(error(
                        value.span,
                        "generator loop transfer targets an unavailable loop",
                    ));
                }
                Ok(if matches!(value.kind, H::BreakTo(_)) {
                    Control::Break(target)
                } else {
                    Control::Continue(target)
                })
            }
            H::Break(label) | H::Continue(label) => {
                if label.name != hir::Symbol::invalid() {
                    return Err(error(value.span, "unresolved generator loop label"));
                }
                let target = *loops
                    .last()
                    .ok_or_else(|| error(value.span, "generator loop transfer outside a loop"))?;
                Ok(if matches!(value.kind, H::Break(_)) {
                    Control::Break(target)
                } else {
                    Control::Continue(target)
                })
            }
            H::Return(Some(code)) => match interface {
                ResultInterface::Data(ty) => self.consumer_result(code, ty, depth + 1),
                ResultInterface::Expression(interface, result_context) => Ok(Control::Return(
                    self.code_value_in_context(code, interface, result_context, depth + 1)?,
                )),
                ResultInterface::Pattern(definition, subject, input_context) => Ok(
                    Control::PatternReturn(self.pattern_generator_value_inferred(
                        code,
                        definition,
                        subject,
                        input_context,
                        depth + 1,
                    )?),
                ),
                ResultInterface::Any => {
                    Ok(Control::AnyReturn(self.any_code_value(code, depth + 1)?))
                }
            },
            H::Return(None) if matches!(interface, ResultInterface::Data(ty) if *ty == p(P::Void)) => {
                Ok(Control::DataReturn(
                    (!self.checking_code_generator).then_some(comptime_interpretor::Value::Unit),
                ))
            }
            H::Return(None) => Err(error(
                value.span,
                "code generator return requires a code value",
            )),
            _ if self.pattern_code_producer(value, None)? => {
                // Discarding code erases only the resulting evidence. The
                // construction program still executes once in source order.
                self.pattern_generator_value_inferred(value, None, None, None, depth + 1)?;
                Ok(Control::Next)
            }
            _ if self.code_producer(value)? => {
                self.code_value(value, None, depth + 1)?;
                Ok(Control::Next)
            }
            _ if self.any_code_producer(value)? => {
                self.any_code_value(value, depth + 1)?;
                Ok(Control::Next)
            }
            _ => {
                if self.checking_code_generator {
                    let checked = self.expr(value, None)?;
                    self.validate_generator_data(&checked, value.span)?;
                    self.observe_schema_step(value, &checked, None)?;
                } else {
                    self.generator_data_expression(value, None)?;
                }
                Ok(Control::Next)
            }
        }
    }

    fn generator_inline_range(
        &mut self,
        value: &Expr<'_>,
        interface: ResultInterface<'_>,
        depth: usize,
        loops: &mut Vec<n::LocalId>,
    ) -> Result<Control, Error> {
        let H::For {
            pat,
            guard,
            iter,
            body,
            ..
        } = &value.kind
        else {
            unreachable!()
        };
        if let H::TakeTupleEnumerate(input) = iter.kind {
            return self.generator_inline_tuple(value, input, false, interface, depth, loops);
        }
        if let H::TakeTupleIndexed(input) = iter.kind {
            return self.generator_inline_tuple(value, input, true, interface, depth, loops);
        }
        let H::Range {
            start: Some(start),
            end: Some(end),
            inclusive,
        } = iter.kind
        else {
            return Err(error(
                iter.span,
                "generator inline for requires a bounded comptime Integer range",
            ));
        };
        let identity = local(value.hir_id);
        loops.push(identity);
        let result = (|| {
            if self.checking_code_generator {
                let mut checked_start = None;
                let mut endpoints = [None, None];
                for (index, endpoint) in [start, end].into_iter().enumerate() {
                    let checked = self.expr(endpoint, Some(&p(P::Integer)))?;
                    self.validate_generator_data(&checked, endpoint.span)?;
                    let before = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                    let mut budget = comptime_runtime::Budget {
                        steps: before,
                        max_limbs: 4096,
                    };
                    let known = known_integer_literal(&checked, &mut budget, 0);
                    self.required_steps -= (before - budget.steps) as u64;
                    endpoints[index] = known.map_err(|e| error(endpoint.span, e.to_string()))?;
                    if index == 0 {
                        checked_start = Some(checked);
                    }
                }
                let nonempty = match &endpoints {
                    [Some(start), Some(end)] => {
                        let work = start
                            .bit_len()
                            .max(end.bit_len())
                            .div_ceil(32)
                            .saturating_add(1);
                        self.required_steps = self
                            .required_steps
                            .checked_sub(work as u64)
                            .ok_or_else(|| {
                                error(iter.span, "generator range flow budget exhausted")
                            })?;
                        Some(if inclusive { start <= end } else { start < end })
                    }
                    _ => None,
                };
                return self.generator_scope(body.span, |this| {
                    let existing = this.locals.keys().copied().collect::<BTreeSet<_>>();
                    this.immutable.extend(pattern_binding_ids(pat));
                    let pattern = this.pattern(pat, &p(P::Integer))?;
                    let irrefutable = this.pattern_exhaustive(&pattern, &p(P::Integer));
                    for id in this.locals.keys().copied().collect::<Vec<_>>() {
                        if !existing.contains(&id) {
                            this.generator_data.insert(id, None);
                            this.immutable.insert(id);
                        }
                    }
                    // Phase-check computations embedded in the pattern even
                    // for empty ranges and unused definitions. This probe is
                    // never invoked: the endpoint only supplies a typed input.
                    let probe = n::Expr {
                        ty: p(P::Bool),
                        source: source(pat.span),
                        kind: K::Match {
                            value: Box::new(checked_start.take().ok_or_else(|| {
                                error(
                                    iter.span,
                                    "generator range missing checked start expression",
                                )
                            })?),
                            arms: vec![n::MatchArm {
                                pattern,
                                guard: None,
                                body: n::Expr {
                                    ty: p(P::Bool),
                                    source: source(pat.span),
                                    kind: K::Literal(n::Literal::Bool(true)),
                                },
                            }],
                        },
                    };
                    this.validate_generator_data(&probe, pat.span)?;
                    let selected = this.generator_when_condition(*guard)?;
                    let mut flow = this
                        .generator_statement_block(body, interface, depth + 1, loops)?
                        .flow();
                    let breaks_here = flow.breaks.remove(&identity);
                    let continues_here = flow.continues.remove(&identity);
                    if nonempty == Some(false) || selected == Some(false) {
                        // The body was checked above but contributes no exits.
                        flow = Flow::default();
                        flow.next = true;
                    } else {
                        // A known nonempty range with an unfiltered first
                        // iteration cannot fall through an always-returning
                        // body. A finite continue path still reaches the end.
                        flow.next |= !irrefutable
                            || nonempty != Some(true)
                            || selected != Some(true)
                            || breaks_here
                            || continues_here;
                    }
                    Ok(Control::Abstract(flow))
                });
            }
            let (start_value, _) = self.generator_data_expression(start, Some(&p(P::Integer)))?;
            let (end_value, _) = self.generator_data_expression(end, Some(&p(P::Integer)))?;
            let (
                comptime_interpretor::Value::Integer(mut current),
                comptime_interpretor::Value::Integer(end),
            ) = (start_value, end_value)
            else {
                return Err(error(
                    iter.span,
                    "generator inline range endpoints must be Integer",
                ));
            };
            let before = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
            let mut budget = comptime_runtime::Budget {
                steps: before,
                max_limbs: 4096,
            };
            let count = (|| {
                let difference = end.subtract(&current, &mut budget)?;
                if inclusive {
                    difference.add(&comptime_runtime::Integer::from_u128(1), &mut budget)
                } else {
                    Ok(difference)
                }
            })();
            self.required_steps -= (before - budget.steps) as u64;
            let count = count.map_err(|e| error(iter.span, e.to_string()))?;
            let count = if count <= comptime_runtime::Integer::from_u128(0) {
                0
            } else {
                usize::try_from(
                    count
                        .to_u128()
                        .map_err(|_| error(iter.span, "generator inline range budget exhausted"))?,
                )
                .map_err(|_| error(iter.span, "generator inline range budget exhausted"))?
            };
            if count > 100_000 || count as u64 > self.required_steps {
                return Err(error(iter.span, "generator inline range budget exhausted"));
            }
            let source_body = Expr {
                hir_id: body.hir_id,
                span: body.span,
                kind: H::Block(body),
            };
            for index in 0..count {
                self.required_steps = self
                    .required_steps
                    .checked_sub(current.bit_len().div_ceil(32).saturating_add(1) as u64)
                    .ok_or_else(|| error(iter.span, "generator inline range budget exhausted"))?;
                let control = self.generator_scope(body.span, |this| {
                    let input = this.materialize_generator_data(
                        comptime_interpretor::Value::Integer(current.clone()),
                        p(P::Integer),
                        pat.span,
                    )?;
                    let arms = [
                        hir::pattern::PatternArm {
                            hir_id: pat.hir_id,
                            pat: (**pat).clone(),
                            guard: None,
                            body: &source_body,
                            span: pat.span,
                        },
                        hir::pattern::PatternArm {
                            hir_id: pat.hir_id,
                            pat: hir::pattern::Pattern {
                                hir_id: pat.hir_id,
                                kind: hir::pattern::PatternKind::Wild,
                                span: pat.span,
                            },
                            guard: None,
                            body: &source_body,
                            span: pat.span,
                        },
                    ];
                    // Pattern computations use the same live frame as the
                    // body. Failure discards candidate bindings, not writes.
                    let selected = this.generator_match_prepared(
                        value,
                        &source_body,
                        &arms,
                        input,
                        false,
                        &mut |this, arm, _| {
                            if arm == 1 || this.generator_when_condition(*guard)? == Some(false) {
                                return Ok(Control::Next);
                            }
                            this.generator_statement_block(body, interface, depth + 1, loops)
                        },
                    )?;
                    selected.into_iter().next().ok_or_else(|| {
                        error(pat.span, "generator range matching produced no selection")
                    })
                })?;
                match control {
                    Control::Next => {}
                    Control::Continue(target) if target == identity => {}
                    Control::Break(target) if target == identity => return Ok(Control::Next),
                    other => return Ok(other),
                }
                if index + 1 < count {
                    let before = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                    let mut budget = comptime_runtime::Budget {
                        steps: before,
                        max_limbs: 4096,
                    };
                    let next = current.add(&comptime_runtime::Integer::from_u128(1), &mut budget);
                    self.required_steps -= (before - budget.steps) as u64;
                    current = next.map_err(|e| error(iter.span, e.to_string()))?;
                }
            }
            Ok(Control::Next)
        })();
        loops.pop();
        result
    }

    pub(super) fn variadic_code_input_at(&self, binding_id: n::LocalId) -> Option<Input> {
        let owner = self.signature_owner?;
        if let Some(definition) = self.code_generators.get(&owner) {
            for (slot, (id, input)) in definition.inputs.iter().enumerate() {
                if *id == binding_id
                    && definition.variadics.contains(&slot)
                    && matches!(input, Input::Code(_) | Input::Pattern(_))
                {
                    return Some(input.clone());
                }
            }
        }
        if let Some(definition) = self.data_consumers.get(&owner) {
            for (slot, (id, input)) in definition.inputs.iter().enumerate() {
                if *id == binding_id
                    && definition.variadics.contains(&slot)
                    && matches!(input, Input::Code(_) | Input::Pattern(_))
                {
                    return Some(input.clone());
                }
            }
        }
        if let Some(definition) = self.pattern_generators.get(&owner)
            && let Some(item) = self.package.item(owner)
            && let ItemKind::Fn(sig, _) | ItemKind::FnDeclaration(sig) = &item.kind
        {
            for (slot, param) in sig.params.iter().enumerate() {
                if matches!(param.ty.kind, TyParamKind::Varadic(..))
                    && let Some((id, input)) = definition.code_input_at(slot)
                    && id == binding_id
                {
                    return Some(input);
                }
            }
        }
        None
    }

    fn bind_variadic_code_element(
        &mut self,
        pat: &hir::pattern::Pattern<'_>,
        code: CodeValue,
    ) -> Result<(), Error> {
        match &pat.kind {
            hir::PatternKind::Wild => Ok(()),
            hir::PatternKind::Binding(hir::common::BindingMode::ByValue, _, None) => {
                let id = local(pat.hir_id);
                self.immutable.insert(id);
                match code {
                    CodeValue::Expression(code) => {
                        self.code_values.insert(id, code);
                    }
                    CodeValue::Pattern(code) => {
                        self.pattern_codes.insert(id, code);
                    }
                }
                Ok(())
            }
            _ => Err(error(
                pat.span,
                "variadic code collection iteration binds each element by name or wildcard",
            )),
        }
    }

    fn check_generator_tuple_index_pattern(
        &mut self,
        index_pat: &hir::pattern::Pattern<'_>,
    ) -> Result<(bool, n::Pattern), Error> {
        let existing: BTreeSet<_> = self.locals.keys().copied().collect();
        self.immutable.extend(pattern_binding_ids(index_pat));
        let index_pattern = self.pattern(index_pat, &p(P::Integer))?;
        let irrefutable = self.pattern_exhaustive(&index_pattern, &p(P::Integer));
        for id in self.locals.keys().copied().collect::<Vec<_>>() {
            if !existing.contains(&id) {
                self.generator_data.insert(id, None);
                self.immutable.insert(id);
            }
        }
        let probe_id = self.spread_binding(index_pat.span)?;
        self.locals.insert(probe_id, p(P::Integer));
        self.generator_data.insert(probe_id, None);
        let probe = n::Expr {
            ty: p(P::Bool),
            source: source(index_pat.span),
            kind: K::Match {
                value: Box::new(n::Expr {
                    ty: p(P::Integer),
                    source: source(index_pat.span),
                    kind: K::Local(probe_id),
                }),
                arms: vec![n::MatchArm {
                    pattern: index_pattern.clone(),
                    guard: None,
                    body: n::Expr {
                        ty: p(P::Bool),
                        source: source(index_pat.span),
                        kind: K::Literal(n::Literal::Bool(true)),
                    },
                }],
            },
        };
        self.validate_generator_data(&probe, index_pat.span)?;
        Ok((irrefutable, index_pattern))
    }

    fn match_generator_tuple_index(
        &mut self,
        site: &Expr<'_>,
        index_pat: &hir::pattern::Pattern<'_>,
        index: usize,
        body: &hir::Block<'_>,
        then: impl FnOnce(&mut Self) -> Result<Control, Error>,
    ) -> Result<Control, Error> {
        let input = self.materialize_generator_data(
            comptime_interpretor::Value::Integer(comptime_runtime::Integer::from_u128(
                index as u128,
            )),
            p(P::Integer),
            index_pat.span,
        )?;
        let source_body = Expr {
            hir_id: body.hir_id,
            span: body.span,
            kind: H::Block(body),
        };
        let arms = [
            hir::pattern::PatternArm {
                hir_id: index_pat.hir_id,
                pat: index_pat.clone(),
                guard: None,
                body: &source_body,
                span: index_pat.span,
            },
            hir::pattern::PatternArm {
                hir_id: index_pat.hir_id,
                pat: hir::pattern::Pattern {
                    hir_id: index_pat.hir_id,
                    kind: hir::pattern::PatternKind::Wild,
                    span: index_pat.span,
                },
                guard: None,
                body: &source_body,
                span: index_pat.span,
            },
        ];
        let mut then = Some(then);
        let selected = self.generator_match_prepared(
            site,
            &source_body,
            &arms,
            input,
            false,
            &mut |this, arm, _| {
                if arm == 1 {
                    return Ok(Control::Next);
                }
                let callback = then.take().expect("index match arm invoked at most once");
                callback(this)
            },
        )?;
        selected.into_iter().next().ok_or_else(|| {
            error(
                index_pat.span,
                "generator tuple index matching produced no selection",
            )
        })
    }

    fn generator_inline_code_collection(
        &mut self,
        value: &Expr<'_>,
        pat: &hir::pattern::Pattern<'_>,
        indexed_pats: Option<(
            Option<&hir::pattern::Pattern<'_>>,
            Option<&hir::pattern::Pattern<'_>>,
        )>,
        guard: Option<&Expr<'_>>,
        body: &hir::Block<'_>,
        interface: ResultInterface<'_>,
        depth: usize,
        loops: &mut Vec<n::LocalId>,
        items: Option<Vec<CodeValue>>,
        abstract_input: Option<Input>,
    ) -> Result<Control, Error> {
        let identity = local(value.hir_id);
        loops.push(identity);
        let result = (|| {
            if self.checking_code_generator {
                let sample = match abstract_input {
                    Some(Input::Code(iface)) => CodeValue::Expression(Arc::new(ExpressionCode {
                        body: None,
                        result: iface.result,
                        context: iface.context,
                        ports: iface.ports,
                        defaults: BTreeMap::new(),
                    })),
                    Some(Input::Pattern(iface)) => {
                        CodeValue::Pattern(self.abstract_pattern_input(&iface, pat.span)?)
                    }
                    _ => {
                        return Err(error(
                            pat.span,
                            "variadic code collection requires contextual code element interface",
                        ));
                    }
                };
                return self.generator_scope(body.span, |this| {
                    if let Some((index_pat, elem_pat)) = indexed_pats {
                        if let Some(index_pat) = index_pat {
                            this.check_generator_tuple_index_pattern(index_pat)?;
                        }
                        if let Some(elem_pat) = elem_pat {
                            this.bind_variadic_code_element(elem_pat, sample)?;
                        }
                    } else {
                        this.bind_variadic_code_element(pat, sample)?;
                    }
                    let selected = this.generator_when_condition(guard)?;
                    let body_ctrl =
                        this.generator_statement_block(body, interface, depth + 1, loops)?;
                    if selected == Some(false) {
                        return Ok(Control::Next);
                    }
                    let mut flow = body_ctrl.flow();
                    flow.next = true;
                    flow.continues.remove(&identity);
                    flow.breaks.remove(&identity);
                    Ok(Control::Abstract(flow))
                });
            }
            let Some(items) = items else {
                return Ok(Control::Next);
            };
            self.required_steps = self
                .required_steps
                .checked_sub(items.len() as u64)
                .ok_or_else(|| {
                    error(
                        value.span,
                        "generator code collection enumeration budget exhausted",
                    )
                })?;
            for (index, item) in items.into_iter().enumerate() {
                let next = self.generator_scope(body.span, |this| {
                    let run = |this: &mut Self,
                               elem_pat: Option<&hir::pattern::Pattern<'_>>|
                     -> Result<Control, Error> {
                        if let Some(elem_pat) = elem_pat {
                            this.bind_variadic_code_element(elem_pat, item)?;
                        }
                        let selected = this.generator_when_condition(guard)?;
                        if selected == Some(false) {
                            return Ok(Control::Next);
                        }
                        this.generator_statement_block(body, interface, depth + 1, loops)
                    };
                    if let Some((index_pat, elem_pat)) = indexed_pats {
                        if let Some(index_pat) = index_pat {
                            this.match_generator_tuple_index(
                                value,
                                index_pat,
                                index,
                                body,
                                |this| run(this, elem_pat),
                            )
                        } else {
                            run(this, elem_pat)
                        }
                    } else {
                        run(this, Some(pat))
                    }
                })?;
                match next {
                    Control::Next => {}
                    Control::Continue(target) if target == identity => {}
                    Control::Break(target) if target == identity => return Ok(Control::Next),
                    other => return Ok(other),
                }
            }
            Ok(Control::Next)
        })();
        loops.pop();
        result
    }

    fn generator_inline_tuple(
        &mut self,
        value: &Expr<'_>,
        input: &Expr<'_>,
        indexed: bool,
        interface: ResultInterface<'_>,
        depth: usize,
        loops: &mut Vec<n::LocalId>,
    ) -> Result<Control, Error> {
        let H::For {
            pat, guard, body, ..
        } = &value.kind
        else {
            unreachable!()
        };
        let indexed_pats = if indexed {
            Some(crate::program::inline_loops::tuple_indexed_parts(pat)?)
        } else {
            None
        };
        if let H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id) = input.kind {
            let input_id = local(id);
            if self.checking_code_generator {
                if let Some(variadic_input) = self.variadic_code_input_at(input_id) {
                    return self.generator_inline_code_collection(
                        value,
                        pat,
                        indexed_pats,
                        *guard,
                        body,
                        interface,
                        depth,
                        loops,
                        None,
                        Some(variadic_input),
                    );
                }
            } else if let Some((_, GeneratorCell::Owned(cell_val))) =
                self.generator_cells.get(&input_id)
                && let Ok(cell_data) = cell_val.read().map(|guard| guard.clone())
                && self.is_code_collection_cell(input_id, &cell_data)
                && let comptime_interpretor::Value::Tuple(fields) = cell_data
            {
                let mut codes = Vec::with_capacity(fields.len());
                for field in fields {
                    let comptime_interpretor::Value::Code(cv) = field else {
                        return Err(error(
                            input.span,
                            "variadic code collection element is not a code value",
                        ));
                    };
                    codes.push(cv);
                }
                return self.generator_inline_code_collection(
                    value,
                    pat,
                    indexed_pats,
                    *guard,
                    body,
                    interface,
                    depth,
                    loops,
                    Some(codes),
                    None,
                );
            }
        }
        let (ty, values) = if self.checking_code_generator {
            let checked = self.expr(input, None)?;
            self.validate_generator_data(&checked, input.span)?;
            (checked.ty, None)
        } else {
            let (value, ty) = self.generator_data_expression(input, None)?;
            let comptime_interpretor::Value::Tuple(fields) = value else {
                return Err(error(
                    input.span,
                    "generator tuple_enumerate requires a tuple data value",
                ));
            };
            (ty, Some(fields))
        };
        let Term::Tuple(elements) = self.structural_type(&ty, input.span)? else {
            return Err(error(
                input.span,
                "generator tuple_enumerate requires an established tuple layout",
            ));
        };
        let identity = local(value.hir_id);
        if elements.is_empty() {
            if !self.checking_code_generator {
                return Ok(Control::Next);
            }
            let binder = self.fresh_type_binder(value.hir_id.owner, pat.span)?;
            let element_ty = Term::Rigid {
                declaration: binder.declaration,
                sort: Sort::Type,
            };
            self.definition_refinements
                .tuple_elements
                .push(binder.declaration);
            loops.push(identity);
            let checked = self.generator_scope(body.span, |this| {
                let elem_pat = if let Some((index_pat, elem_pat)) = indexed_pats {
                    if let Some(index_pat) = index_pat {
                        this.check_generator_tuple_index_pattern(index_pat)?;
                    }
                    elem_pat
                } else {
                    Some(*pat)
                };
                if let Some(elem_pat) = elem_pat {
                    let existing = this.locals.keys().copied().collect::<BTreeSet<_>>();
                    this.immutable.extend(pattern_binding_ids(elem_pat));
                    let pattern = this.with_generator_pattern_inputs(elem_pat.span, |this| {
                        this.pattern(elem_pat, &element_ty)
                    })?;
                    let probe_id = this.spread_binding(elem_pat.span)?;
                    this.locals.insert(probe_id, element_ty.clone());
                    this.generator_data.insert(probe_id, None);
                    for id in this.locals.keys().copied().collect::<Vec<_>>() {
                        if !existing.contains(&id) {
                            this.generator_data.insert(id, None);
                            this.immutable.insert(id);
                        }
                    }
                    let probe = n::Expr {
                        ty: p(P::Bool),
                        source: source(elem_pat.span),
                        kind: K::Match {
                            value: Box::new(n::Expr {
                                ty: element_ty.clone(),
                                source: source(input.span),
                                kind: K::Local(probe_id),
                            }),
                            arms: vec![n::MatchArm {
                                pattern,
                                guard: None,
                                body: n::Expr {
                                    ty: p(P::Bool),
                                    source: source(elem_pat.span),
                                    kind: K::Literal(n::Literal::Bool(true)),
                                },
                            }],
                        },
                    };
                    this.validate_generator_data(&probe, elem_pat.span)?;
                }
                let _ = this.generator_when_condition(*guard)?;
                let _ = this.generator_statement_block(body, interface, depth + 1, loops)?;
                let mut flow = Flow::default();
                flow.next = true;
                Ok(Control::Abstract(flow))
            });
            loops.pop();
            self.definition_refinements.tuple_elements.pop();
            return checked;
        }
        self.required_steps = self
            .required_steps
            .checked_sub(elements.len() as u64)
            .ok_or_else(|| error(input.span, "generator tuple enumeration budget exhausted"))?;
        let values = if let Some(values) = values {
            if values.len() != elements.len() {
                return Err(error(
                    input.span,
                    "generator tuple layout does not match its value",
                ));
            }
            values.into_iter().map(Some).collect::<Vec<_>>()
        } else {
            (0..elements.len()).map(|_| None).collect::<Vec<_>>()
        };
        loops.push(identity);
        let result = (|| {
            let mut control = Control::Next;
            for (index, (ty, field)) in elements.into_iter().zip(values).enumerate() {
                let next = self.generator_scope(body.span, |this| {
                    let (index_pat, elem_pat) = match indexed_pats {
                        Some((index_pat, elem_pat)) => (index_pat, elem_pat),
                        None => (None, Some(*pat)),
                    };
                    let mut index_irrefutable = true;
                    if let Some(index_pat) = index_pat
                        && this.checking_code_generator
                    {
                        let (irrefutable, index_pattern) =
                            this.check_generator_tuple_index_pattern(index_pat)?;
                        index_irrefutable = irrefutable;
                        let index_term =
                            Term::Integer(comptime_runtime::Integer::from_u128(index as u128));
                        let source_body = Expr {
                            hir_id: body.hir_id,
                            span: body.span,
                            kind: H::Block(body),
                        };
                        if let Ok(None) =
                            this.select_inline_pattern(&index_pattern, &index_term, &source_body)
                        {
                            return Ok(Control::Next);
                        }
                    }
                    let run_element = |this: &mut Self| -> Result<Control, Error> {
                        if let Some(elem_pat) = elem_pat {
                            let declaration = hir::decl::LetDecl {
                                hir_id: value.hir_id,
                                mutable: false,
                                comptime: true,
                                pattern: elem_pat.clone(),
                                guard: None,
                                otherwise: None,
                                ty: None,
                                init: Some(input),
                                span: elem_pat.span,
                            };
                            let irrefutable = this.generator_scope(elem_pat.span, |this| {
                                this.immutable.extend(pattern_binding_ids(elem_pat));
                                let pattern = this
                                    .with_generator_pattern_inputs(elem_pat.span, |this| {
                                        this.pattern(elem_pat, &ty)
                                    })?;
                                Ok(this.pattern_exhaustive(&pattern, &ty))
                            })?;
                            if !irrefutable {
                                let id = this.spread_binding(elem_pat.span)?;
                                this.locals.insert(id, ty.clone());
                                let marker = n::Expr {
                                    ty: ty.clone(),
                                    source: source(elem_pat.span),
                                    kind: K::Local(id),
                                };
                                let element = if let Some(field) = field {
                                    // Keep the evaluated packet in a live cell. In
                                    // particular, pointer fields must retain aliases.
                                    this.generator_data.insert(id, Some(marker.clone()));
                                    this.generator_cells
                                        .insert(id, (marker.clone(), GeneratorCell::owned(field)));
                                    marker
                                } else {
                                    this.generator_data.insert(id, None);
                                    marker
                                };
                                let arms = [
                                    hir::pattern::PatternArm {
                                        hir_id: elem_pat.hir_id,
                                        pat: elem_pat.clone(),
                                        guard: None,
                                        body: input,
                                        span: elem_pat.span,
                                    },
                                    hir::pattern::PatternArm {
                                        hir_id: elem_pat.hir_id,
                                        pat: hir::pattern::Pattern {
                                            hir_id: elem_pat.hir_id,
                                            kind: hir::pattern::PatternKind::Wild,
                                            span: elem_pat.span,
                                        },
                                        guard: None,
                                        body: input,
                                        span: elem_pat.span,
                                    },
                                ];
                                let outputs = this.generator_match_prepared(
                                    value,
                                    input,
                                    &arms,
                                    element,
                                    false,
                                    &mut |this, selected_arm, _| {
                                        if selected_arm == 1 {
                                            return Ok(Control::Next);
                                        }
                                        let selected = this.generator_when_condition(*guard)?;
                                        if this.checking_code_generator {
                                            let mut flow = this
                                                .generator_statement_block(
                                                    body,
                                                    interface,
                                                    depth + 1,
                                                    loops,
                                                )?
                                                .flow();
                                            if selected == Some(false) || !index_irrefutable {
                                                flow.next = true;
                                            }
                                            let continues_here = flow.continues.remove(&identity);
                                            if selected.is_none() || continues_here {
                                                flow.next = true;
                                            }
                                            Ok(Control::Abstract(flow))
                                        } else if selected == Some(false) {
                                            Ok(Control::Next)
                                        } else {
                                            this.generator_statement_block(
                                                body,
                                                interface,
                                                depth + 1,
                                                loops,
                                            )
                                        }
                                    },
                                )?;
                                if this.checking_code_generator {
                                    let mut flow = Flow::default();
                                    for output in outputs {
                                        flow = this.join_generator_flows(
                                            flow,
                                            output.flow(),
                                            elem_pat.span,
                                        )?;
                                    }
                                    return Ok(Control::Abstract(flow));
                                }
                                return outputs.into_iter().next().ok_or_else(|| {
                                    error(
                                        elem_pat.span,
                                        "generator tuple matching produced no selection",
                                    )
                                });
                            }
                            if let Some(field) = field {
                                this.bind_live_generator_pattern(&declaration, field, ty)?;
                            } else {
                                let field = {
                                    // Each element has its own established type, but no
                                    // invented data value during definition checking.
                                    let id = n::LocalId {
                                        owner: u32::MAX,
                                        index: this.next_temporary_binding,
                                    };
                                    this.next_temporary_binding = this
                                        .next_temporary_binding
                                        .checked_add(1)
                                        .ok_or_else(|| {
                                            error(
                                                input.span,
                                                "generator tuple identity space exhausted",
                                            )
                                        })?;
                                    this.locals.insert(id, ty.clone());
                                    this.generator_data.insert(id, None);
                                    n::Expr {
                                        ty: ty.clone(),
                                        source: source(input.span),
                                        kind: K::Local(id),
                                    }
                                };
                                this.bind_generator_pattern(&declaration, field, ty, false)?;
                            }
                        }
                        let selected = this.generator_when_condition(*guard)?;
                        if this.checking_code_generator {
                            let body =
                                this.generator_statement_block(body, interface, depth + 1, loops)?;
                            if selected == Some(false) {
                                return Ok(Control::Next);
                            }
                            let mut flow = body.flow();
                            if selected.is_none() || !index_irrefutable {
                                flow.next = true;
                            }
                            if flow.continues.remove(&identity) {
                                flow.next = true;
                            }
                            Ok(Control::Abstract(flow))
                        } else if selected == Some(false) {
                            Ok(Control::Next)
                        } else {
                            this.generator_statement_block(body, interface, depth + 1, loops)
                        }
                    };
                    if let Some(index_pat) = index_pat
                        && !this.checking_code_generator
                    {
                        this.match_generator_tuple_index(value, index_pat, index, body, run_element)
                    } else {
                        run_element(this)
                    }
                })?;
                if self.checking_code_generator {
                    control = self.sequence_generator_control(control, next, body.span)?;
                } else {
                    match next {
                        Control::Next => {}
                        Control::Continue(target) if target == identity => {}
                        Control::Break(target) if target == identity => return Ok(Control::Next),
                        other => return Ok(other),
                    }
                }
            }
            if self.checking_code_generator {
                let mut flow = control.flow();
                if flow.breaks.remove(&identity) {
                    flow.next = true;
                }
                Ok(Control::Abstract(flow))
            } else {
                Ok(Control::Next)
            }
        })();
        loops.pop();
        result
    }

    fn check_generator_condition(&mut self, condition: &Expr<'_>) -> Result<n::Expr, Error> {
        let checked = self.expr(condition, Some(&p(P::Bool)))?;
        self.validate_generator_data(&checked, condition.span)?;
        Ok(checked)
    }

    fn check_schema_condition(
        &mut self,
        condition: Option<&Expr<'_>>,
        sequence: &mut constants::SchemaSequence,
        span: Span,
    ) -> Result<(Option<bool>, constants::SchemaSequence), Error> {
        let checked = condition
            .map(|expr| self.check_generator_condition(expr))
            .transpose()?;
        let selected = checked
            .as_ref()
            .map_or(Some(true), |expr| known_boolean(expr, 0));
        let alternative = self.fork_generator_branch(sequence, checked.as_ref(), span)?;
        Ok((selected, alternative))
    }

    pub(in crate::program::cmtt) fn generator_when_condition(
        &mut self,
        condition: Option<&Expr<'_>>,
    ) -> Result<Option<bool>, Error> {
        let Some(condition) = condition else {
            return Ok(Some(true));
        };
        if self.checking_code_generator {
            Ok(known_boolean(
                &self.check_generator_condition(condition)?,
                0,
            ))
        } else {
            let (value, _) = self.generator_data_expression(condition, Some(&p(P::Bool)))?;
            match value {
                comptime_interpretor::Value::Bool(value) => Ok(Some(value)),
                _ => Err(error(
                    condition.span,
                    "generator when condition requires a comptime boolean",
                )),
            }
        }
    }

    fn generator_conditional_binding(
        &mut self,
        site: &Expr<'_>,
        decl: &hir::decl::LetDecl<'_>,
        interface: ResultInterface<'_>,
        depth: usize,
        loops: &mut Vec<n::LocalId>,
    ) -> Result<Control, Error> {
        let initializer = decl
            .init
            .ok_or_else(|| error(decl.span, "generator binding needs an initializer"))?;
        if self.pattern_code_producer(initializer, decl.ty)?
            || self.code_producer(initializer)?
            || self.any_code_producer(initializer)?
            || decl
                .ty
                .is_some_and(|ty| matches!(ty.kind, H::ContextualExprType(..)))
        {
            return self.generator_conditional_code_binding(decl, interface, depth, loops);
        }
        let expected = decl.ty.map(|ty| self.type_expr(ty)).transpose()?;
        let otherwise = decl
            .otherwise
            .ok_or_else(|| error(decl.span, "conditional generator binding requires else arm"))?;
        let arms = [
            hir::pattern::PatternArm {
                hir_id: decl.hir_id,
                pat: decl.pattern.clone(),
                guard: decl.guard,
                body: initializer,
                span: decl.span,
            },
            hir::pattern::PatternArm {
                hir_id: decl.hir_id,
                pat: hir::pattern::Pattern {
                    hir_id: decl.hir_id,
                    kind: hir::pattern::PatternKind::Wild,
                    span: decl.span,
                },
                guard: None,
                body: otherwise,
                span: decl.span,
            },
        ];
        let outputs = self.generator_match_with_binding_mutability(
            site,
            initializer,
            &arms,
            expected.as_ref(),
            decl.mutable,
            |this, index, body| {
                if index == 1 {
                    let control =
                        this.generator_statement_with_result(body, interface, depth + 1, loops)?;
                    let falls_through = match &control {
                        Control::Next => true,
                        Control::Abstract(flow) => flow.next,
                        _ => false,
                    };
                    if falls_through {
                        return Err(error(body.span, "generator let-else branch must diverge"));
                    }
                    return Ok((control, Vec::new()));
                }
                let mut bindings = Vec::new();
                for id in pattern_bindings(&decl.pattern)?.into_values() {
                    let ty = this
                        .locals
                        .get(&id)
                        .ok_or_else(|| error(decl.span, "generator let-else missing binding type"))?
                        .clone();
                    let data = this.generator_data.get(&id).ok_or_else(|| {
                        error(decl.span, "generator let-else missing binding value")
                    })?;
                    if let Some(data) = data {
                        constants::charge_copy(data, &mut this.required_steps, decl.span)?;
                    }
                    let cell = this.generator_cells.get(&id).cloned();
                    bindings.push((id, ty, data.clone(), cell));
                }
                Ok((Control::Next, bindings))
            },
        )?;
        let mut result = Control::Next;
        let mut flow = Flow::default();
        for (control, bindings) in outputs {
            for (id, ty, value, cell) in bindings {
                if let Some(cell) = cell {
                    self.generator_cells.insert(id, cell);
                }
                self.locals.insert(id, ty);
                self.generator_data.insert(id, value);
                if decl.mutable {
                    self.immutable.remove(&id);
                } else {
                    self.immutable.insert(id);
                }
            }
            if self.checking_code_generator {
                flow = self.join_generator_flows(flow, control.flow(), decl.span)?;
            } else {
                result = control;
            }
        }
        Ok(if self.checking_code_generator {
            Control::Abstract(flow)
        } else {
            result
        })
    }

    fn generator_conditional_code_binding(
        &mut self,
        decl: &hir::decl::LetDecl<'_>,
        interface: ResultInterface<'_>,
        depth: usize,
        loops: &mut Vec<n::LocalId>,
    ) -> Result<Control, Error> {
        // Bind the whole witness only on the success path. The initializer and
        // guard run once; the failure branch sees the original lexical scope.
        let (condition, bindings) = self.generator_scope(decl.span, |this| {
            let mut plain = decl.clone();
            plain.guard = None;
            plain.otherwise = None;
            let init = plain
                .init
                .ok_or_else(|| error(decl.span, "conditional code binding requires initializer"))?;
            let pattern = this.pattern_code_producer(init, plain.ty)?;
            if pattern {
                this.pattern_code_binding_mode(&plain, None, true)?;
            } else if this.code_producer(init)?
                || plain
                    .ty
                    .is_some_and(|ty| matches!(ty.kind, H::ContextualExprType(..)))
            {
                this.code_binding(&plain, None, true)?;
            } else {
                this.try_any_code_declaration(&plain, init, None, true)?;
            }
            let condition = this.generator_when_condition(decl.guard)?;
            let bindings = pattern_bindings(&decl.pattern)?
                .into_values()
                .map(|id| {
                    (if let Some(code) = this.code_values.shared(&id).cloned() {
                        Some(CodeWitness::Expression(code))
                    } else {
                        this.pattern_codes
                            .shared(&id)
                            .cloned()
                            .map(CodeWitness::Pattern)
                    })
                    .map(|code| (id, code))
                    .ok_or_else(|| error(decl.span, "conditional code binding has no witness"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok((condition, bindings))
        })?;
        let failure = if self.checking_code_generator || condition == Some(false) {
            let otherwise = decl
                .otherwise
                .ok_or_else(|| error(decl.span, "conditional code binding requires else arm"))?;
            let failure = self.generator_scope(otherwise.span, |this| {
                this.generator_statement_with_result(otherwise, interface, depth + 1, loops)
            })?;
            if matches!(&failure, Control::Next)
                || matches!(&failure, Control::Abstract(flow) if flow.next)
            {
                return Err(error(
                    otherwise.span,
                    "generator let-else branch must diverge",
                ));
            }
            Some(failure)
        } else {
            None
        };
        if self.checking_code_generator || condition == Some(true) {
            for (id, code) in bindings {
                match code {
                    CodeWitness::Expression(code) => {
                        self.code_values.insert(id, code);
                    }
                    CodeWitness::Pattern(code) => {
                        self.pattern_codes.insert(id, code);
                    }
                }
                if decl.mutable {
                    self.immutable.remove(&id);
                } else {
                    self.immutable.insert(id);
                }
            }
        }
        match condition {
            Some(true) => Ok(Control::Next),
            Some(false) => failure.ok_or_else(|| {
                error(
                    decl.span,
                    "conditional code binding missing else branch result",
                )
            }),
            None if self.checking_code_generator => {
                let failure_flow = failure
                    .ok_or_else(|| {
                        error(
                            decl.span,
                            "conditional code binding missing else branch result",
                        )
                    })?
                    .flow();
                Ok(Control::Abstract(self.join_generator_flows(
                    Control::Next.flow(),
                    failure_flow,
                    decl.span,
                )?))
            }
            None => Err(error(
                decl.span,
                "generator binding guard requires a comptime boolean",
            )),
        }
    }

    fn generator_statement_block(
        &mut self,
        block: &hir::Block<'_>,
        interface: ResultInterface<'_>,
        depth: usize,
        loops: &mut Vec<n::LocalId>,
    ) -> Result<Control, Error> {
        self.generator_block_in_sequence(block, interface, depth, loops, &mut Default::default())
    }

    fn generator_block_in_sequence(
        &mut self,
        block: &hir::Block<'_>,
        interface: ResultInterface<'_>,
        depth: usize,
        loops: &mut Vec<n::LocalId>,
        sequence: &mut constants::SchemaSequence,
    ) -> Result<Control, Error> {
        let result = self.generator_scope(block.span, |this| {
            let mut result = Control::Next;
            for value in block.stmts.iter().chain(block.expr.into_iter()) {
                let control = this.generator_statement_in_sequence(
                    value,
                    interface,
                    depth + 1,
                    loops,
                    sequence,
                )?;
                if this.checking_code_generator {
                    result = this.sequence_generator_control(result, control, value.span)?;
                } else if !matches!(control, Control::Next) {
                    return Ok(control);
                }
            }
            Ok(result)
        })?;
        self.retain_visible_schema(sequence, block.span)?;
        Ok(result)
    }
}
