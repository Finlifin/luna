//! Instance-local inputs linked to declaration-side signatures after lowering.
use crate::{LoweringContext, expr::ExprContext};
use ast::{NodeIndex, NodeKind};
use diagnostic::{DiagnosticContext, FlurryError};
use hir::{
    ExprKind, HirArena, HirId, OwnerId, Package, body::Body, common::Ident, item::*, owner::*,
};
use resolve::{BindingKind, RibKind};

/// Declaration-bound code inputs use distinct identities for clause inputs
/// and function parameters. Port completion never keys a code value by name.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BodyBinding {
    Clause(resolve::DefId),
    Parameter(HirId),
}

impl<'hir, 'ast, 'resolver: 'ast> LoweringContext<'hir, 'ast, 'resolver> {
    pub(crate) fn lower_function_template_instance(
        &mut self,
        node: NodeIndex,
        modifiers: FnModifiers,
    ) -> OwnerId {
        let (kind, span, children) = self.ast.get_node(node).unwrap();
        let explicit = kind == NodeKind::FunctionTemplateInstanceWithParams;
        if explicit && !modifiers.is_quote {
            self.emit_malformed(
                "explicit function template instance parameters require quote fn",
                span,
            );
            return self.make_error_item(span);
        }
        let template_node = children[if explicit { 2 } else { 1 }];
        let body_node = children[if explicit { 4 } else { 2 }];
        if modifiers.is_comptime {
            self.emit_malformed(
                "function template instances cannot be comptime functions",
                span,
            );
        }
        let owner = self.package.alloc_owner_id();
        let previous = self.current_owner;
        self.current_owner = owner;
        self.ensure_owner_counter();
        let ident = self.node_to_ident(children[0]);
        if let Ok(binding) = self.resolve(ident) {
            if let BindingKind::Definition(definition, _) = binding.kind {
                self.package.bind_definition(definition, owner);
            }
        }
        let template = self.lower_expr(ExprContext::Type, template_node);
        let mut head = &template;
        while let ExprKind::NFApplication(callee, _) = head.kind {
            head = callee;
        }
        let names = match head.kind {
            ExprKind::ResolvedDef { def_id, .. } => self
                .resolver
                .find_scope_for_def(def_id)
                .and_then(|scope| self.resolver.scope_tree().get(scope))
                .and_then(|scope| scope.function_parameters.clone()),
            _ => None,
        };
        let Some(mut names) = names else {
            self.emit_unsupported_node(
                "function template instance requires a declared parameter interface",
                span,
            );
            self.current_owner = previous;
            return self.make_error_item(span);
        };
        let body_context = match head.kind {
            ExprKind::ResolvedDef { def_id, .. } => self
                .resolver
                .find_scope_for_def(def_id)
                .and_then(|scope| self.resolver.scope_tree().get(scope))
                .and_then(|scope| scope.function_body_context.clone()),
            _ => None,
        };
        if let Some((body, _)) = &body_context {
            names.retain(|(name, _)| name != body);
        }
        let inherited_clauses = match head.kind {
            ExprKind::ResolvedDef { def_id, .. } => self
                .resolver
                .find_scope_for_def(def_id)
                .and_then(|scope| self.resolver.scope_tree().get(scope))
                .map(|scope| scope.items.clauses().to_vec())
                .unwrap_or_default(),
            _ => vec![],
        };
        let rib = self.local_enter(RibKind::FnParam);
        let mut clause_bindings = Vec::new();
        for clause in inherited_clauses {
            if let BindingKind::ClauseParam(formal, site) = clause.binding.kind {
                let index = self.package.next_definition_index();
                let Some(next) = index.checked_add(1) else {
                    self.emit_malformed("function template clause identity exhausted", span);
                    continue;
                };
                self.package.reserve_definition_prefix(next);
                let binding = hir::common::DefId { index, ..formal };
                self.define_symbol(
                    Ident::new(clause.name, span),
                    BindingKind::ClauseParam(binding, site),
                );
                clause_bindings.push(FunctionTemplateClause { formal, binding });
            }
        }
        let parameter_rib = self.local_enter(RibKind::FnParam);
        let mut parameters = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let explicit_parameters = if explicit {
            let mut lowered = Vec::new();
            for node in self
                .ast
                .get_multi_child_slice(children[1])
                .unwrap_or(&[])
                .to_vec()
            {
                if let Some(mut parameter) = self.lower_fn_param(node) {
                    let is_case = matches!(parameter.ty.kind, hir::common::TyParamKind::Case(_));
                    if !is_case && !seen.insert(parameter.name.name) {
                        self.emit_malformed(
                            "duplicate function template instance parameter",
                            parameter.span,
                        );
                    }
                    parameter.index = lowered.len() as u32;
                    if !is_case {
                        self.define_fn_param(parameter.name, node, parameter.hir_id);
                    }
                    parameters.push(FunctionTemplateInput {
                        name: parameter.name,
                        binding: parameter.hir_id,
                        formal: None,
                    });
                    lowered.push(parameter);
                }
            }
            if matches!(
                lowered.first().map(|parameter| &parameter.ty.kind),
                Some(hir::common::TyParamKind::Case(_))
            ) && lowered.len() < names.len()
            {
                let site = self.ast_node_ref(node);
                let start = lowered.len();
                for (offset, (name, param_span)) in names.into_iter().skip(start).enumerate() {
                    let index = (start + offset) as u32;
                    let name = Ident::new(name, param_span);
                    if !seen.insert(name.name) {
                        self.emit_malformed("duplicate function template parameter", param_span);
                    }
                    let binding = self.next_hir_id();
                    self.expanded_locals.insert((site, index), binding);
                    self.define_symbol(name, BindingKind::ExpandedLocal(site, index));
                    parameters.push(FunctionTemplateInput {
                        name,
                        binding,
                        formal: None,
                    });
                }
            }
            Some(self.arena.alloc_fn_param_slice(lowered))
        } else {
            let site = self.ast_node_ref(node);
            for (index, (name, span)) in names.into_iter().enumerate() {
                let name = Ident::new(name, span);
                if !seen.insert(name.name) {
                    self.emit_malformed("duplicate function template parameter", span);
                }
                let binding = self.next_hir_id();
                self.expanded_locals.insert((site, index as u32), binding);
                self.define_symbol(name, BindingKind::ExpandedLocal(site, index as u32));
                parameters.push(FunctionTemplateInput {
                    name,
                    binding,
                    formal: None,
                });
            }
            None
        };
        let mut body_ports = Vec::new();
        let body_rib = if let Some((_, names)) = body_context {
            // The supplied body sees only the contextual ports, not the
            // template's private parameters or its code-valued body slot.
            self.local_exit(parameter_rib);
            let body_rib = self.local_enter(RibKind::FnParam);
            let site = self.ast_node_ref(node);
            let mut seen = std::collections::HashSet::new();
            for (index, (name, span)) in names.into_iter().enumerate() {
                if !seen.insert(name) {
                    self.emit_malformed("duplicate function template context binding", span);
                    continue;
                }
                let name = Ident::new(name, span);
                let binding = self.next_hir_id();
                let index = (parameters.len() + index) as u32;
                self.expanded_locals.insert((site, index), binding);
                self.define_symbol(name, BindingKind::ExpandedLocal(site, index));
                body_ports.push(FunctionTemplateInput {
                    name,
                    binding,
                    formal: None,
                });
            }
            body_rib
        } else {
            parameter_rib
        };
        let value = self.lower_expr(ExprContext::RuntimeFunctionBody, body_node);
        let body = self.alloc_body(
            HirId::make_owner(owner),
            Body {
                params: &[],
                value: self.arena.alloc_expr(value),
            },
        );
        self.local_exit(body_rib);
        self.local_exit(rib);
        let item = self.arena.alloc_item(Item {
            owner_id: owner,
            ident,
            span,
            kind: ItemKind::FunctionTemplateInstance {
                template: self.arena.alloc_expr(template),
                signature: None,
                explicit_parameters,
                parameters,
                clause_bindings,
                body_interface: None,
                body_ports,
                modifiers,
                body,
            },
        });
        self.package.insert_owner(
            owner,
            OwnerInfo {
                node: OwnerNode::Item(item),
                nodes: OwnerNodes::new(),
            },
        );
        self.package
            .pending_semantics
            .push((span, "function template expansion".into()));
        self.current_owner = previous;
        owner
    }
}

pub(crate) fn link<'hir>(
    package: &mut Package<'hir>,
    arena: &'hir HirArena,
    diagnostics: &DiagnosticContext<'_>,
) {
    link_from_owner(package, arena, diagnostics, 0);
}

pub(crate) fn link_from_owner<'hir>(
    package: &mut Package<'hir>,
    arena: &'hir HirArena,
    diagnostics: &DiagnosticContext<'_>,
    min_owner_raw: u32,
) {
    let instances = package
        .owners()
        .filter_map(|(owner, info)| {
            (owner.def_id.raw() >= min_owner_raw
                && matches!(
                    info.node.expect_item().kind,
                    ItemKind::FunctionTemplateInstance { .. }
                ))
            .then_some(owner)
        })
        .collect::<Vec<_>>();
    for owner in instances {
        let mut item = package.item(owner).unwrap().clone();
        let ItemKind::FunctionTemplateInstance {
            template,
            signature,
            explicit_parameters,
            parameters,
            body_interface,
            body_ports,
            ..
        } = &mut item.kind
        else {
            unreachable!()
        };
        let checked = (|| {
            let mut head = *template;
            while let ExprKind::NFApplication(callee, _) = head.kind {
                head = callee;
            }
            let ExprKind::ResolvedDef { def_id, .. } = head.kind else {
                return Err("function template head must have a declaration identity");
            };
            let declaration = package
                .definition_owner(def_id)
                .and_then(|owner| package.item(owner))
                .ok_or("function template declaration is missing from HIR")?;
            let (ItemKind::Fn(formal, _) | ItemKind::FnDeclaration(formal)) = &declaration.kind
            else {
                return Err("function instance target is not a template declaration");
            };
            if !formal.modifiers.is_function_template {
                return Err("function instance target is not a function template");
            }
            let body_parameters = formal
                .params
                .iter()
                .filter(|parameter| {
                    matches!(declaration.kind, ItemKind::Fn(..))
                        && parameter.ty.is_quote()
                        && parameter.ty.is_lambda()
                })
                .collect::<Vec<_>>();
            if body_parameters.len() > 1 {
                return Err("function template requires a unique quote-lambda body interface");
            }
            if let Some(parameter) = body_parameters.first() {
                if !matches!(declaration.kind, ItemKind::Fn(..)) {
                    return Err("contextual body parameter requires a shared template body");
                }
                let hir::common::TyParamKind::Positional(ty) = parameter.ty.kind else {
                    return Err(
                        "function template body requires a contextual expression interface",
                    );
                };
                let ExprKind::ContextualExprType(formals, _) = &ty.kind else {
                    return Err(
                        "function template body interface must be an explicit contextual expression type",
                    );
                };
                if body_ports.len() != formals.len()
                    || body_ports
                        .iter()
                        .zip(formals)
                        .any(|(actual, formal)| actual.name.name != formal.name.name)
                {
                    return Err(
                        "function template body ports disagree with its declared interface",
                    );
                }
                for (actual, formal) in body_ports.iter_mut().zip(formals) {
                    actual.formal = Some(formal.hir_id);
                }
                *body_interface = Some(FunctionTemplateInterface {
                    parameter: parameter.hir_id,
                    ty,
                });
            } else if !body_ports.is_empty() {
                return Err("signature-only template has unexpected body ports");
            }
            let ordinary = formal
                .params
                .iter()
                .filter(|parameter| {
                    !body_parameters
                        .iter()
                        .any(|body| body.hir_id == parameter.hir_id)
                })
                .collect::<Vec<_>>();
            if let Some(explicit) = explicit_parameters {
                let has_case = explicit.iter().enumerate().any(|(index, parameter)| {
                    matches!(parameter.ty.kind, hir::common::TyParamKind::Case(_))
                        || index > 0
                            && matches!(parameter.ty.kind, hir::common::TyParamKind::Case(_))
                });
                if has_case {
                    if !matches!(
                        explicit.first().map(|parameter| &parameter.ty.kind),
                        Some(hir::common::TyParamKind::Case(_))
                    ) || explicit.iter().skip(1).any(|parameter| {
                        matches!(parameter.ty.kind, hir::common::TyParamKind::Case(_))
                    }) {
                        return Err(
                            "case parameter is only valid as the first arm pattern parameter",
                        );
                    }
                    if !body_ports.is_empty() {
                        return Err("match arm template instance cannot carry a body interface");
                    }
                    if parameters.len() != ordinary.len() {
                        return Err("function template instance parameter count mismatch");
                    }
                    for (index, (input, parameter)) in
                        parameters.iter_mut().zip(ordinary.iter()).enumerate()
                    {
                        if index >= explicit.len()
                            && !(parameter.ty.is_implicit() && parameter.ty.is_quote())
                        {
                            return Err("function template instance parameter count mismatch");
                        }
                        if index >= explicit.len() && input.name.name != parameter.name.name {
                            return Err("function template inherited parameter name mismatch");
                        }
                        if index > 0 && index < explicit.len() {
                            let param = &explicit[index];
                            if !(param.ty.is_implicit() && param.ty.is_quote())
                                || !(parameter.ty.is_implicit() && parameter.ty.is_quote())
                            {
                                return Err(
                                    "match arm template instance extra parameters must be implicit quote inputs",
                                );
                            }
                            if input.name.name != parameter.name.name {
                                return Err("function template inherited parameter name mismatch");
                            }
                        }
                        input.formal = Some(parameter.hir_id);
                    }
                } else {
                    if parameters.len() != ordinary.len() {
                        return Err("function template instance parameter count mismatch");
                    }
                    for (input, parameter) in parameters.iter_mut().zip(ordinary) {
                        input.formal = Some(parameter.hir_id);
                    }
                }
            } else {
                if parameters.len() != ordinary.len() {
                    return Err("function template instance parameter count mismatch");
                }
                for (input, parameter) in parameters.iter_mut().zip(ordinary) {
                    if input.name.name != parameter.name.name {
                        return Err("function template inherited parameter name mismatch");
                    }
                    input.formal = Some(parameter.hir_id);
                }
            }
            *signature = Some(formal.clone());
            Ok(())
        })();
        if let Err(message) = checked {
            crate::LoweringError::malformed_ast(message, item.span)
                .emit(diagnostics, rustc_span::BytePos(0));
        }
        let mut info = package.owner(owner).unwrap().clone();
        info.node = OwnerNode::Item(arena.alloc_item(item));
        package.insert_owner(owner, info);
    }
}
