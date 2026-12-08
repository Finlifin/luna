//! Elaboration of specification-layer memory views, memory effects, shallowest
//! `AsCell` target-guided adaptation, conditional `outcomes` clauses, and
//! `&r T` reachability targets.
use super::*;

/// Recursively collect all reachability target expressions (`&r T`, `&a &b T`,
/// `&(a, b) T`), including targets wrapped around or nested inside top-level
/// `?T`, `!E T`, `#Eff T`, and tuple return shapes.
pub(super) fn extract_reachability_targets<'h>(ty: &'h Expr<'h>) -> Vec<&'h Expr<'h>> {
    let mut out = Vec::new();
    collect_reachability_targets(ty, &mut out, 0);
    out
}

fn collect_reachability_targets<'h>(ty: &'h Expr<'h>, out: &mut Vec<&'h Expr<'h>>, depth: usize) {
    if depth >= 64 {
        return;
    }
    match &ty.kind {
        H::ReachabilityQualifiedType { targets, inner } => {
            for target in *targets {
                out.push(target);
            }
            collect_reachability_targets(inner, out, depth + 1);
        }
        H::TyOptional(inner) => collect_reachability_targets(inner, out, depth + 1),
        H::ErrorQualifiedType(_, inner) | H::EffectQualifiedType(_, inner) => {
            collect_reachability_targets(inner, out, depth + 1);
        }
        H::Tuple(items) => {
            for item in *items {
                collect_reachability_targets(item, out, depth + 1);
            }
        }
        _ => {}
    }
}

pub(super) fn is_memory_builtin_op(name: &str) -> bool {
    matches!(
        name,
        "mem_read"
            | "mem_write"
            | "mem_kill"
            | "mem_move"
            | "mem_connect"
            | "mem_system"
            | "mem_empty_effect"
            | "mem_empty_view"
            | "mem_union_view"
            | "mem_separated"
            | "mem_str_view"
            | "mem_addr_ptr"
    )
}

impl Checker<'_, '_> {
    /// Target-guided adaptation for `expected == Some(&p(P::MemoryView))`:
    /// 1. Named root symbols `.constant`/`.heap`/`.local`/`.global`/`.tls`/`.external`
    ///    become `K::MemoryViewRoot(...)`.
    /// 2. Already-`MemoryView` (or `Never`) expressions pass through untouched.
    /// 3. Otherwise query `AsCell` on the **shallowest** type (no auto-deref of `*T`;
    ///    respects explicit `.as(...)` views) and insert `AsCell.as_cell(value)`.
    /// 4. Never silently fall back to `'cell`.
    #[inline(never)]
    pub(super) fn check_memory_view_delivery(
        &mut self,
        expr: &Expr<'_>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        if let H::Lit(hir::Lit {
            kind: hir::LitKind::Symbol(sym),
            ..
        }) = &expr.kind
        {
            if let Some(root) = n::MemoryRootKind::from_symbol_name(sym.as_str()) {
                return Ok(n::Expr {
                    ty: p(P::MemoryView),
                    source: source(expr.span),
                    kind: K::MemoryViewRoot(root),
                });
            }
            return Err(error(
                expr.span,
                format!(
                    "unknown memory root `.{sym}`; valid memory roots are `.constant`, `.heap`, `.local`, `.global`, `.tls`, and `.external`"
                ),
            )
            .with_code(codes::TYPE_MISMATCH));
        }
        let value = self.expr_context_unadapted(expr, None, partial)?;
        self.adapt_to_memory_view(expr, value)
    }

    #[inline(never)]
    pub(super) fn adapt_to_memory_view(
        &mut self,
        site: &Expr<'_>,
        value: n::Expr,
    ) -> Result<n::Expr, Error> {
        if value.ty == p(P::MemoryView) || is_never(&value.ty) {
            return Ok(value);
        }
        if let K::Literal(n::Literal::Symbol(sym)) = &value.kind {
            if let Some(root) = n::MemoryRootKind::from_symbol_name(sym) {
                return Ok(n::Expr {
                    ty: p(P::MemoryView),
                    source: value.source,
                    kind: K::MemoryViewRoot(root),
                });
            }
            return Err(error(
                site.span,
                format!(
                    "unknown memory root `.{sym}`; valid memory roots are `.constant`, `.heap`, `.local`, `.global`, `.tls`, and `.external`"
                ),
            )
            .with_code(codes::TYPE_MISMATCH));
        }
        let Some(as_cell_decl) = self.protocols.as_cell else {
            return Err(error(
                site.span,
                format!(
                    "expected `MemoryView`, found `{}`; `AsCell` protocol is not configured",
                    self.fmt_term(&value.ty)
                ),
            )
            .with_code(codes::TYPE_MISMATCH));
        };
        let as_cell_iface = n::InterfaceInstance {
            declaration: as_cell_decl,
            arguments: vec![],
        };
        // Rule 1 of `#ascell-目标引导适配`: check explicit type views in priority
        // order (most recent `.as(View)` first) before the base shallowest type,
        // without ever auto-dereferencing `*T`.
        let mut selected_value = value;
        let mut matched_view = false;
        for view_ty in self.receiver_type_views(site) {
            if view_ty == p(P::MemoryView) {
                return Ok(n::Expr {
                    ty: p(P::MemoryView),
                    source: selected_value.source,
                    kind: K::NewtypeConvert(Box::new(selected_value)),
                });
            }
            if self.query_single_trait_candidate(&view_ty, &as_cell_iface, "AsCell", site.span)? {
                selected_value = n::Expr {
                    ty: view_ty,
                    source: selected_value.source,
                    kind: K::NewtypeConvert(Box::new(selected_value)),
                };
                matched_view = true;
                break;
            }
        }
        if !matched_view
            && !self.query_single_trait_candidate(
                &selected_value.ty,
                &as_cell_iface,
                "AsCell",
                site.span,
            )?
        {
            return Err(error(
                site.span,
                format!(
                    "expression of type `{}` does not implement `AsCell` and cannot be adapted to `MemoryView`; use explicit `'cell` for its storage slot or call a named `spec fn` memory view",
                    self.fmt_term(&selected_value.ty)
                ),
            )
            .with_code(codes::TYPE_MISMATCH));
        }
        let method = self
            .selected_method(
                selected_value.ty.clone(),
                Some(as_cell_iface),
                "as_cell",
                site.span,
            )?
            .ok_or_else(|| {
                error(
                    site.span,
                    format!(
                        "`AsCell.as_cell` did not resolve for `{}`",
                        self.fmt_term(&selected_value.ty)
                    ),
                )
                .with_code(codes::METHOD_RESOLUTION)
            })?;
        self.finish_call(
            site,
            method,
            &[],
            vec![selected_value],
            Some(&p(P::MemoryView)),
            None,
        )
    }

    /// Elaborate variadic `...v: MemoryView` call arguments: every element is
    /// elaborated with expected `MemoryView` (triggering shallowest `AsCell` and
    /// root symbols) and combined via `MemoryViewEmpty` / single / `MemoryViewUnion`.
    pub(super) fn elaborate_memory_view_collection(
        &mut self,
        collection: &arguments::RoutedCollection<'_>,
    ) -> Result<n::Expr, Error> {
        let mv = p(P::MemoryView);
        let fields = collection.fields();
        let mut views = Vec::with_capacity(fields.len());
        for field in fields {
            views.push(self.expr(field, Some(&mv))?);
        }
        Ok(match views.len() {
            0 => n::Expr {
                ty: mv,
                source: source(collection.span),
                kind: K::MemoryViewEmpty,
            },
            1 => views.pop().unwrap(),
            _ => n::Expr {
                ty: mv,
                source: source(collection.span),
                kind: K::MemoryViewUnion(views),
            },
        })
    }

    /// Elaborate `place'cell -> MemoryView`. Requires specification context and
    /// an addressable place (rejects rvalue temporaries).
    pub(super) fn elaborate_take_cell(
        &mut self,
        expr: &Expr<'_>,
        inner: &Expr<'_>,
        expected: Option<&Term>,
    ) -> Result<n::Expr, Error> {
        if self.in_program_predicate == 0 {
            return Err(error(
                expr.span,
                "`'cell` memory view is only allowed in specifications and `spec fn` bodies",
            ));
        }
        let checked = self.expr(inner, None)?;
        if !is_cell_addressable_place(&checked) {
            return Err(error(
                inner.span,
                "`'cell` requires an addressable storage place (variable, parameter, field, or dereferenced pointer), not a temporary rvalue",
            ));
        }
        self.finish_value_expression(
            expr,
            expected,
            p(P::MemoryView),
            K::MemoryCellView(Box::new(checked)),
        )
    }

    /// Elaborate `ptr'refcell` or `ptr'refcell(index_or_range) -> MemoryView`.
    /// Requires specification context and a `*T` pointer target.
    pub(super) fn elaborate_take_refcell(
        &mut self,
        expr: &Expr<'_>,
        target: &Expr<'_>,
        range: Option<&Expr<'_>>,
        expected: Option<&Term>,
    ) -> Result<n::Expr, Error> {
        if self.in_program_predicate == 0 {
            return Err(error(
                expr.span,
                "`'refcell` memory view is only allowed in specifications and `spec fn` bodies",
            ));
        }
        let checked_target = self.expr(target, None)?;
        let target_shape = self.structural_type(&checked_target.ty, target.span)?;
        if !matches!(target_shape, Term::Pointer(_)) {
            return Err(error(
                target.span,
                format!(
                    "`'refcell` requires a pointer `*T`, found `{}`",
                    self.fmt_term(&checked_target.ty)
                ),
            )
            .with_code(codes::TYPE_MISMATCH));
        }
        let checked_range = match range {
            Some(range_expr) => {
                let checked = self.expr(range_expr, None)?;
                self.validate_refcell_range_type(&checked.ty, range_expr.span)?;
                Some(Box::new(checked))
            }
            None => None,
        };
        self.finish_value_expression(
            expr,
            expected,
            p(P::MemoryView),
            K::MemoryRefCellView {
                target: Box::new(checked_target),
                range: checked_range,
            },
        )
    }

    fn validate_refcell_range_type(&self, ty: &Term, span: Span) -> Result<(), Error> {
        let shape = self.structural_type(ty, span)?;
        let is_integer = matches!(
            shape,
            Term::Primitive(prim)
                if prim.fixed_integer_layout().is_some()
                    || matches!(prim, P::Usize | P::Isize | P::Integer)
        );
        if is_integer {
            return Ok(());
        }
        let range_decls = [
            self.protocols.range,
            self.protocols.range_inclusive,
            self.protocols.range_from,
            self.protocols.range_to,
            self.protocols.range_to_inclusive,
            self.protocols.range_full,
        ];
        if let Term::Nominal { declaration, .. }
        | Term::NormalForm {
            head: declaration, ..
        } = shape
            && range_decls
                .into_iter()
                .flatten()
                .any(|id| id == declaration)
        {
            return Ok(());
        }
        Err(error(
            span,
            format!(
                "`'refcell(...)` range argument must be an integer index or Range, found `{}`",
                self.fmt_term(ty)
            ),
        )
        .with_code(codes::TYPE_MISMATCH))
    }

    /// Elaborate centralized `.mem_*'builtin` primitive operations inside `builtin`.
    pub(super) fn memory_builtin_call<'h>(
        &mut self,
        expr: &Expr<'h>,
        name: &str,
        args: &[Arg<'h>],
        expected: Option<&Term>,
    ) -> Result<n::Expr, Error> {
        if self.in_program_predicate == 0 {
            return Err(error(
                expr.span,
                format!(
                    "`{name}` memory specification operation is only allowed in specifications and `spec fn` bodies"
                ),
            ));
        }
        let positional =
            |args: &[Arg<'h>], expected_count: usize| -> Result<Vec<&'h Expr<'h>>, Error> {
                if args.len() != expected_count {
                    return Err(error(
                        expr.span,
                        format!(
                            "`{name}` expects {expected_count} positional argument(s), got {}",
                            args.len()
                        ),
                    ));
                }
                args.iter()
                    .map(|arg| match arg {
                        Arg::Positional(e) => Ok(*e),
                        _ => Err(error(
                            expr.span,
                            format!("`{name}` only accepts positional arguments"),
                        )),
                    })
                    .collect()
            };

        let mv = p(P::MemoryView);
        let me = p(P::MemoryEffect);
        let (ty, kind) = match name {
            "mem_read" | "mem_write" | "mem_kill" | "mem_move" => {
                let inputs = positional(args, 1)?;
                let view = self.expr(inputs[0], Some(&mv))?;
                let kind = match name {
                    "mem_read" => n::AtomicMemoryEffectKind::Read,
                    "mem_write" => n::AtomicMemoryEffectKind::Write,
                    "mem_kill" => n::AtomicMemoryEffectKind::Kill,
                    "mem_move" => n::AtomicMemoryEffectKind::Move,
                    _ => unreachable!(),
                };
                (
                    me,
                    K::MemoryEffectAtomic {
                        kind,
                        view: Some(Box::new(view)),
                        target: None,
                    },
                )
            }
            "mem_connect" => {
                let inputs = positional(args, 2)?;
                let holder = self.expr(inputs[0], Some(&mv))?;
                let target = self.expr(inputs[1], Some(&mv))?;
                (
                    me,
                    K::MemoryEffectAtomic {
                        kind: n::AtomicMemoryEffectKind::Connect,
                        view: Some(Box::new(holder)),
                        target: Some(Box::new(target)),
                    },
                )
            }
            "mem_system" => {
                let _ = positional(args, 0)?;
                (
                    me,
                    K::MemoryEffectAtomic {
                        kind: n::AtomicMemoryEffectKind::System,
                        view: None,
                        target: None,
                    },
                )
            }
            "mem_empty_effect" => {
                let _ = positional(args, 0)?;
                (
                    me,
                    K::MemoryEffectAtomic {
                        kind: n::AtomicMemoryEffectKind::Empty,
                        view: None,
                        target: None,
                    },
                )
            }
            "mem_empty_view" => {
                let _ = positional(args, 0)?;
                (mv, K::MemoryViewEmpty)
            }
            "mem_union_view" => {
                let inputs = positional(args, 1)?;
                let view = self.expr(inputs[0], Some(&mv))?;
                return self.finish_value_expression(expr, expected, view.ty, view.kind);
            }
            "mem_separated" => {
                let inputs = positional(args, 2)?;
                let a = self.expr(inputs[0], Some(&mv))?;
                let b = self.expr(inputs[1], Some(&mv))?;
                (p(P::Bool), K::MemorySeparated(Box::new(a), Box::new(b)))
            }
            "mem_str_view" => {
                let inputs = positional(args, 1)?;
                let s = self.expr(inputs[0], Some(&p(P::Str)))?;
                (mv, K::MemoryStrView(Box::new(s)))
            }
            "mem_addr_ptr" => {
                let inputs = positional(args, 1)?;
                let addr = self.expr(inputs[0], None)?;
                let addr_shape = self.structural_type(&addr.ty, inputs[0].span)?;
                if addr_shape != p(P::Usize) && !matches!(addr_shape, Term::Pointer(_)) {
                    return Err(error(
                        inputs[0].span,
                        format!(
                            "`mem_addr_ptr` requires `usize` or pointer `*U`, found `{}`",
                            self.fmt_term(&addr.ty)
                        ),
                    )
                    .with_code(codes::TYPE_MISMATCH));
                }
                let target_ty = expected.cloned().ok_or_else(|| {
                    error(
                        expr.span,
                        "`mem_addr_ptr` requires an expected pointer type `*T`",
                    )
                    .with_code(codes::TYPE_MISMATCH)
                })?;
                let shape = self.structural_type(&target_ty, expr.span)?;
                if !matches!(shape, Term::Pointer(_)) {
                    return Err(error(
                        expr.span,
                        format!(
                            "`mem_addr_ptr` requires an expected pointer type `*T`, found `{}`",
                            self.fmt_term(&target_ty)
                        ),
                    )
                    .with_code(codes::TYPE_MISMATCH));
                }
                (target_ty, K::MemoryAddrPtr(Box::new(addr)))
            }
            _ => unreachable!("checked by is_memory_builtin_op"),
        };
        self.finish_value_expression(expr, expected, ty, kind)
    }

    /// Elaborate `outcomes` clause on a function or method declaration.
    pub(super) fn program_outcomes(
        &mut self,
        owner: OwnerId,
    ) -> Result<Option<n::OutcomeContract>, Error> {
        let Some((outcome, clause_span)) = self.program_outcomes.get(&owner).copied() else {
            return Ok(None);
        };
        let me = p(P::MemoryEffect);
        self.with_spec_context(|this| match outcome {
            hir::OutcomeExpr::Unconditional(eff) => {
                let checked = this.expr(eff, Some(&me))?;
                this.validate_spec_body(&checked, eff.span)?;
                Ok(Some(n::OutcomeContract::Unconditional {
                    effect: checked,
                    source: source(clause_span),
                }))
            }
            hir::OutcomeExpr::Cases(cases) => {
                if cases.is_empty() {
                    return Err(error(
                        clause_span,
                        "conditional outcomes requires at least one case arm",
                    ));
                }
                let mut out_cases = Vec::with_capacity(cases.len());
                for (index, case) in cases.iter().enumerate() {
                    if case.condition.is_none() && index + 1 != cases.len() {
                        return Err(error(
                            case.span,
                            "`else` arm in `outcomes` must be the final case",
                        ));
                    }
                    let condition = match case.condition {
                        Some(cond) => {
                            let checked = this.boolean_predicate(cond)?;
                            if !this.program_predicate_shape(&checked, true, cond.span)? {
                                return Err(error(
                                    cond.span,
                                    "outcomes case condition requires a supported effect-free bool predicate",
                                ));
                            }
                            this.validate_spec_body_allow_static_snapshot(&checked, cond.span)?;
                            Some(checked)
                        }
                        None => None,
                    };
                    let effect = this.expr(case.effect, Some(&me))?;
                    this.validate_spec_body(&effect, case.effect.span)?;
                    out_cases.push(n::OutcomeCase {
                        label: case.label.map(|id| id.name.as_str().to_string()),
                        condition,
                        effect,
                        source: source(case.span),
                    });
                }
                Ok(Some(n::OutcomeContract::Conditional {
                    cases: out_cases,
                    source: source(clause_span),
                }))
            }
        })
    }

    /// Elaborate `&r T` reachability targets from a return type or binding type annotation.
    pub(super) fn elaborate_reachability_targets(
        &mut self,
        ty_expr: Option<&Expr<'_>>,
    ) -> Result<Vec<n::ReachabilityTarget>, Error> {
        let Some(ty_expr) = ty_expr else {
            return Ok(Vec::new());
        };
        let raw_targets = extract_reachability_targets(ty_expr);
        if raw_targets.is_empty() {
            return Ok(Vec::new());
        }
        let mv = p(P::MemoryView);
        self.with_spec_context(|this| {
            let mut result = Vec::with_capacity(raw_targets.len());
            for target in raw_targets {
                let view = this.expr(target, Some(&mv))?;
                this.validate_spec_body(&view, target.span)?;
                result.push(n::ReachabilityTarget {
                    view,
                    source: source(target.span),
                });
            }
            Ok(result)
        })
    }

    /// Returns `true` if `expr` contains specification-only memory operations
    /// or calls to `spec fn` / `spec` trait methods (so it must remain inside a
    /// specification node and must not be lowered to runtime control flow).
    pub(super) fn expr_uses_spec_only(&self, expr: &n::Expr) -> bool {
        let mut found = false;
        let mut fuel = 100_000usize;
        let _ = nir::visit::expression(expr, &mut fuel, |node, _| {
            if found {
                return Ok(());
            }
            match &node.kind {
                K::MemoryCellView(_)
                | K::MemoryRefCellView { .. }
                | K::MemoryViewRoot(_)
                | K::MemoryViewUnion(_)
                | K::MemoryViewEmpty
                | K::MemoryStrView(_)
                | K::MemoryAddrPtr(_)
                | K::MemoryEffectAtomic { .. }
                | K::MemoryEffectJoin(..)
                | K::MemorySeparated(..) => {
                    found = true;
                }
                K::Function(id)
                | K::FunctionInstance {
                    declaration: id, ..
                } if self.safety_contracts.is_spec(*id)
                    || self
                        .source_declarations
                        .owner(*id)
                        .is_some_and(|owner| self.is_spec_function(owner)) =>
                {
                    found = true;
                }
                K::TraitMethod {
                    interface, member, ..
                } if self
                    .checked_traits
                    .iter()
                    .find(|t| t.declaration == *interface)
                    .and_then(|t| t.methods.iter().find(|m| m.declaration == *member))
                    .is_some_and(|m| m.is_spec) =>
                {
                    found = true;
                }
                _ => {}
            }
            Ok(())
        });
        found
    }

    /// Record the interface visibility boundary for a declaration in `self.contract_boundaries`.
    pub(super) fn record_contract_boundary(&mut self, owner: OwnerId, decl_id: DeclarationId) {
        let boundary = if self
            .package
            .item(owner)
            .is_some_and(|item| matches!(item.kind, ItemKind::Case(..)))
        {
            n::ContractBoundary::CaseDef
        } else if self
            .self_containers
            .get(&owner)
            .and_then(|c| self.package.item(*c))
            .is_some_and(|item| {
                matches!(
                    &item.kind,
                    ItemKind::Trait(_)
                        | ItemKind::Impl(hir::item::ImplDef {
                            trait_ref: Some(_),
                            ..
                        })
                )
            })
        {
            n::ContractBoundary::TraitMethod
        } else if self.package.is_public(owner) {
            n::ContractBoundary::Public
        } else {
            n::ContractBoundary::Private
        };
        if boundary.is_interface_boundary() {
            self.contract_boundaries.insert(decl_id, boundary);
        }
    }

    /// For a specialized instance or ordinary behavior check of an open
    /// trait-implementation method, inherit omitted `outcomes` and `&r T`
    /// return reachability from the trait method contract, substituting `Self`,
    /// interface arguments, specialized/rigid declaration parameters, and
    /// parameter `LocalId`s.
    pub(super) fn inherit_open_trait_memory_contracts(
        &mut self,
        owner: OwnerId,
        sig: &hir::FnSig<'_>,
        outcomes: &mut Option<n::OutcomeContract>,
        result_reachability: &mut Vec<n::ReachabilityTarget>,
        span: Span,
    ) -> Result<(), Error> {
        if outcomes.is_some() && !result_reachability.is_empty() {
            return Ok(());
        }
        let Some(&parent) = self.self_containers.get(&owner) else {
            return Ok(());
        };
        let original = declaration(self.package, &self.package_identities, parent);
        let impl_decl = self
            .implementation_relationships
            .get(&original)
            .copied()
            .unwrap_or(original);
        let Some(implementation) = self
            .checked_implementations
            .iter()
            .find(|i| i.declaration == impl_decl)
        else {
            return Ok(());
        };
        let Some(interface_id) = implementation.interface else {
            return Ok(());
        };
        let Some(trait_def) = self.checked_traits.by_id(interface_id) else {
            return Ok(());
        };
        let Some(item) = self.package.item(owner) else {
            return Ok(());
        };
        let method_name = item.ident.name.as_str();
        let is_comptime = sig.modifiers.is_comptime;
        let Some(method) = trait_def.methods.iter().find(|m| {
            m.name == method_name && m.signature.is_comptime_callable() == is_comptime
        }) else {
            return Ok(());
        };
        if method.program.outcomes.is_none() && method.program.result_reachability.is_empty() {
            return Ok(());
        }
        let owner_type_params = self
            .type_parameters
            .get(&owner)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if owner_type_params.len() < implementation.type_parameters.len() {
            return Ok(());
        }
        let param_domains_map = self.implementation_index.parameter_domains();
        let domain_of = |id: &DeclarationId| -> Term {
            param_domains_map
                .get(id)
                .cloned()
                .unwrap_or_else(|| p(P::Type))
        };
        let resolve_param = |id: &DeclarationId| -> Term {
            if let Some(value) = self.alias_substitution.get(id) {
                return value.clone();
            }
            Term::Rigid {
                declaration: *id,
                sort: param_domains_map
                    .get(id)
                    .map_or(Sort::Type, Sort::of_comptime_domain),
            }
        };
        let prefix = &owner_type_params[..implementation.type_parameters.len()];
        let prefix_inputs: Vec<Term> = prefix.iter().map(&resolve_param).collect();
        let owner_domains: Vec<Term> = implementation
            .type_parameters
            .iter()
            .map(&domain_of)
            .collect();
        let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let owner_subst = nir::DeclarationSubstitution::bounded(
            &implementation.type_parameters,
            &owner_domains,
            &prefix_inputs,
            &[],
            &mut fuel,
        )
        .map_err(|e| error(span, e.to_string()))?;

        let mut method_arguments = Vec::with_capacity(
            1 + implementation.interface_arguments.len() + method.type_parameters.len(),
        );
        method_arguments.push(
            owner_subst
                .instantiate_bounded(&implementation.subject, &mut fuel)
                .map_err(|e| error(span, e.to_string()))?,
        );
        for arg in &implementation.interface_arguments {
            method_arguments.push(
                owner_subst
                    .instantiate_bounded(arg, &mut fuel)
                    .map_err(|e| error(span, e.to_string()))?,
            );
        }
        for id in &owner_type_params[implementation.type_parameters.len()..] {
            method_arguments.push(resolve_param(id));
        }
        let parameter_ids: Vec<DeclarationId> = trait_def
            .parameters_with_self()
            .into_iter()
            .chain(method.type_parameters.iter().copied())
            .collect();
        if parameter_ids.len() != method_arguments.len() {
            return Ok(());
        }
        let parameter_domains: Vec<Term> = parameter_ids.iter().map(&domain_of).collect();
        let frames = self.call_input_frames();
        let mut contract = method
            .program
            .instantiate_declaration_parameters(
                &parameter_ids,
                &parameter_domains,
                &method_arguments,
                &frames,
                &mut fuel,
            )
            .map_err(|e| error(span, e.to_string()))?;

        if method.parameter_bindings.len() != sig.params.len() {
            return Ok(());
        }
        let bindings: BTreeMap<n::LocalId, n::LocalId> = method
            .parameter_bindings
            .iter()
            .copied()
            .zip(sig.params.iter().map(|parameter| local(parameter.hir_id)))
            .collect();

        if outcomes.is_none()
            && let Some(mut trait_outcomes) = contract.outcomes.take()
        {
            for expr in trait_outcomes.expressions_mut() {
                nir::contracts::remap_predicate_metered(expr, &bindings, &mut fuel)
                    .map_err(|e| error(span, e))?;
            }
            *outcomes = Some(trait_outcomes);
        }
        if result_reachability.is_empty() && !contract.result_reachability.is_empty() {
            for target in &mut contract.result_reachability {
                nir::contracts::remap_predicate_metered(&mut target.view, &bindings, &mut fuel)
                    .map_err(|e| error(span, e))?;
            }
            *result_reachability = contract.result_reachability;
        }
        Ok(())
    }
}

fn is_cell_addressable_place(expr: &n::Expr) -> bool {
    match &expr.kind {
        K::Local(_)
        | K::Field { .. }
        | K::AnonymousField { .. }
        | K::ReadPointer(_)
        | K::PointerField { .. }
        | K::PointerAnonymousField { .. }
        | K::StaticAddress(_) => true,
        K::AssertReachability { value, .. } | K::UnsafeScope(value) => {
            is_cell_addressable_place(value)
        }
        _ => false,
    }
}
