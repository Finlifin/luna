//! Field and associated-member checking lives outside the recursive expression
//! dispatcher so its temporaries do not inflate every signature dependency frame.
use super::*;

impl Checker<'_, '_> {
    fn projected_unit_variant(
        &mut self,
        expr: &Expr<'_>,
        ty: Term,
        name: &str,
        expected: Option<&Term>,
    ) -> Result<n::Expr, Error> {
        self.with_constructor_inputs(expr, ty, expr.span, |this, ty| {
            let value = this.enum_variant(&ty, name, expr.span)?;
            if let Some(expected) = expected {
                this.require(&value.ty, expected, expr.span)?;
            }
            Ok(value)
        })
    }

    /// A Type namespace can be supplied by a value, not only declaration syntax.
    /// Classification observes its domain; it neither completes the represented
    /// identity nor authorizes dropping the receiver's evaluation. Keep this
    /// separate from is_type_head, which also controls expression formation.
    pub(super) fn is_type_receiver(&mut self, value: &Expr<'_>) -> Result<bool, Error> {
        Ok(self.is_static_method_subject(value)
            || self.local_field_domain(value)? == Some(p(P::Type)))
    }

    /// Local Type values acquire their container identity during elaboration.
    /// Reuse the resolver's use-site candidate set, including access checks;
    /// ordinary value receivers must keep the field/method projection path.
    /// Hand the completed intermediate type back to this selection operation:
    /// discarding it makes type checking recursively re-elaborate every prefix.
    /// This evidence is local to the operation, not a cache across environments.
    fn local_type_receiver(
        &mut self,
        projection: &Expr<'_>,
        completed: &mut Option<Term>,
    ) -> Result<bool, Error> {
        if self
            .package
            .member_projections
            .contains_key(&projection.hir_id)
            || self
                .package
                .deferred_member_projections
                .contains_key(&projection.hir_id)
        {
            return Ok(false);
        }
        let H::Projection(base, _) = projection.kind else {
            return Ok(false);
        };
        self.required_steps = self
            .required_steps
            .checked_sub(1)
            .ok_or_else(|| error(projection.span, "type member receiver budget exhausted"))?;
        match base.kind {
            H::ResolvedLocal(_, binding) | H::ResolvedFnParam(_, binding) => {
                let binding = local(binding);
                Ok(self.locals.get(&binding) == Some(&p(P::Type))
                    || self
                        .generator_data
                        .get(&binding)
                        .and_then(Option::as_ref)
                        .is_some_and(|value| value.ty == p(P::Type)))
            }
            H::Projection(..) | H::NFApplication(..) => {
                // Resolve each intermediate type member with its own use-site
                // permissions. A value member cannot become a Type receiver.
                *completed = self
                    .projected_member_data(base)?
                    .map(|data| data.identity(base.span))
                    .transpose()?;
                if completed.is_none() && matches!(base.kind, H::Projection(..)) {
                    *completed = self.observed_projection_type(base)?;
                    if completed.is_none() && self.local_field_domain(base)? == Some(p(P::Type)) {
                        *completed = Some(self.type_expr(base)?);
                    }
                }
                Ok(completed.is_some())
            }
            H::Block(_) | H::If(..) | H::When(_) | H::Match(..) => {
                // Like a local Type receiver, this establishes only its domain.
                // Type positions complete its identity; expression positions
                // must retain the receiver's evaluation prefix instead.
                Ok(self.local_field_domain(base)? == Some(p(P::Type)))
            }
            _ => Ok(false),
        }
    }

    /// Spelling alone does not distinguish a data field from Type.vars.
    /// For computed receivers, prepare first and inspect the result domain.
    /// Only a Type-valued receiver is invoked here; data receivers are invoked
    /// later as part of the complete ordinary projection computation.
    pub(super) fn metatype_namespace_receiver(&mut self, base: &Expr<'_>) -> Result<bool, Error> {
        if let Some(domain) = self.local_field_domain(base)? {
            return if domain == p(P::Type) {
                self.type_expr(base).map(|ty| ty == p(P::Type))
            } else {
                Ok(false)
            };
        }
        if self.is_type_head(base) {
            return self.type_expr(base).map(|ty| ty == p(P::Type));
        }
        let prepared = self.prepare_required_expression(base, None, None, Vec::new(), false)?;
        if prepared.result_type != p(P::Type) {
            return Ok(false);
        }
        let (value, _) =
            self.invoke_required_publishing(prepared, Vec::new(), base.hir_id.owner, base.span)?;
        Ok(matches!(value, comptime_interpretor::Value::Type(ty) if ty == p(P::Type)))
    }

    pub(super) fn is_metatype_base(&self, expr: &Expr<'_>) -> bool {
        fn inner(checker: &Checker<'_, '_>, expr: &Expr<'_>, depth: usize) -> bool {
            if depth >= 16 {
                return false;
            }
            match &expr.kind {
                H::TyType => true,
                H::Builtin(name) => name.as_str() == "Type",
                H::ResolvedDef { def_id, .. } => checker
                    .package
                    .definition_owner(*def_id)
                    .is_some_and(|owner| {
                        if matches!(
                            checker.constants.get(&owner).map(|value| &value.kind),
                            Some(K::TypeValue(ty)) if *ty == p(P::Type)
                        ) {
                            return true;
                        }
                        checker
                            .package
                            .item(owner)
                            .is_some_and(|item| match &item.kind {
                                ItemKind::TypeAlias(rhs, clause_params, _)
                                    if clause_params.is_empty() =>
                                {
                                    inner(checker, rhs, depth + 1)
                                }
                                ItemKind::Const(_, rhs) => inner(checker, rhs, depth + 1),
                                _ => false,
                            })
                    }),
                _ => false,
            }
        }
        inner(self, expr, 0)
    }

    fn parse_type_predicate_qualifier(name: &str) -> Option<nir::TypeQualifier> {
        Some(match name {
            "is_optional" => nir::TypeQualifier::Optional,
            "is_error" | "is_error_result" => nir::TypeQualifier::ErrorResult,
            "is_effectful" => nir::TypeQualifier::Effectful,
            "is_closure" => nir::TypeQualifier::Closure,
            "is_lifted" => nir::TypeQualifier::Lifted,
            _ => return None,
        })
    }

    pub(super) fn syntactic_type_predicate_qualifier_with<'h>(
        expr: &Expr<'h>,
        is_metatype: &impl Fn(&Expr<'_>) -> bool,
    ) -> Option<(nir::TypeQualifier, &'h Expr<'h>)> {
        let H::Application(callee, args) = &expr.kind else {
            return None;
        };
        let H::Projection(namespace_expr, pred_name) = &callee.kind else {
            return None;
        };
        let H::Projection(base, namespace) = &namespace_expr.kind else {
            return None;
        };
        if namespace.name.as_str() != "predicates" || !is_metatype(base) {
            return None;
        }
        let [Arg::Positional(arg)] = *args else {
            return None;
        };
        let qualifier = Self::parse_type_predicate_qualifier(pred_name.name.as_str())?;
        Some((qualifier, *arg))
    }

    pub(super) fn type_predicate_qualifier_call<'h>(
        &mut self,
        expr: &'h Expr<'h>,
    ) -> Result<Option<(nir::TypeQualifier, &'h Expr<'h>)>, Error> {
        let H::Application(callee, args) = &expr.kind else {
            return Ok(None);
        };
        let H::Projection(namespace_expr, pred_name) = &callee.kind else {
            return Ok(None);
        };
        let H::Projection(base, namespace) = &namespace_expr.kind else {
            return Ok(None);
        };
        if namespace.name.as_str() != "predicates" {
            return Ok(None);
        }
        let Some(qualifier) = Self::parse_type_predicate_qualifier(pred_name.name.as_str()) else {
            return Ok(None);
        };
        if !self.is_metatype_namespace_receiver(base)? {
            return Ok(None);
        }
        let [Arg::Positional(arg)] = *args else {
            return Err(error(
                expr.span,
                format!(
                    "Type.predicates.{} requires exactly one positional Type argument",
                    pred_name.name
                ),
            ));
        };
        Ok(Some((qualifier, *arg)))
    }

    fn parse_type_predicate_kind(name: &str) -> Option<nir::TypeKind> {
        Some(match name {
            "is_bool" | "is_boolean" => nir::TypeKind::Boolean,
            "is_char" => nir::TypeKind::Char,
            "is_symbol" => nir::TypeKind::Symbol,
            "is_int" | "is_integer" => nir::TypeKind::Integer,
            "is_signed_int" | "is_signed_integer" => nir::TypeKind::SignedInteger,
            "is_unsigned_int" | "is_unsigned_integer" => nir::TypeKind::UnsignedInteger,
            "is_float" | "is_floating_point" => nir::TypeKind::FloatingPoint,
            "is_struct" => nir::TypeKind::Nominal(nir::NominalKind::Struct),
            "is_enum" => nir::TypeKind::Nominal(nir::NominalKind::Enum),
            "is_newtype" => nir::TypeKind::Nominal(nir::NominalKind::Newtype),
            "is_record" | "is_anonymous_record" => nir::TypeKind::Record,
            "is_union" => nir::TypeKind::Union,
            "is_module" => nir::TypeKind::Module,
            "is_tuple" => nir::TypeKind::Tuple,
            "is_pointer" => nir::TypeKind::Pointer,
            "is_fn" | "is_function" => nir::TypeKind::Function,
            _ => return None,
        })
    }

    pub(super) fn syntactic_type_predicate_kind_with<'h>(
        expr: &Expr<'h>,
        is_metatype: &impl Fn(&Expr<'_>) -> bool,
    ) -> Option<(nir::TypeKind, &'h Expr<'h>)> {
        let H::Application(callee, args) = &expr.kind else {
            return None;
        };
        let H::Projection(namespace_expr, pred_name) = &callee.kind else {
            return None;
        };
        let H::Projection(base, namespace) = &namespace_expr.kind else {
            return None;
        };
        if namespace.name.as_str() != "predicates" || !is_metatype(base) {
            return None;
        }
        let [Arg::Positional(arg)] = *args else {
            return None;
        };
        let kind = Self::parse_type_predicate_kind(pred_name.name.as_str())?;
        Some((kind, *arg))
    }

    pub(super) fn type_predicate_kind_call<'h>(
        &mut self,
        expr: &'h Expr<'h>,
    ) -> Result<Option<(nir::TypeKind, &'h Expr<'h>)>, Error> {
        let H::Application(callee, args) = &expr.kind else {
            return Ok(None);
        };
        let H::Projection(namespace_expr, pred_name) = &callee.kind else {
            return Ok(None);
        };
        let H::Projection(base, namespace) = &namespace_expr.kind else {
            return Ok(None);
        };
        if namespace.name.as_str() != "predicates" {
            return Ok(None);
        }
        if !self.is_metatype_namespace_receiver(base)? {
            return Ok(None);
        }
        if matches!(
            pred_name.name.as_str(),
            "is_not_sized" | "eq" | "has_field" | "FieldType"
        ) || Self::parse_type_predicate_qualifier(pred_name.name.as_str()).is_some()
        {
            return Ok(None);
        }
        let Some(kind) = Self::parse_type_predicate_kind(pred_name.name.as_str()) else {
            return Err(error(
                pred_name.span,
                format!("unsupported Type.predicates predicate `{}`", pred_name.name),
            ));
        };
        let [Arg::Positional(arg)] = *args else {
            return Err(error(
                expr.span,
                format!(
                    "Type.predicates.{} requires exactly one positional Type argument",
                    pred_name.name
                ),
            ));
        };
        Ok(Some((kind, *arg)))
    }

    pub(super) fn syntactic_type_predicate_not_sized_with<'h>(
        expr: &Expr<'h>,
        is_metatype: &impl Fn(&Expr<'_>) -> bool,
    ) -> Option<&'h Expr<'h>> {
        let H::Application(callee, args) = &expr.kind else {
            return None;
        };
        let H::Projection(namespace_expr, pred_name) = &callee.kind else {
            return None;
        };
        let H::Projection(base, namespace) = &namespace_expr.kind else {
            return None;
        };
        if namespace.name.as_str() != "predicates"
            || pred_name.name.as_str() != "is_not_sized"
            || !is_metatype(base)
        {
            return None;
        }
        let [Arg::Positional(arg)] = *args else {
            return None;
        };
        Some(*arg)
    }

    pub(super) fn type_predicate_not_sized_call<'h>(
        &mut self,
        expr: &'h Expr<'h>,
    ) -> Result<Option<&'h Expr<'h>>, Error> {
        let H::Application(callee, args) = &expr.kind else {
            return Ok(None);
        };
        let H::Projection(namespace_expr, pred_name) = &callee.kind else {
            return Ok(None);
        };
        let H::Projection(base, namespace) = &namespace_expr.kind else {
            return Ok(None);
        };
        if namespace.name.as_str() != "predicates" || pred_name.name.as_str() != "is_not_sized" {
            return Ok(None);
        }
        if !self.is_metatype_namespace_receiver(base)? {
            return Ok(None);
        }
        let [Arg::Positional(arg)] = *args else {
            return Err(error(
                expr.span,
                "Type.predicates.is_not_sized requires exactly one positional Type argument",
            ));
        };
        Ok(Some(*arg))
    }

    pub(super) fn syntactic_type_predicate_pair_with<'h>(
        expr: &Expr<'h>,
        pred: &str,
        is_metatype: &impl Fn(&Expr<'_>) -> bool,
    ) -> Option<(&'h Expr<'h>, &'h Expr<'h>)> {
        let H::Application(callee, args) = &expr.kind else {
            return None;
        };
        let H::Projection(namespace_expr, pred_name) = &callee.kind else {
            return None;
        };
        let H::Projection(base, namespace) = &namespace_expr.kind else {
            return None;
        };
        if namespace.name.as_str() != "predicates"
            || pred_name.name.as_str() != pred
            || !is_metatype(base)
        {
            return None;
        }
        let [Arg::Positional(first), Arg::Positional(second)] = *args else {
            return None;
        };
        Some((*first, *second))
    }

    fn type_predicate_pair_call<'h>(
        &mut self,
        expr: &'h Expr<'h>,
        pred: &str,
        error_msg: &str,
    ) -> Result<Option<(&'h Expr<'h>, &'h Expr<'h>)>, Error> {
        let H::Application(callee, args) = &expr.kind else {
            return Ok(None);
        };
        let H::Projection(namespace_expr, pred_name) = &callee.kind else {
            return Ok(None);
        };
        let H::Projection(base, namespace) = &namespace_expr.kind else {
            return Ok(None);
        };
        if namespace.name.as_str() != "predicates" || pred_name.name.as_str() != pred {
            return Ok(None);
        }
        if !self.is_metatype_namespace_receiver(base)? {
            return Ok(None);
        }
        let [Arg::Positional(first), Arg::Positional(second)] = *args else {
            return Err(error(expr.span, error_msg));
        };
        Ok(Some((*first, *second)))
    }

    pub(super) fn type_predicate_eq_call<'h>(
        &mut self,
        expr: &'h Expr<'h>,
    ) -> Result<Option<(&'h Expr<'h>, &'h Expr<'h>)>, Error> {
        self.type_predicate_pair_call(
            expr,
            "eq",
            "Type.predicates.eq requires exactly two positional Type arguments",
        )
    }

    pub(super) fn type_predicate_has_field_call<'h>(
        &mut self,
        expr: &'h Expr<'h>,
    ) -> Result<Option<(&'h Expr<'h>, &'h Expr<'h>)>, Error> {
        self.type_predicate_pair_call(
            expr,
            "has_field",
            "Type.predicates.has_field requires (Type, Symbol) positional arguments",
        )
    }

    pub(super) fn type_predicate_field_type_call<'h>(
        &mut self,
        expr: &'h Expr<'h>,
    ) -> Result<Option<(&'h Expr<'h>, &'h Expr<'h>)>, Error> {
        self.type_predicate_pair_call(
            expr,
            "FieldType",
            "Type.predicates.FieldType requires (Type, Symbol) positional arguments",
        )
    }

    /// Parse a mathematical `Integer` difference term (`x + c` or `c`) for PTC A12 `IntLe`.
    /// Machine integer parameters and runtime expressions are strictly excluded.
    pub(super) fn parse_ptc_integer_term(
        &self,
        expr: &Expr<'_>,
        depth: usize,
    ) -> Option<nir::IntegerTerm> {
        if depth >= 64 {
            return None;
        }
        match &expr.kind {
            H::Lit(hir::Lit {
                kind: hir::LitKind::Integer(spelling),
                ..
            }) => {
                let mut budget = comptime_runtime::Budget::default();
                let value = comptime_runtime::Integer::parse_literal(spelling, &mut budget)
                    .ok()?
                    .to_i128()
                    .ok()?;
                Some(nir::IntegerTerm::constant(value))
            }
            H::Unary(UnOp::Neg, inner) => {
                let inner = self.parse_ptc_integer_term(inner, depth + 1)?;
                if inner.variable.is_some() {
                    return None;
                }
                inner.offset.checked_neg().map(nir::IntegerTerm::constant)
            }
            H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id) => {
                let binding = local(*id);
                if let Some((Term::Integer(int), _)) = self.input_facts.value_identity(&binding) {
                    return int.to_i128().ok().map(nir::IntegerTerm::constant);
                }
                if self.immutable.contains(&binding)
                    && let Some(Some(known)) = self.generator_data.get(&binding)
                {
                    return match &known.kind {
                        K::ComptimeValue(Term::Integer(int)) => {
                            int.to_i128().ok().map(nir::IntegerTerm::constant)
                        }
                        K::Literal(n::Literal::Integer(spelling)) => {
                            let mut budget = comptime_runtime::Budget::default();
                            comptime_runtime::Integer::parse_literal(spelling, &mut budget)
                                .ok()?
                                .to_i128()
                                .ok()
                                .map(nir::IntegerTerm::constant)
                        }
                        K::Literal(n::Literal::SignedInteger(value)) => {
                            i128::try_from(*value).ok().map(nir::IntegerTerm::constant)
                        }
                        K::Literal(n::Literal::UnsignedInteger(value)) => {
                            i128::try_from(*value).ok().map(nir::IntegerTerm::constant)
                        }
                        _ => None,
                    };
                }
                None
            }
            H::ResolvedClauseParam(_, id) => {
                let declaration = DeclarationId {
                    package: semantic_package(&self.package_identities, id.pkg),
                    local: id.index,
                };
                if self.trait_input_domain(declaration) == Some(p(P::Integer)) {
                    Some(nir::IntegerTerm::variable(declaration, 0))
                } else {
                    None
                }
            }
            H::Binary(BinOp::Add, left, right) => {
                let left = self.parse_ptc_integer_term(left, depth + 1)?;
                let right = self.parse_ptc_integer_term(right, depth + 1)?;
                let variable = match (left.variable, right.variable) {
                    (None, None) => None,
                    (Some(id), None) | (None, Some(id)) => Some(id),
                    (Some(_), Some(_)) => return None,
                };
                let offset = left.offset.checked_add(right.offset)?;
                Some(nir::IntegerTerm { variable, offset })
            }
            H::Binary(BinOp::Sub, left, right) => {
                let left = self.parse_ptc_integer_term(left, depth + 1)?;
                let right = self.parse_ptc_integer_term(right, depth + 1)?;
                let variable = match (left.variable, right.variable) {
                    (None, None) => None,
                    (Some(id), None) => Some(id),
                    (Some(a), Some(b)) if a == b => None,
                    _ => return None,
                };
                let offset = left.offset.checked_sub(right.offset)?;
                Some(nir::IntegerTerm { variable, offset })
            }
            _ => None,
        }
    }

    pub(super) fn ptc_integer_comparison(&self, expr: &Expr<'_>) -> Option<n::TypePredicate> {
        let H::Binary(op, left, right) = &expr.kind else {
            return None;
        };
        if !matches!(
            op,
            BinOp::Le | BinOp::Lt | BinOp::Ge | BinOp::Gt | BinOp::Eq | BinOp::Ne
        ) {
            return None;
        }
        let a = self.parse_ptc_integer_term(left, 0)?;
        let b = self.parse_ptc_integer_term(right, 0)?;
        Some(match op {
            BinOp::Le => n::TypePredicate::IntLe(a, b),
            BinOp::Ge => n::TypePredicate::IntLe(b, a),
            BinOp::Lt => n::TypePredicate::Not(Box::new(n::TypePredicate::IntLe(b, a))),
            BinOp::Gt => n::TypePredicate::Not(Box::new(n::TypePredicate::IntLe(a, b))),
            BinOp::Eq => n::TypePredicate::And(vec![
                n::TypePredicate::IntLe(a.clone(), b.clone()),
                n::TypePredicate::IntLe(b, a),
            ]),
            BinOp::Ne => n::TypePredicate::Not(Box::new(n::TypePredicate::And(vec![
                n::TypePredicate::IntLe(a.clone(), b.clone()),
                n::TypePredicate::IntLe(b, a),
            ]))),
            _ => unreachable!(),
        })
    }

    pub(super) fn type_layout_query_call<'h>(
        &mut self,
        expr: &'h Expr<'h>,
    ) -> Result<Option<(nir::TypeLayoutQuery, &'h Expr<'h>, Option<&'h Expr<'h>>)>, Error> {
        let H::Application(callee, args) = &expr.kind else {
            return Ok(None);
        };
        let H::Projection(base, method) = &callee.kind else {
            return Ok(None);
        };
        let query = match method.name.as_str() {
            "size_of" => nir::TypeLayoutQuery::SizeOf,
            "align_of" => nir::TypeLayoutQuery::AlignOf,
            "stride_of" => nir::TypeLayoutQuery::StrideOf,
            "bit_width_of" => nir::TypeLayoutQuery::BitWidthOf,
            "field_offset_of" => nir::TypeLayoutQuery::FieldOffset,
            "variant_tag_offset_of" => nir::TypeLayoutQuery::VariantTagOffset,
            "has_niche" => nir::TypeLayoutQuery::HasNiche,
            "needs_drop" => nir::TypeLayoutQuery::NeedsDrop,
            _ => return Ok(None),
        };
        if !self.is_metatype_namespace_receiver(base)? {
            return Ok(None);
        }
        if query == nir::TypeLayoutQuery::FieldOffset {
            let [Arg::Positional(subject), Arg::Positional(field)] = *args else {
                return Err(error(
                    expr.span,
                    "Type.field_offset_of requires exactly two positional arguments (Type, Symbol)",
                ));
            };
            return Ok(Some((query, *subject, Some(*field))));
        }
        let [Arg::Positional(arg)] = *args else {
            return Err(error(
                expr.span,
                format!(
                    "Type.{} requires exactly one positional Type argument",
                    method.name
                ),
            ));
        };
        Ok(Some((query, *arg, None)))
    }

    pub(super) fn is_metatype_namespace_receiver(
        &mut self,
        base: &Expr<'_>,
    ) -> Result<bool, Error> {
        if self.is_metatype_base(base) {
            Ok(true)
        } else if let Some(domain) = self.local_field_domain(base)? {
            Ok(domain == p(P::Type) && self.type_expr(base)? == p(P::Type))
        } else if self.is_type_head(base) {
            Ok(self.type_expr(base)? == p(P::Type))
        } else if self.runtime_value_context() && !matches!(base.kind, H::ResolvedDef { .. }) {
            Ok(false)
        } else {
            self.metatype_namespace_receiver(base)
        }
    }

    /// Classify a data-field path by local or comptime call result domains,
    /// without interpreting its values. This only disambiguates builtin namespace
    /// syntax; ordinary projection still performs the actual field checks.
    pub(super) fn local_field_domain(&mut self, expr: &Expr<'_>) -> Result<Option<Term>, Error> {
        let mut root = expr;
        let mut fields = Vec::new();
        while let H::Projection(base, field) = root.kind {
            self.required_steps = self
                .required_steps
                .checked_sub(1)
                .ok_or_else(|| error(expr.span, "field domain observation budget exhausted"))?;
            if fields.len() >= 128 {
                return Ok(None);
            }
            fields.push(field.name);
            root = base;
        }
        let call_domain;
        let domain = match root.kind {
            H::ResolvedLocal(_, binding) | H::ResolvedFnParam(_, binding) => {
                self.locals.get(&local(binding))
            }
            H::Application(..) | H::ExtendedApplication(..) => {
                call_domain = self.comptime_call_result(root)?;
                call_domain.as_ref()
            }
            H::NFApplication(..) | H::Block(_) | H::If(..) | H::When(_) | H::Match(..) => {
                // Discover only the checked domain. The speculative branch
                // never publishes local storage, captures or control evidence,
                // and no invocation is performed to classify this receiver.
                // Keep the caller's phase: classifying a runtime value must
                // not demand a comptime invocation. A Type result still goes
                // through required evaluation when its identity is needed.
                call_domain = self
                    .checking_attempt(root.span, true, CheckingDisposition::Probe, |checker| {
                        checker.expr(root, None)
                    })?
                    .map(|checked| checked.ty);
                call_domain.as_ref()
            }
            _ => None,
        };
        let Some(domain) = domain else {
            return Ok(None);
        };
        let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let before = fuel;
        let charged = nir::type_computations::charge_term(domain, &mut fuel);
        self.required_steps -= (before - fuel) as u64;
        charged.map_err(|e| error(expr.span, e.to_string()))?;
        let mut domain = domain.clone();
        for name in fields.into_iter().rev() {
            let shape = self.structural_type(&domain, expr.span)?;
            domain = match &shape {
                Term::Record(fields) => {
                    let Some((_, field)) = fields.iter().find(|(field, _)| field == name.as_str())
                    else {
                        return Ok(None);
                    };
                    self.copy_alias_type(field, expr.span)?
                }
                Term::Nominal {
                    declaration,
                    arguments,
                } => {
                    self.ensure_nominal_type(&shape, expr.span)?;
                    let Some(definition) = self.structs.get(declaration) else {
                        return Ok(None);
                    };
                    let Some((_, field)) = definition
                        .fields
                        .iter()
                        .find(|(field, _)| field == name.as_str())
                    else {
                        return Ok(None);
                    };
                    self.instantiate_declaration_type(
                        field,
                        &definition.type_parameters,
                        &definition.parameter_types,
                        arguments,
                        expr.span,
                    )?
                }
                // Type-valued intermediate expressions may select members,
                // constants or metatype namespaces. Leave those to type_expr.
                _ => return Ok(None),
            };
        }
        Ok(Some(domain))
    }

    /// Only inspect a field/list path rooted in an available observed local. Source
    /// calls, dereferences and computed receivers keep their ordinary required
    /// invocation path; discovering a container must not run a producer twice.
    pub(super) fn observed_projection_type(
        &mut self,
        expr: &Expr<'_>,
    ) -> Result<Option<Term>, Error> {
        if !matches!(expr.kind, H::Projection(..) | H::Index(..)) {
            return Ok(None);
        }
        let mut root = expr;
        while let H::Projection(base, _) | H::Index(base, _) = root.kind {
            self.required_steps = self
                .required_steps
                .checked_sub(1)
                .ok_or_else(|| error(expr.span, "field type observation budget exhausted"))?;
            root = base;
        }
        let H::ResolvedLocal(_, binding) = root.kind else {
            return Ok(None);
        };
        if !self.locals.contains_key(&local(binding))
            || self.locals.get(&local(binding)) == Some(&p(P::Type))
            || !self.input_facts.partial.contains_key(&local(binding))
        {
            return Ok(None);
        }
        let value = self.expr(expr, None)?;
        // Observations prove a result identity, not permission to discard
        // execution. Only a local projection chain with statically known
        // indices can bypass required invocation; protocol calls cannot.
        let mut base = &value;
        loop {
            self.required_steps = self
                .required_steps
                .checked_sub(1)
                .ok_or_else(|| error(expr.span, "type projection observation budget exhausted"))?;
            match &base.kind {
                K::Field { value, .. } | K::AnonymousField { value, .. } => base = value,
                K::TypeListIndex(value, index) => {
                    let known = self.with_observation_budget(expr.span, |this, budget| {
                        this.normal_input_hint(index, budget)
                    })?;
                    if !matches!(known, Some(Term::Integer(_))) {
                        return Ok(None);
                    }
                    base = value;
                }
                K::Local(_) => break,
                _ => return Ok(None),
            }
        }
        self.observed_expression_type(&value, expr.span)
    }

    pub(super) fn projected_constant_owner(
        &mut self,
        expr: &Expr<'_>,
    ) -> Result<Option<OwnerId>, Error> {
        self.projected_owner_matching(expr, |kind| matches!(kind, ItemKind::Const(..)))
    }

    pub(super) fn projected_static_owner(
        &mut self,
        expr: &Expr<'_>,
    ) -> Result<Option<OwnerId>, Error> {
        self.projected_owner_matching(expr, |kind| matches!(kind, ItemKind::Static(..)))
    }

    fn projected_owner_matching(
        &mut self,
        expr: &Expr<'_>,
        predicate: fn(&ItemKind<'_>) -> bool,
    ) -> Result<Option<OwnerId>, Error> {
        let H::Projection(base, _) = expr.kind else {
            return Ok(None);
        };
        let mut completed_subject = None;
        let local_receiver = self.local_type_receiver(expr, &mut completed_subject)?;
        if completed_subject.is_none() && !self.type_member_base(base)? {
            return Ok(None);
        }
        let selected =
            if let Some(definition) = self.package.member_projections.get(&expr.hir_id).copied() {
                Some(definition)
            } else if let Some(candidates) = self
                .package
                .deferred_member_projections
                .get(&expr.hir_id)
                .or_else(|| {
                    local_receiver
                        .then(|| self.package.member_access.get(&expr.hir_id))
                        .flatten()
                })
                .cloned()
            {
                let Term::Nominal {
                    declaration: parent,
                    ..
                } = (match completed_subject.take() {
                    Some(subject) => subject,
                    None => self.type_expr(base)?,
                })
                else {
                    return Ok(None);
                };
                candidates.iter().find_map(|(container, member)| {
                    let owner = self.package.definition_owner(*container)?;
                    (declaration(self.package, &self.package_identities, owner) == parent)
                        .then_some(*member)
                })
            } else {
                return Ok(None);
            };
        let Some(definition) = selected else {
            return Ok(None);
        };
        let Some(owner) = self.package.definition_owner(definition) else {
            return Ok(None);
        };
        if !self
            .package
            .item(owner)
            .is_some_and(|item| predicate(&item.kind))
        {
            return Ok(None);
        }
        // Even a constant independent of the container's parameters cannot
        // bypass the formation check on an explicitly supplied container.
        if self.package.member_projections.contains_key(&expr.hir_id) {
            self.type_expr(base)?;
        }
        Ok(Some(owner))
    }

    pub(super) fn type_member_base(&mut self, mut base: &Expr<'_>) -> Result<bool, Error> {
        loop {
            if matches!(base.kind, H::Projection(..))
                && self.local_field_domain(base)? == Some(p(P::Type))
            {
                return Ok(true);
            }
            match base.kind {
                H::Projection(inner, _) | H::NFApplication(inner, _) => base = inner,
                H::Application(..) | H::ExtendedApplication(..) => {
                    return self.completed_type_call(base);
                }
                _ => return Ok(true),
            }
        }
    }

    fn completed_type_call(&mut self, base: &Expr<'_>) -> Result<bool, Error> {
        Ok(self.comptime_call_result(base)? == Some(p(P::Type)))
    }

    fn comptime_call_result(&mut self, base: &Expr<'_>) -> Result<Option<Term>, Error> {
        let Some(domain) = self.declared_comptime_call_result(base)? else {
            return Ok(None);
        };
        let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let before = fuel;
        let dependent = nir::type_computations::has_rigid_parameters_bounded(&domain, &mut fuel);
        self.required_steps -= (before - fuel) as u64;
        if !dependent.map_err(|failure| error(base.span, failure.to_string()))? {
            return Ok(Some(domain));
        }
        // The declared result is still in the callee's telescope. Check the
        // call in the current phase to instantiate it, without constructing a
        // required invocation or trying to capture unexecuted local values.
        // The ordinary projection retains the producer and its effects.
        Ok(self
            .checking_attempt(base.span, true, CheckingDisposition::Probe, |checker| {
                checker.expr(base, None)
            })?
            .map(|checked| checked.ty))
    }

    pub(super) fn declared_comptime_call_result(
        &mut self,
        base: &Expr<'_>,
    ) -> Result<Option<Term>, Error> {
        fn copy_result(ty: &Term, remaining: &mut u64, span: Span) -> Result<Option<Term>, Error> {
            let Term::Function { result, .. } = ty.callable_signature() else {
                return Ok(None);
            };
            let mut fuel = usize::try_from(*remaining).unwrap_or(usize::MAX);
            let before = fuel;
            let charged = nir::type_computations::charge_term(result, &mut fuel);
            *remaining -= (before - fuel) as u64;
            charged.map_err(|failure| error(span, failure.to_string()))?;
            Ok(Some((**result).clone()))
        }
        let (H::Application(head, _) | H::ExtendedApplication(head, _)) = base.kind else {
            return Ok(None);
        };
        let head = if let H::NFApplication(head, _) = head.kind {
            head
        } else {
            head
        };
        if let H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id) = head.kind {
            let id = local(id);
            let ty = self
                .generator_data
                .get(&id)
                .and_then(|value| value.as_ref())
                .map(|value| value.ty.clone())
                .or_else(|| self.locals.get(&id).cloned())
                .or_else(|| self.signature_comptime_input(id).map(|(_, ty)| ty));
            return match ty.filter(|ty| ty.is_comptime_callable()) {
                Some(ty) => copy_result(&ty, &mut self.required_steps, base.span),
                None => Ok(None),
            };
        }
        let def_id = match head.kind {
            H::ResolvedDef { def_id, .. } => def_id,
            H::Projection(container, _) => {
                if let Some(def_id) = self.package.member_projections.get(&head.hir_id).copied() {
                    def_id
                } else if let Some(candidates) = self
                    .package
                    .deferred_member_projections
                    .get(&head.hir_id)
                    .cloned()
                {
                    if !self.type_member_base(container)? {
                        return Ok(None);
                    }
                    let Term::Nominal {
                        declaration: parent,
                        ..
                    } = self.type_expr(container)?
                    else {
                        return Ok(None);
                    };
                    let Some(member) = candidates.iter().find_map(|(container, member)| {
                        let owner = self.package.definition_owner(*container)?;
                        (declaration(self.package, &self.package_identities, owner) == parent)
                            .then_some(*member)
                    }) else {
                        return Ok(None);
                    };
                    member
                } else {
                    return Ok(None);
                }
            }
            _ => return Ok(None),
        };
        let Some(owner) = self.package.definition_owner(def_id) else {
            return Ok(None);
        };
        if self
            .package
            .item(owner)
            .is_some_and(|item| matches!(item.kind, ItemKind::Const(..)))
        {
            let value = if self.is_build_context(owner) {
                self.build_context_value(base, owner)?
            } else {
                self.constant_value(owner, base.span)?
            };
            return if value.ty.is_comptime_callable() {
                copy_result(&value.ty, &mut self.required_steps, base.span)
            } else {
                Ok(None)
            };
        }
        if !self.package.item(owner).is_some_and(|item| matches!(&item.kind, ItemKind::Fn(sig, _) | ItemKind::FnDeclaration(sig) if sig.modifiers.is_comptime)) {
            return Ok(None);
        }
        self.ensure_signature(owner, base.span)?;
        match self
            .signatures
            .get(&owner)
            .or_else(|| self.interface_signatures.get(&owner))
        {
            Some(ty) => copy_result(ty, &mut self.required_steps, base.span),
            None => Ok(None),
        }
    }

    pub(super) fn instantiate_formation_environment(
        &self,
        predicate: &n::TypePredicate,
        environment: &DeclarationBindings<Term>,
        span: Span,
    ) -> Result<n::TypePredicate, Error> {
        if environment.is_empty() {
            return Ok(predicate.clone());
        }
        let parameters: Vec<_> = environment.keys().copied().collect();
        let arguments: Vec<_> = environment.values().cloned().collect();
        self.input_substitution(&parameters, &arguments, self.context.scope())
            .and_then(|substitution| substitution.instantiate_predicate(predicate))
            .map_err(|e| error(span, e.to_string()))
    }

    pub(super) fn projected_member_data(
        &mut self,
        expr: &Expr<'_>,
    ) -> Result<Option<CompletedType>, Error> {
        self.with_projected_type_member(expr, |checker, owner, mut arguments| {
            checker.check_type_application(owner, &arguments, expr.span)?;
            match &checker.package.item(owner).unwrap().kind {
                ItemKind::TypeAlias(value, ..) => {
                    checker.completed_alias(owner, value, &arguments, expr.span)
                }
                ItemKind::Newtype(..) | ItemKind::Struct(_) | ItemKind::Enum(_) => {
                    arguments.extend(checker.nominal_capture_arguments(owner, expr.span)?);
                    Ok(CompletedType::Identity(Term::Nominal {
                        declaration: declaration(
                            checker.package,
                            &checker.package_identities,
                            owner,
                        ),
                        arguments,
                    }))
                }
                _ => unreachable!(),
            }
        })
    }

    pub(super) fn projected_member_expression(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
    ) -> Result<Option<n::Expr>, Error> {
        let (projection, supplied) = match &expr.kind {
            H::NFApplication(head, arguments) => (*head, *arguments),
            H::Projection(..) => (expr, &[][..]),
            _ => return Ok(None),
        };
        let H::Projection(base, _) = projection.kind else {
            return Ok(None);
        };
        if !self.type_member_base(base)? {
            return Ok(None);
        }
        // Expression elaboration still needs the container's preparation code;
        // a completed logical Type cannot replace that evaluation prefix.
        let mut receiver_type = None;
        // A local Type root permits a staged constructor chain. Do not probe
        // arbitrary value-field chains: speculative expression checking could
        // repeat comptime work before the ordinary projection path runs.
        let mut root = projection;
        loop {
            match root.kind {
                H::Projection(inner, _)
                    if matches!(inner.kind, H::Projection(..) | H::NFApplication(..)) =>
                {
                    root = inner;
                }
                H::NFApplication(head, _) => root = head,
                _ => break,
            }
        }
        let local_receiver = self.local_type_receiver(root, &mut receiver_type)?;
        let (member, prepared) = if let Some(candidates) = self
            .package
            .deferred_member_projections
            .get(&projection.hir_id)
            .or_else(|| {
                local_receiver
                    .then(|| self.package.member_access.get(&projection.hir_id))
                    .flatten()
            })
            .cloned()
        {
            let Some((parent_id, receiver)) = self.prepared_nominal_receiver(base)? else {
                return Ok(None);
            };
            let selected = candidates.iter().find_map(|(container, member)| {
                let parent = self.package.definition_owner(*container)?;
                (declaration(self.package, &self.package_identities, parent) == parent_id)
                    .then_some((*member, parent))
            });
            let Some((member, parent)) = selected else {
                return Ok(None);
            };
            let (instance, arguments) = self.expose_nominal_inputs(parent, receiver, base.span)?;
            (member, Some((parent, instance, arguments)))
        } else {
            let Some(member) = self
                .package
                .member_projections
                .get(&projection.hir_id)
                .copied()
            else {
                return Ok(None);
            };
            (member, None)
        };
        let Some(owner) = self.package.definition_owner(member) else {
            return Ok(None);
        };
        if !matches!(
            self.package.item(owner).unwrap().kind,
            ItemKind::TypeAlias(..)
                | ItemKind::Newtype(..)
                | ItemKind::Struct(_)
                | ItemKind::Enum(_)
                | ItemKind::Const(..)
        ) {
            return Ok(None);
        }
        let constant = matches!(self.package.item(owner).unwrap().kind, ItemKind::Const(..));
        if constant && !supplied.is_empty() {
            return Err(error(
                expr.span,
                "constant member does not accept type arguments",
            ));
        }
        let (parent, instance, arguments) = if let Some(prepared) = prepared {
            prepared
        } else if !matches!(base.kind, H::NFApplication(head, _) if matches!(head.kind, H::ResolvedDef { .. }))
        {
            let Some((parent_id, receiver)) = self.prepared_nominal_receiver(base)? else {
                return Ok(None);
            };
            let Some(parent) = self.self_containers.get(&owner).copied() else {
                return Ok(None);
            };
            if declaration(self.package, &self.package_identities, parent) != parent_id {
                return Err(error(base.span, "type member container identity mismatch"));
            }
            let (instance, arguments) = self.expose_nominal_inputs(parent, receiver, base.span)?;
            (parent, instance, arguments)
        } else {
            let H::NFApplication(head, inputs) = base.kind else {
                unreachable!()
            };
            let H::ResolvedDef { def_id, .. } = head.kind else {
                unreachable!()
            };
            let parent = self
                .package
                .definition_owner(def_id)
                .ok_or_else(|| error(base.span, "type member container declaration is missing"))?;
            let (instance, arguments) = if let Some(value) =
                self.contextual_nominal_expression(parent, inputs, base.span, Some(&p(P::Type)))?
            {
                self.expose_nominal_inputs(parent, value, base.span)?
            } else {
                self.prepared_type_instance(parent, inputs, base.span, Some(&p(P::Type)))?
            };
            (parent, instance, arguments)
        };
        let mut parameters = self.type_parameters[&parent].clone();
        parameters.extend(self.nominal_captures(parent, expr.span)?);
        if constant && self.runtime_value_context() {
            // Closed nullary nominal containers already formed as a literal
            // TypeValue (or formed nullary NominalType, optionally wrapped in
            // an empty Block from a transparent typealias) require no comptime
            // VM evaluation or argument binding.
            let is_closed_nullary_nominal = {
                let mut cursor = &instance;
                while let K::Block {
                    statements,
                    result: Some(inner),
                } = &cursor.kind
                {
                    if !statements.is_empty() {
                        break;
                    }
                    cursor = inner;
                }
                match &cursor.kind {
                    K::TypeValue(Term::Nominal { arguments, .. }) => arguments.is_empty(),
                    K::NominalType {
                        declaration,
                        arguments,
                        preparations,
                        ..
                    } => {
                        let kind = self.package.item(parent).and_then(|item| match item.kind {
                            ItemKind::Struct(_) => Some(nir::NominalKind::Struct),
                            ItemKind::Enum(_) => Some(nir::NominalKind::Enum),
                            ItemKind::Newtype(..) => Some(nir::NominalKind::Newtype),
                            _ => None,
                        });
                        arguments.is_empty()
                            && preparations.is_empty()
                            && kind.is_some_and(|kind| {
                                self.declared_theory
                                    .formed_nullary_nominals()
                                    .contains(kind, *declaration)
                            })
                    }
                    _ => false,
                }
            };
            let arguments = if parameters.is_empty()
                && self.interfaces_ready
                && self.initializer_substitution().is_none()
                && is_closed_nullary_nominal
            {
                Vec::new()
            } else {
                // Formation belongs to comptime; only the Splice result may enter
                // runtime storage. Reuse the already checked container expression.
                let prepared = self.prepare_required_expression(
                    base,
                    Some(&p(P::Type)),
                    Some(instance),
                    Vec::new(),
                    false,
                )?;
                let (value, _) = self.invoke_required_publishing(
                    prepared,
                    Vec::new(),
                    base.hir_id.owner,
                    base.span,
                )?;
                let comptime_interpretor::Value::Type(Term::Nominal { arguments, .. }) = value
                else {
                    return Err(error(
                        base.span,
                        "constant member container is not a completed nominal type",
                    ));
                };
                arguments
            };
            if parameters.len() != arguments.len() {
                return Err(error(
                    base.span,
                    "type member container argument count mismatch",
                ));
            }
            let saved_substitution = self.alias_substitution.clone();
            self.alias_substitution.extend(
                parameters
                    .iter()
                    .copied()
                    .zip(arguments.into_iter().map(std::sync::Arc::new)),
            );
            let H::Projection(_, field) = projection.kind else {
                unreachable!()
            };
            let definition = Expr {
                kind: H::ResolvedDef {
                    name: field.name,
                    has_clause_param: false,
                    def_id: member,
                },
                ..expr.clone()
            };
            let result = self.expr(&definition, expected).map(Some);
            self.alias_substitution = saved_substitution;
            return result;
        }
        if parameters.len() != arguments.len() {
            return Err(error(
                base.span,
                "type member container argument count mismatch",
            ));
        }
        let saved_substitution = self.alias_substitution.clone();
        let saved_bindings = self.alias_value_bindings.clone();
        let saved_normal_bindings = self.normal_default_bindings.clone();
        let saved_locals = self.locals.clone();
        let saved_context = self.context.clone();
        let result = (|| {
            // Explicit member arguments belong to the caller's environment;
            // only defaults and the member body see the selected container.
            // Prepared parent values live in locals. Recover only structural
            // evidence from their initializers, without invoking input code.
            let mut known_parent = BTreeMap::new();
            let mut budget = comptime_runtime::Budget {
                steps: usize::try_from(self.required_steps).unwrap_or(usize::MAX),
                max_limbs: 4096,
            };
            let before = budget.steps;
            let observed = if let K::Block { statements, .. } = &instance.kind {
                self.observe_input_prefix_in(
                    statements,
                    &mut known_parent,
                    &mut BTreeSet::new(),
                    &mut budget,
                )
            } else {
                Ok(())
            };
            self.required_steps -= (before - budget.steps) as u64;
            observed.map_err(|failure| {
                error(
                    base.span,
                    format!("parent input observation failed: {failure}"),
                )
            })?;
            let (mut statements, instance_body) = match instance.kind {
                K::Block {
                    statements,
                    result: Some(body),
                } => (statements, *body),
                kind => (Vec::new(), n::Expr { kind, ..instance }),
            };
            for (parameter, argument) in parameters.into_iter().zip(arguments) {
                match argument.kind {
                    K::TypeValue(ty) | K::ComptimeValue(ty) => {
                        self.alias_substitution
                            .insert(parameter, std::sync::Arc::new(ty));
                        self.alias_value_bindings.remove(&parameter);
                        self.normal_default_bindings.remove(&parameter);
                    }
                    K::Local(binding) => {
                        if argument.ty == p(P::Type) {
                            self.alias_value_bindings.insert(parameter, binding);
                            self.normal_default_bindings.remove(&parameter);
                        } else {
                            self.normal_default_bindings
                                .insert(parameter, (binding, argument.ty.clone()));
                            self.alias_value_bindings.remove(&parameter);
                        }
                        if let Some(value) = known_parent.get(&binding) {
                            let value = self.copy_alias_type(value, base.span)?;
                            self.alias_substitution
                                .insert(parameter, std::sync::Arc::new(value));
                        } else {
                            self.alias_substitution.remove(&parameter);
                        }
                        self.locals.insert(binding, argument.ty);
                    }
                    _ => return Err(error(base.span, "unprepared type member input")),
                }
            }
            // This check executes before member inputs, even if the member does
            // not use every outer parameter. Reuse its value for a dynamic Self.
            let binding = self.spread_binding(base.span)?;
            self.locals.insert(binding, p(P::Type));
            self.alias_value_bindings.insert(
                declaration(self.package, &self.package_identities, parent),
                binding,
            );
            statements.push(n::Expr {
                source: source(base.span),
                ty: p(P::Void),
                kind: K::Let {
                    binding,
                    value: Box::new(instance_body),
                },
            });
            // The base constructor dominates the transparent member computation.
            // Keep its checked type premises local to this projection.
            let mut premises = self.requirements.get(&parent).cloned().unwrap_or_default();
            premises.extend(
                self.capabilities
                    .get(&parent)
                    .into_iter()
                    .flatten()
                    .cloned()
                    .map(n::TypePredicate::Trait),
            );
            for premise in premises {
                let premise = self.instantiate_formation_environment(
                    &premise,
                    &self.alias_substitution,
                    base.span,
                )?;
                self.context
                    .assume(crate::ptc::Formula::from_predicate(&premise));
            }
            let body = self.with_prepared_input_observations(&known_parent, expr.span, |this| {
                if constant {
                    let H::Projection(_, field) = projection.kind else {
                        unreachable!()
                    };
                    let definition = Expr {
                        kind: H::ResolvedDef {
                            name: field.name,
                            has_clause_param: false,
                            def_id: member,
                        },
                        ..expr.clone()
                    };
                    this.expr(&definition, expected)
                } else {
                    let caller = nominal::InputEnvironment {
                        substitution: &saved_substitution,
                        bindings: &saved_bindings,
                        normal_bindings: &saved_normal_bindings,
                        context: &saved_context,
                    };
                    this.defaulted_type_expression_in(
                        owner,
                        supplied,
                        expr.span,
                        Some(&p(P::Type)),
                        Some(&caller),
                    )
                }
            })?;
            let ty = if statements.iter().any(|value| is_never(&value.ty)) {
                p(P::Never)
            } else {
                body.ty.clone()
            };
            if let Some(expected) = expected {
                self.require_expression(&ty, expected, expr.span)?;
            }
            Ok(n::Expr {
                source: source(expr.span),
                ty,
                kind: K::Block {
                    statements,
                    result: Some(Box::new(body)),
                },
            })
        })();
        self.alias_substitution = saved_substitution;
        self.alias_value_bindings = saved_bindings;
        self.normal_default_bindings = saved_normal_bindings;
        self.locals = saved_locals;
        self.context = saved_context;
        result.map(Some)
    }

    fn nominal_receiver_tail<'e>(
        &mut self,
        mut value: &'e n::Expr,
        span: Span,
    ) -> Result<&'e n::Expr, Error> {
        while let K::Block {
            result: Some(inner),
            ..
        }
        | K::CheckTypeAlias {
            body: Some(inner), ..
        } = &value.kind
        {
            self.required_steps = self
                .required_steps
                .checked_sub(1)
                .ok_or_else(|| error(span, "nominal receiver inspection budget exhausted"))?;
            value = inner;
        }
        Ok(value)
    }

    fn expose_nominal_inputs(
        &mut self,
        owner: OwnerId,
        value: n::Expr,
        span: Span,
    ) -> Result<(n::Expr, Vec<n::Expr>), Error> {
        let parent = declaration(self.package, &self.package_identities, owner);
        let domains = self.nominal_parameter_types(owner, span)?;
        // Preserve already completed Type inputs while still evaluating and
        // checking the entire parent constructor exactly once.
        let mut known = BTreeMap::new();
        match &self.nominal_receiver_tail(&value, span)?.kind {
            K::NominalType {
                arguments: inputs, ..
            } => {
                for (index, input) in inputs.iter().enumerate() {
                    if let n::NormalFormArgument::Value(n::Expr {
                        kind: K::TypeValue(ty) | K::ComptimeValue(ty),
                        ..
                    }) = input
                    {
                        known.insert(index, ty);
                    }
                }
            }
            K::TypeValue(Term::Nominal {
                declaration: nominal_id,
                arguments: inputs,
            }) if *nominal_id == parent => {
                for (index, ty) in inputs.iter().enumerate() {
                    known.insert(index, ty);
                }
            }
            _ => {}
        }
        let mut parameter_ids = self.type_parameters[&owner].clone();
        parameter_ids.extend(self.nominal_captures(owner, span)?);
        if parameter_ids.len() != domains.len() || known.keys().any(|slot| *slot >= domains.len()) {
            return Err(error(span, "type member container argument count mismatch"));
        }
        // All field domains share the same declaration telescope. Its inputs
        // may still refer to slots of the current invocation.
        let ids: Vec<_> = known.keys().map(|slot| parameter_ids[*slot]).collect();
        let templates: Vec<_> = known.keys().map(|slot| &domains[*slot]).collect();
        let values = known
            .values()
            .map(|value| self.copy_alias_type(value, span))
            .collect::<Result<Vec<_>, _>>()?;
        let frames = self.call_input_frames();
        let domains = nominal_fields::metered(&mut self.required_steps, |fuel| {
            let substitution = nir::DeclarationSubstitution::bounded_domains(
                &ids,
                &templates,
                &values,
                nir::DeclarationInputScope::Caller(&frames),
                fuel,
            )?;
            domains
                .iter()
                .map(|domain| substitution.instantiate_bounded(domain, fuel))
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|failure| error(span, failure.to_string()))?;

        let mut arguments = Vec::with_capacity(domains.len());
        let mut fields = Vec::with_capacity(domains.len());
        let mut unpack = false;
        for (index, domain) in domains.iter().enumerate() {
            let domain = self.callable_input_view(domain, span)?;
            let (kind, field) = match known.remove(&index) {
                Some(value) if domain == p(P::Type) => (
                    K::TypeValue(self.copy_alias_type(value, span)?),
                    n::Pattern::Wild,
                ),
                Some(value)
                    if value.sort() == Sort::ComptimeValue
                        && self.term_substitution_inputs(value, span)?.is_empty() =>
                {
                    (
                        K::ComptimeValue(self.copy_alias_type(value, span)?),
                        n::Pattern::Wild,
                    )
                }
                _ => {
                    // The field value arrives with the receiver. Keep the
                    // executable binding until the caller supplies its slots.
                    let binding = self.spread_binding(span)?;
                    self.locals.insert(binding, domain.clone());
                    unpack = true;
                    (
                        K::Local(binding),
                        n::Pattern::Binding {
                            binding,
                            inner: Box::new(n::Pattern::Wild),
                        },
                    )
                }
            };
            arguments.push(n::Expr {
                source: source(span),
                ty: domain,
                kind,
            });
            fields.push(field);
        }
        if !unpack {
            return Ok((value, arguments));
        }
        let binding = self.spread_binding(span)?;
        self.locals.insert(binding, p(P::Type));
        let ty = value.ty.clone();
        let local = n::Expr {
            source: source(span),
            ty: p(P::Type),
            kind: K::Local(binding),
        };
        let instance = n::Expr {
            source: source(span),
            ty,
            kind: K::Block {
                statements: vec![
                    n::Expr {
                        source: source(span),
                        ty: if is_never(&value.ty) {
                            p(P::Never)
                        } else {
                            p(P::Void)
                        },
                        kind: K::Let {
                            binding,
                            value: Box::new(value),
                        },
                    },
                    n::Expr {
                        source: source(span),
                        ty: p(P::Void),
                        kind: K::LetPattern {
                            pattern: n::Pattern::NominalType {
                                declaration: parent,
                                fields,
                            },
                            value: Box::new(local.clone()),
                            guard: None,
                            otherwise: None,
                        },
                    },
                ],
                result: Some(Box::new(local)),
            },
        };
        Ok((instance, arguments))
    }

    /// Retain the receiver while matching its nominal identity against visible
    /// source members. A generated nominal can have a namespace without a HIR
    /// container. Only a selected source member needs the declaration inputs.
    fn prepared_nominal_receiver(
        &mut self,
        base: &Expr<'_>,
    ) -> Result<Option<(DeclarationId, n::Expr)>, Error> {
        let value = if self.completed_type_call(base)?
            || (matches!(
                base.kind,
                H::Block(_) | H::If(..) | H::When(_) | H::Match(..)
            ) && self.local_field_domain(base)? == Some(p(P::Type)))
        {
            // These computations produce a comptime Type value. Complete the
            // whole computation before exposing its nominal arguments; do not
            // assume its last expression is already a literal TypeValue.
            n::Expr {
                source: source(base.span),
                ty: p(P::Type),
                kind: K::TypeValue(self.type_expr(base)?),
            }
        } else {
            self.expr(base, None)?
        };
        if value.ty != p(P::Type) && !is_never(&value.ty) {
            return Ok(None);
        }
        let parent = match &self.nominal_receiver_tail(&value, base.span)?.kind {
            K::NominalType { declaration, .. }
            | K::TypeValue(Term::Nominal { declaration, .. }) => *declaration,
            _ => return Ok(None),
        };
        Ok(Some((parent, value)))
    }

    fn with_projected_type_member<R>(
        &mut self,
        expr: &Expr<'_>,
        expand: impl FnOnce(&mut Self, OwnerId, Vec<Term>) -> Result<R, Error>,
    ) -> Result<Option<R>, Error> {
        let (projection, supplied) = match &expr.kind {
            H::NFApplication(head, arguments) => (*head, *arguments),
            H::Projection(..) => (expr, &[][..]),
            _ => return Ok(None),
        };
        let mut completed_subject = None;
        let local_receiver = self.local_type_receiver(projection, &mut completed_subject)?;
        let member = if let Some(candidates) = self
            .package
            .deferred_member_projections
            .get(&projection.hir_id)
            .or_else(|| {
                local_receiver
                    .then(|| self.package.member_access.get(&projection.hir_id))
                    .flatten()
            })
            .cloned()
        {
            let H::Projection(base, _) = projection.kind else {
                unreachable!()
            };
            if completed_subject.is_none() && !self.type_member_base(base)? {
                return Ok(None);
            }
            let subject = match completed_subject.take() {
                Some(subject) => subject,
                None => self.type_expr(base)?,
            };
            let Term::Nominal {
                declaration: parent,
                ..
            } = &subject
            else {
                return Ok(None);
            };
            let selected = candidates.iter().find_map(|(container, member)| {
                let owner = self.package.definition_owner(*container)?;
                (declaration(self.package, &self.package_identities, owner) == *parent)
                    .then_some(*member)
            });
            completed_subject = Some(subject);
            selected
        } else {
            self.package
                .member_projections
                .get(&projection.hir_id)
                .copied()
        };
        let Some(member) = member else {
            return Ok(None);
        };
        let Some(owner) = self.package.definition_owner(member) else {
            return Ok(None);
        };
        let item = self.package.item(owner).unwrap();
        if !matches!(
            item.kind,
            ItemKind::TypeAlias(..)
                | ItemKind::Newtype(..)
                | ItemKind::Struct(_)
                | ItemKind::Enum(_)
        ) {
            return Ok(None);
        }
        let H::Projection(base, _) = &projection.kind else {
            unreachable!()
        };
        let subject = match completed_subject {
            Some(subject) => subject,
            None => self.type_expr(base)?,
        };
        let Term::Nominal {
            declaration: parent_id,
            arguments: outer,
        } = subject
        else {
            return Err(error(
                expr.span,
                "type member requires a nominal container instance",
            ));
        };
        let parent = self
            .source_declarations
            .owner(parent_id)
            .ok_or_else(|| error(expr.span, "type member container declaration is missing"))?;
        let mut parameters = self.type_parameters[&parent].clone();
        parameters.extend(self.nominal_captures(parent, expr.span)?);
        if parameters.len() != outer.len() {
            return Err(error(
                expr.span,
                "type member container argument count mismatch",
            ));
        }
        let count = self
            .type_clause_params(owner)
            .iter()
            .filter(|clause| {
                !matches!(
                    clause.kind.unquoted(),
                    hir::clause::ClauseParamKind::Optional(..)
                )
            })
            .count();
        let domains = self.trait_domains(owner)?;
        let mixed = domains.iter().any(|domain| *domain != p(P::Type));
        let domains = if mixed {
            let binders = self.input_binders(&parameters);
            domains
                .iter()
                .map(|domain| self.instantiate_trait_domain(domain, &binders, &outer, expr.span))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            domains
        };
        let environment = parameters
            .iter()
            .copied()
            .zip(outer.into_iter().map(std::sync::Arc::new))
            .collect::<BTreeMap<_, _>>();
        let (arguments, supplied) = if mixed {
            (
                Some(self.trait_clause_arguments_with_environment(
                    owner,
                    supplied,
                    None,
                    expr.span,
                    &domains,
                    Some(&environment),
                )?),
                None,
            )
        } else {
            (
                None,
                Some(self.expanded_type_inputs(supplied, count, expr.span)?),
            )
        };
        let saved = self.alias_substitution.clone();
        let saved_bindings = self.alias_value_bindings.clone();
        let saved_normal_bindings = self.normal_default_bindings.clone();
        for parameter in environment.keys() {
            self.alias_value_bindings.remove(parameter);
            self.normal_default_bindings.remove(parameter);
        }
        self.alias_substitution.extend(environment);
        let result = (|| {
            let arguments = match arguments {
                Some(arguments) => arguments,
                None => {
                    self.type_clause_values(owner, supplied.unwrap(), None, expr.span, Vec::new())?
                }
            };
            expand(self, owner, arguments)
        })();
        self.alias_substitution = saved;
        self.alias_value_bindings = saved_bindings;
        self.normal_default_bindings = saved_normal_bindings;
        result.map(Some)
    }

    pub(super) fn projection_expression(
        &mut self,
        expr: &Expr<'_>,
        value: &Expr<'_>,
        field: &hir::common::Ident,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        let operand = self.projection_operand(expr, value, field, expected, partial)?;
        self.deliver_operand(expr, operand, expected)
    }

    #[inline(never)]
    pub(super) fn projection_operand(
        &mut self,
        expr: &Expr<'_>,
        value: &Expr<'_>,
        field: &hir::common::Ident,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<splicing::Operand, Error> {
        let allow_packed_projection =
            std::mem::replace(&mut self.allow_packed_pointer_projection, false);
        if let H::Projection(base, namespace) = &value.kind
            && namespace.name.as_str() == "vars"
            && self.is_metatype_namespace_receiver(base)?
        {
            let term = match field.name.as_str() {
                "Closure" => Term::ClosureContextType,
                "EffectRow" => Term::EffectRowType,
                "ErrorRow" => Term::ErrorRowType,
                "ReachSet" | "Reachability" => Term::ReachabilityType,
                "Any" => Term::AnyType,
                _ => {
                    return Err(error(
                        field.span,
                        format!(
                            "unknown Type.vars domain `{}`; expected one of Closure, EffectRow, ErrorRow, ReachSet, Any",
                            field.name
                        ),
                    ));
                }
            };
            let result = n::Expr {
                source: source(expr.span),
                ty: p(P::Type),
                kind: K::TypeValue(term),
            };
            if let Some(expected) = expected {
                self.require(&result.ty, expected, expr.span)?;
            }
            return Ok(splicing::Operand::Value(result));
        }
        // Type members preserve invocation-time inputs in their prepared
        // receiver. Classify them before probing enum namespaces, whose type
        // identity must already be complete.
        let type_member = |definition| {
            self.package
                .definition_owner(definition)
                .and_then(|owner| self.package.item(owner))
                .is_some_and(|item| {
                    matches!(
                        item.kind,
                        ItemKind::TypeAlias(..)
                            | ItemKind::Newtype(..)
                            | ItemKind::Struct(_)
                            | ItemKind::Enum(_)
                            | ItemKind::Const(..)
                    )
                })
        };
        let known_type_member = self
            .package
            .member_projections
            .get(&expr.hir_id)
            .is_some_and(|member| type_member(*member))
            || self
                .package
                .deferred_member_projections
                .get(&expr.hir_id)
                .is_some_and(|candidates| {
                    candidates.iter().any(|(_, member)| type_member(*member))
                });
        if known_type_member
            && let Some(value) = self.projected_member_expression(expr, expected)?
        {
            return Ok(splicing::Operand::Value(value));
        }
        // Group prefixes are namespaces in an enum, not values. Resolve their
        // complete path before member and place probes can evaluate the prefix.
        if matches!(value.kind, H::Projection(..))
            && let Some((ty, group)) = self.observed_enum_member_reference(value, None)?
            && matches!(&ty, Term::Nominal {declaration, ..}
                if self.enums.get(declaration).is_some_and(|definition| definition.groups.contains(&group)))
        {
            let Some((ty, index)) = self.variant_target(expr, expected)? else {
                return Err(error(expr.span, "unknown enum variant"));
            };
            let Term::Nominal { declaration, .. } = &ty else {
                unreachable!()
            };
            let name = self.enums[declaration].variants[index].name.clone();
            return self
                .projected_unit_variant(expr, ty, &name, expected)
                .map(splicing::Operand::Value);
        }
        if !known_type_member
            && let Some(value) = self.projected_member_expression(expr, expected)?
        {
            return Ok(splicing::Operand::Value(value));
        }
        if let Some(value) =
            self.associated_projection(value, field.name.as_str(), expr.span, expr.hir_id)?
        {
            if let Some(expected) = expected {
                self.require(&value.ty, expected, expr.span)?;
            }
            return Ok(splicing::Operand::Value(value));
        }
        let source_operand;
        let (ty, kind) = {
            if let Some(pointer) = self.dereferenced_place(expr)? {
                let Term::Pointer(ty) = &pointer.ty else {
                    unreachable!()
                };
                if self.in_spec_context == 0
                    && !self.intrinsic_pointer_input(ty)
                    && !self.copy_read_input(ty, expr.span)
                {
                    return Err(error(
                        expr.span,
                        "pointer reads of non-intrinsic values require Copy evidence or a memory transfer contract; this read is not yet supported",
                    ));
                }
                if let Some(expected) = expected {
                    self.require(ty, expected, expr.span)?;
                }
                return Ok(splicing::Operand::Value(n::Expr {
                    ty: (**ty).clone(),
                    source: source(expr.span),
                    kind: K::ReadPointer(Box::new(pointer)),
                }));
            }

            if matches!(field.name.as_str(), "NaN" | "Infinity") && self.is_type_head(value) {
                let ty = self.type_expr(value)?;
                if let Some(constant) =
                    self.float_associated_constant(&ty, field.name.as_str(), expr.span)?
                {
                    if let Some(expected) = expected {
                        self.require(&constant.ty, expected, expr.span)?;
                    }
                    return Ok(splicing::Operand::Value(constant));
                }
            }
            if self.is_type_receiver(value)? {
                let ty = self.type_expr(value)?;
                if let Some(constant) =
                    self.inherent_constant(ty, field.name.as_str(), expr.span)?
                {
                    if let Some(expected) = expected {
                        self.require(&constant.ty, expected, expr.span)?;
                    }
                    return Ok(splicing::Operand::Value(constant));
                }
            }
            if let Some(method) =
                self.static_method(value, field.name.as_str(), expr.span, expr.hir_id)?
            {
                if self.incomplete_method_instance(&method) {
                    return self
                        .contextual_method_instance(expr, method, expected, partial)
                        .map(splicing::Operand::Value);
                }
                return self
                    .callable_value_view(method, expected, expr.span)
                    .map(splicing::Operand::Value);
            }
            if let Some((ty, index)) = self.variant_target(expr, expected)? {
                let Term::Nominal { declaration, .. } = &ty else {
                    unreachable!()
                };
                let name = self.enums[declaration].variants[index].name.clone();
                return self
                    .projected_unit_variant(expr, ty, &name, expected)
                    .map(splicing::Operand::Value);
            }
            if self.is_type_head(value) {
                let ty = self.type_expr(value)?;
                if let Term::Nominal { declaration, .. } = &ty {
                    if self.enums.contains_key(declaration) {
                        return self
                            .projected_unit_variant(expr, ty, field.name.as_str(), expected)
                            .map(splicing::Operand::Value);
                    }
                }
            }
            let (value, is_source) = {
                let allow_nested = allow_packed_projection
                    || expected.is_some_and(|e| self.intrinsic_pointer_input(e));
                let prev =
                    std::mem::replace(&mut self.allow_packed_pointer_projection, allow_nested);
                let result = self.field_operand(value);
                self.allow_packed_pointer_projection = prev;
                result?
            }
            .into_parts();
            source_operand = is_source;
            // Field checking sees the source domain. Only the projected result
            // is constrained by the runtime destination after conversion.
            let expected = if is_source { None } else { expected };
            // A resolved builtin view or Type constant is already a pure
            // TypeValue. Do not erase a dynamic Type-valued computation.
            if let K::TypeValue(ty) = &value.kind {
                if let Some(constant) =
                    self.float_associated_constant(ty, field.name.as_str(), expr.span)?
                {
                    if let Some(expected) = expected {
                        self.require(&constant.ty, expected, expr.span)?;
                    }
                    return Ok(splicing::Operand::Value(constant));
                }
            }

            let mut value = value;
            let mut pointer_projection = matches!(value.ty, Term::Pointer(_));
            let mut visited = Vec::new();
            let mut deref_depth = 0usize;
            let shape = loop {
                let subject = match &value.ty {
                    Term::Pointer(inner) => inner.as_ref(),
                    ty => ty,
                };
                let resolved_subject = if subject
                    .structural_terms()
                    .any(|term| matches!(term, Term::AssociatedTypeCall(_)))
                {
                    Some(self.resolve_ptc_associated_calls(subject, field.span)?)
                } else {
                    None
                };
                let subject = resolved_subject.as_ref().unwrap_or(subject);
                let candidate_shape = match self.structural_type(subject, field.span) {
                    Ok(shape) => shape,
                    Err(err) => {
                        let field_sym = Term::Symbol(field.name.as_str().into());
                        let has_field_pred = n::TypePredicate::HasField {
                            subject: subject.clone(),
                            field: field_sym,
                        };
                        if self
                            .establish_type_requirement(&has_field_pred, field.span)
                            .is_ok()
                        {
                            break subject.clone();
                        }
                        return Err(err);
                    }
                };
                self.ensure_nominal_type(&candidate_shape, field.span)?;
                let has_direct_field = match &candidate_shape {
                    Term::Record(fields) => {
                        fields.iter().any(|(name, _)| name == field.name.as_str())
                    }
                    _ => self
                        .struct_layout_head(&candidate_shape)
                        .and_then(|(decl, _)| {
                            self.structs
                                .get(&decl)
                                .or_else(|| self.generator_layouts.as_ref()?.get(&decl))
                        })
                        .is_some_and(|def| {
                            def.fields
                                .iter()
                                .any(|(name, _)| name == field.name.as_str())
                        }),
                };
                if has_direct_field {
                    break candidate_shape;
                }
                if let Term::Pointer(inner) = &value.ty
                    && matches!(self.structural_type(inner, field.span)?, Term::Pointer(_))
                {
                    let inner_ty = (**inner).clone();
                    self.check_deref_cycle(&mut visited, &inner_ty, deref_depth, field.span)?;
                    deref_depth += 1;
                    value = n::Expr {
                        source: source(expr.span),
                        ty: inner_ty,
                        kind: K::ReadPointer(Box::new(value)),
                    };
                    pointer_projection = true;
                    continue;
                }
                let subject_owned = subject.clone();
                if let Some(step) = self.query_deref_step(&subject_owned, false, field.span)? {
                    let target_ty = step.target.clone();
                    self.check_deref_cycle(&mut visited, &target_ty, deref_depth, field.span)?;
                    deref_depth += 1;
                    let addr = if matches!(value.ty, Term::Pointer(_)) {
                        value
                    } else {
                        self.ensure_address_of_value(value, expr.span)?
                    };
                    value = self.emit_deref_call(expr, addr, &step)?;
                    pointer_projection = true;
                    continue;
                }
                break candidate_shape;
            };
            if let Term::Record(fields) = &shape {
                let index = fields
                    .iter()
                    .position(|(name, _)| name == field.name.as_str())
                    .ok_or_else(|| {
                        error(field.span, format!("unknown record field {}", field.name))
                    })?;
                let ty = fields[index].1.clone();
                let mut projected = if pointer_projection {
                    n::Expr {
                        ty: Term::Pointer(Box::new(ty.clone())),
                        source: source(expr.span),
                        kind: K::PointerAnonymousField {
                            pointer: Box::new(value),
                            name: field.name.to_string(),
                            index,
                        },
                    }
                } else {
                    n::Expr {
                        ty: ty.clone(),
                        source: source(expr.span),
                        kind: K::AnonymousField {
                            value: Box::new(value),
                            name: field.name.to_string(),
                            index,
                        },
                    }
                };
                if pointer_projection {
                    projected = self.contextual_field_read(projected, expected, expr.span)?;
                    if !allow_packed_projection
                        && matches!(
                            projected.kind,
                            K::PointerField { .. } | K::PointerAnonymousField { .. }
                        )
                        && self.pointer_targets_packed_field(&projected)
                    {
                        return Err(error(
                            expr.span,
                            "cannot take an aligned pointer to a field of a packed struct",
                        ));
                    }
                }
                if let Some(expected) = expected {
                    self.require(&projected.ty, expected, expr.span)?;
                }
                return Ok(splicing::Operand::projected(projected, is_source));
            }
            let Some((declaration, arguments)) = self.struct_layout_head(&shape) else {
                let field_sym = Term::Symbol(field.name.as_str().into());
                let has_field_pred = n::TypePredicate::HasField {
                    subject: shape.clone(),
                    field: field_sym.clone(),
                };
                if self
                    .establish_type_requirement(&has_field_pred, field.span)
                    .is_ok()
                {
                    let field_ty = Term::field_type(shape.clone(), field_sym);
                    let mut projected = if pointer_projection {
                        let ptr_expr = n::Expr {
                            source: source(expr.span),
                            ty: Term::Pointer(Box::new(field_ty)),
                            kind: K::FieldPtr {
                                pointer: Box::new(value),
                                field: Box::new(n::Expr {
                                    source: source(field.span),
                                    ty: p(P::Symbol),
                                    kind: K::Literal(n::Literal::Symbol(field.name.to_string())),
                                }),
                            },
                        };
                        self.contextual_field_read(ptr_expr, expected, expr.span)?
                    } else {
                        n::Expr {
                            source: source(expr.span),
                            ty: field_ty,
                            kind: K::FieldValue {
                                value: Box::new(value),
                                field: Box::new(n::Expr {
                                    source: source(field.span),
                                    ty: p(P::Symbol),
                                    kind: K::Literal(n::Literal::Symbol(field.name.to_string())),
                                }),
                            },
                        }
                    };
                    if let Some(expected) = expected {
                        self.require(&projected.ty, expected, expr.span)?;
                    }
                    return Ok(splicing::Operand::projected(projected, is_source));
                }
                return Err(error(
                    expr.span,
                    "field projection requires a supported struct",
                ));
            };
            let def = self
                .structs
                .get(declaration)
                .or_else(|| self.generator_layouts.as_ref()?.get(declaration))
                .ok_or_else(|| error(expr.span, "missing struct descriptor"))?;
            let index = def
                .fields
                .iter()
                .position(|(name, _)| name == field.name.as_str())
                .ok_or_else(|| error(field.span, format!("unknown struct field {}", field.name)))?;
            let frames = self.call_input_frames();
            let ty = nominal_fields::metered(&mut self.required_steps, |fuel| {
                def.instantiate_field_bounded(index, arguments, &frames, fuel)
            })
            .map_err(|e| error(expr.span, e.to_string()))?;
            let ty = self.callable_input_view(&ty, expr.span)?;
            let declaration = *declaration;
            if pointer_projection {
                let projection = K::PointerField {
                    pointer: Box::new(value),
                    declaration,
                    index,
                };
                let pointer = n::Expr {
                    source: source(expr.span),
                    ty: Term::Pointer(Box::new(ty)),
                    kind: projection,
                };
                let projected = self.contextual_field_read(pointer, expected, expr.span)?;
                if !allow_packed_projection
                    && matches!(
                        projected.kind,
                        K::PointerField { .. } | K::PointerAnonymousField { .. }
                    )
                    && self.pointer_targets_packed_field(&projected)
                {
                    return Err(error(
                        expr.span,
                        "cannot take an aligned pointer to a field of a packed struct",
                    ));
                }
                (projected.ty, projected.kind)
            } else {
                (
                    ty,
                    K::Field {
                        value: Box::new(value),
                        declaration,
                        index,
                    },
                )
            }
        };
        Ok(splicing::Operand::projected(
            n::Expr {
                ty,
                source: source(expr.span),
                kind,
            },
            source_operand,
        ))
    }

    /// A field pointer keeps its identity without a target. With a concrete
    /// target, only Copy-verified reads may remove pointer layers.
    fn contextual_field_read(
        &mut self,
        mut value: n::Expr,
        expected: Option<&Term>,
        span: rustc_span::Span,
    ) -> Result<n::Expr, Error> {
        let Some(expected) = expected else {
            return Ok(value);
        };
        for _ in 0..128 {
            if self.require(&value.ty, expected, span).is_ok() {
                return Ok(value);
            }
            let Term::Pointer(pointee) = &value.ty else {
                break;
            };
            match self.type_copy_status(pointee, span)? {
                receiver_adaptation::CopyStatus::Copy => {
                    value = n::Expr {
                        source: value.source,
                        ty: (**pointee).clone(),
                        kind: K::ReadPointer(Box::new(value)),
                    };
                }
                receiver_adaptation::CopyStatus::NotCopy => {
                    if self.require(pointee, expected, span).is_ok() {
                        return Err(error(
                            span,
                            format!(
                                "cannot move non-Copy field `{pointee}` through pointer projection; take `.ref` or implement `Copy`"
                            ),
                        ));
                    }
                    break;
                }
                receiver_adaptation::CopyStatus::Unknown => {
                    if self.require(pointee, expected, span).is_ok() {
                        return Err(context_error(
                            span,
                            format!(
                                "pointer projection read blocked until `Copy` is established for `{pointee}`"
                            ),
                        ));
                    }
                    break;
                }
            }
        }
        self.require(&value.ty, expected, span)?;
        Ok(value)
    }
}
