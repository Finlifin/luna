//! Instantiate signatures and shared-body bindings before function elaboration.
//! Declaration identities are retained; no source text or type heads are expanded.
use super::{Error, error};
use hir::clause::ClauseConstraintKind as C;
use hir::common::{Arg, TyParam, TyParamKind as T};
use hir::{Expr, ExprKind as E, HirArena, HirId, ItemKind, OwnerId, Package};
use std::collections::{BTreeMap, BTreeSet};

impl super::Checker<'_, '_> {
    pub(super) fn check_template_parameter_annotation(
        &mut self,
        parameter: &hir::common::FnParam<'_>,
        inherited: &super::open_functions::Annotation,
    ) -> Result<(), Error> {
        let Some(annotation) = parameter.template_annotation else {
            return Ok(());
        };
        if matches!(annotation.kind, E::TyPlaceholder) {
            return Ok(());
        }
        let explicit = self.signature_annotation(annotation)?;
        use super::open_functions::Annotation;
        // Both annotations are interpreted in this instance's ordered input
        // telescope. Referring to the same earlier Type value is an identity
        // proof, even when that value's domain still awaits invocation.
        if let (Annotation::InputType { slot: inherited }, Annotation::InputType { slot: explicit }) =
            (inherited, &explicit)
            && inherited == explicit
        {
            return Ok(());
        }
        let (Annotation::Known(inherited), Annotation::Known(explicit)) = (inherited, explicit)
        else {
            return Err(error(
                annotation.span,
                "deferred function template parameter compatibility is not implemented",
            ));
        };
        // Both directions are required: ordinary expression checking permits
        // a diverging result at any expected type, but that is not equality of
        // a template's input domains.
        self.require(&explicit, inherited, annotation.span)?;
        self.require(inherited, &explicit, annotation.span)
    }
}

mod applications;
mod generation_attributes;
mod generation_inputs;

pub(super) use generation_inputs::{
    GenerationBinding, execution_draft, input_draft, input_group, subject_draft, value_draft,
};

mod member_clone;

pub(super) use generation_attributes::relocate as relocate_generation_attributes;

mod local_definitions;
mod patterns;
mod resolution;

pub(super) use member_clone::{ClonedMember, clone_member_with_inputs};

pub(super) fn expand<'h>(source: &Package<'h>, arena: &'h HirArena) -> Result<Package<'h>, Error> {
    let mut package = source.clone();
    // Check shared declarations under abstract code evidence; instances get
    // their own concrete code input and fresh setup bindings below.
    for (owner, info) in source.owners() {
        let item = info.node.expect_item();
        if let ItemKind::Fn(formal, body) = &item.kind {
            if !formal.modifiers.is_function_template
                || source.function_template_bodies.contains_key(&owner)
            {
                continue;
            }
            let inputs = formal
                .params
                .iter()
                .filter(|p| p.ty.is_quote() && p.ty.is_lambda())
                .collect::<Vec<_>>();
            if inputs.len() != 1 {
                return Err(error(
                    formal.span,
                    "function template expansion with zero or multiple body inputs is not yet implemented",
                ));
            }
            let parameter = inputs[0];
            let T::Positional(ty) = parameter.ty.kind else {
                return Err(error(
                    parameter.span,
                    "shared template requires a contextual expression interface",
                ));
            };
            if !matches!(ty.kind, E::ContextualExprType(..)) {
                return Err(error(
                    ty.span,
                    "shared template requires a contextual expression interface",
                ));
            }
            package.function_template_bodies.insert(
                owner,
                hir::item::FunctionTemplateBody {
                    interface: hir::item::FunctionTemplateInterface {
                        parameter: parameter.hir_id,
                        ty,
                    },
                    ports: vec![],
                    supplied: None,
                },
            );
            let mut sig = formal.clone();
            sig.params = arena.alloc_fn_param_slice(
                formal
                    .params
                    .iter()
                    .filter(|p| p.hir_id != parameter.hir_id)
                    .cloned()
                    .enumerate()
                    .map(|(index, mut param)| {
                        param.index = index as u32;
                        param
                    }),
            );
            let mut setup = package
                .body(*body)
                .ok_or_else(|| error(item.span, "missing template body"))?
                .clone();
            setup.params =
                arena.alloc_param_slice(sig.params.iter().map(hir::body::BodyParam::from_fn_param));
            package.insert_body(*body, setup);
            let mut expanded = item.clone();
            expanded.kind = ItemKind::Fn(sig, *body);
            let mut info = info.clone();
            info.node = hir::owner::OwnerNode::Item(arena.alloc_item(expanded));
            package.insert_owner(owner, info);
        }
    }
    for (owner, info) in source.owners() {
        let item = info.node.expect_item();
        let ItemKind::FunctionTemplateInstance {
            template,
            signature,
            explicit_parameters,
            parameters,
            clause_bindings,
            modifiers,
            body,
            body_interface,
            body_ports,
        } = &item.kind
        else {
            continue;
        };
        let formal = signature
            .as_ref()
            .ok_or_else(|| error(item.span, "unlinked function template signature"))?;
        let ordinary = formal
            .params
            .iter()
            .filter(|p| {
                body_interface
                    .as_ref()
                    .is_none_or(|body| p.hir_id != body.parameter)
            })
            .collect::<Vec<_>>();
        if ordinary.len() != parameters.len()
            || ordinary
                .iter()
                .zip(parameters)
                .any(|(p, input)| input.formal != Some(p.hir_id))
        {
            return Err(error(
                item.span,
                "invalid function template parameter correspondence",
            ));
        }
        let is_arm_instance = explicit_parameters
            .is_some_and(|explicit| explicit.iter().any(|p| matches!(p.ty.kind, T::Case(_))));
        if let Some(explicit) = explicit_parameters {
            let valid = if is_arm_instance {
                explicit.len() <= parameters.len()
                    && explicit
                        .iter()
                        .zip(parameters)
                        .all(|(param, input)| param.hir_id == input.binding)
            } else {
                explicit.len() == parameters.len()
                    && explicit
                        .iter()
                        .zip(parameters)
                        .all(|(param, input)| param.hir_id == input.binding)
            };
            if !valid {
                return Err(error(
                    item.span,
                    "invalid explicit function template parameter correspondence",
                ));
            }
        }
        let template_head = if let E::NFApplication(head, _) = template.kind {
            head
        } else {
            *template
        };
        let template_owner = match template_head.kind {
            E::ResolvedDef { def_id, .. } => source.definition_owner(def_id),
            _ => None,
        };
        if let Some(template_owner) = template_owner {
            package
                .function_template_origins
                .insert(owner, template_owner);
        }
        if is_arm_instance
            && (!formal.modifiers.is_quote
                || formal.modifiers.is_comptime
                || !modifiers.is_quote
                || modifiers.is_comptime)
        {
            return Err(error(
                item.span,
                "case arm instance requires quote fn on both template and arm",
            ));
        }
        let applied = matches!(template.kind, E::NFApplication(..));
        // A separate identity namespace avoids collisions with the already-lowered body.
        let namespace = package.alloc_owner_id();
        let mut rebind = Rebind {
            source,
            arena,
            namespace,
            bindings: parameters
                .iter()
                .zip(ordinary.iter())
                .map(|(input, formal)| (formal.hir_id, input.binding))
                .collect(),
            budget: 100_000,
            bodies: Vec::new(),
            definitions: clause_bindings
                .iter()
                .map(|input| (input.formal, input.binding))
                .collect(),
            member_owner: None,
            captures: BTreeMap::new(),
            capture_uses: BTreeSet::new(),
            self_type: None,
            locals: Default::default(),
        };
        rebind.prepare_local_definitions(&mut package, template, owner)?;
        if clause_bindings.len() != formal.clause_params.len()
            || formal.clause_params.iter().any(|parameter| {
                parameter
                    .definition
                    .is_none_or(|id| !rebind.definitions.contains_key(&id))
            })
        {
            return Err(error(
                item.span,
                "invalid function template clause correspondence",
            ));
        }
        let mut sig = formal.clone();
        sig.clause_params = if applied {
            package.function_template_applications.insert(
                owner,
                hir::item::FunctionTemplateApplication {
                    template,
                    clauses: clause_bindings.clone(),
                },
            );
            &[]
        } else {
            rebind.clauses(formal.clause_params)?
        };
        let params = ordinary
            .iter()
            .zip(parameters)
            .enumerate()
            .map(|(index, (p, input))| {
                let mut p = rebind.parameter(p, 0)?;
                if let Some(explicit) = explicit_parameters {
                    if is_arm_instance && (index == 0 || index >= explicit.len()) {
                        // Index 0 matches via the case pattern; omitted trailing
                        // slots inherit the formal `implicit quote` parameters.
                    } else {
                        let explicit = &explicit[index];
                        if explicit.ty.flags != p.ty.flags {
                            return Err(error(explicit.span, "function template instance parameter markers must match the inherited interface"));
                        }
                        let annotation = match (&explicit.ty.kind, &p.ty.kind) {
                            (T::Positional(annotation), T::Positional(_))
                            | (T::Varadic(_, annotation), T::Varadic(..)) => annotation,
                            _ => return Err(error(explicit.span, "explicit function template parameter protocol compatibility is not implemented")),
                        };
                        // The inherited collector remains authoritative. An instance
                        // ascription checks its domain without replacing collection
                        // behavior or evaluating a second collector declaration.
                        p.template_annotation = Some(annotation);
                    }
                }
                p.hir_id = input.binding;
                p.name = input.name;
                p.index = index as u32;
                Ok(p)
            })
            .collect::<Result<Vec<_>, Error>>()?;
        sig.params = arena.alloc_fn_param_slice(params);
        sig.return_ty = formal.return_ty.map(|e| rebind.expr(e, 0)).transpose()?;
        sig.return_binding = formal.return_binding.map(|id| rebind.id(id));
        sig.clause_constraints = arena.alloc_clause_slice(
            formal
                .clause_constraints
                .iter()
                .map(|c| {
                    let mut c = c.clone();
                    c.hir_id = rebind.id(c.hir_id);
                    c.kind = match c.kind {
                        C::Requires(e) => C::Requires(rebind.expr(e, 0)?),
                        C::Ensures(e) => C::Ensures(rebind.expr(e, 0)?),
                        C::Decreases(e) => C::Decreases(rebind.expr(e, 0)?),
                        C::Outcome(outcome) => C::Outcome(match outcome {
                            hir::OutcomeExpr::Unconditional(e) => {
                                hir::OutcomeExpr::Unconditional(rebind.expr(e, 0)?)
                            }
                            hir::OutcomeExpr::Cases(cases) => {
                                let mut cloned = Vec::with_capacity(cases.len());
                                for case in cases {
                                    cloned.push(hir::OutcomeCase {
                                        label: case.label,
                                        condition: case
                                            .condition
                                            .map(|cond| rebind.expr(cond, 0))
                                            .transpose()?,
                                        effect: rebind.expr(case.effect, 0)?,
                                        span: case.span,
                                    });
                                }
                                hir::OutcomeExpr::Cases(arena.alloc_outcome_case_slice(cloned))
                            }
                        }),
                    };
                    Ok(c)
                })
                .collect::<Result<Vec<_>, Error>>()?,
        );
        sig.modifiers = *modifiers;
        sig.modifiers.is_pure |= formal.modifiers.is_pure;
        // Interface reuse cannot erase the declaration's unsafe call boundary.
        sig.modifiers.is_unsafe |= formal.modifiers.is_unsafe;
        let expanded_body = if let Some(interface) = body_interface {
            let head = if let E::NFApplication(head, _) = template.kind {
                head
            } else {
                template
            };
            let E::ResolvedDef { def_id, .. } = head.kind else {
                return Err(error(
                    template.span,
                    "shared template requires a declaration",
                ));
            };
            let target = source
                .definition_owner(def_id)
                .and_then(|owner| source.item(owner))
                .ok_or_else(|| error(template.span, "missing shared template declaration"))?;
            let ItemKind::Fn(_, setup) = target.kind else {
                return Err(error(
                    template.span,
                    "shared template requires a setup body",
                ));
            };
            let interface = hir::item::FunctionTemplateInterface {
                parameter: rebind.id(interface.parameter),
                ty: rebind.expr(interface.ty, 0)?,
            };
            let ports = body_ports
                .iter()
                .map(|port| {
                    let mut port = port.clone();
                    port.formal = port.formal.map(|id| rebind.id(id));
                    port
                })
                .collect();
            package.function_template_bodies.insert(
                owner,
                hir::item::FunctionTemplateBody {
                    interface,
                    ports,
                    supplied: Some(*body),
                },
            );
            rebind.body(setup, item.span, 0)?
        } else {
            *body
        };
        for (id, body) in rebind.bodies.drain(..) {
            package.insert_body(id, body);
        }
        rebind.publish_local_definitions(&mut package);
        for (arm_id, import_expr) in &source.match_arm_imports {
            if let Some(&new_arm_id) = rebind.bindings.get(arm_id) {
                let new_import_expr = rebind.expr(import_expr, 0)?;
                package
                    .match_arm_imports
                    .insert(new_arm_id, new_import_expr);
            }
        }
        for (id, evidence) in rebind.resolution(item.span)? {
            if let Some(plan) = evidence.trait_sources {
                package.trait_sources.insert(id, plan);
            }
            if let Some(origin) = evidence.source_origin {
                package.source_origins.insert(id, origin);
            }
            if let Some(value) = evidence.projection {
                package.member_projections.insert(id, value);
            }
            if let Some(value) = evidence.deferred {
                package.deferred_member_projections.insert(id, value);
            }
            if let Some(value) = evidence.access {
                package.member_access.insert(id, value);
            }
        }
        let mut body_value = package
            .body(expanded_body)
            .ok_or_else(|| error(item.span, "function template body missing"))?
            .clone();
        body_value.params =
            arena.alloc_param_slice(sig.params.iter().map(hir::body::BodyParam::from_fn_param));
        package.insert_body(expanded_body, body_value);
        for (site_id, locals) in &source.lexical_call_locals {
            if let Some(&new_site_id) = rebind.bindings.get(site_id) {
                let remapped = locals
                    .iter()
                    .map(|(name, target)| {
                        (
                            name.clone(),
                            rebind.bindings.get(target).copied().unwrap_or(*target),
                        )
                    })
                    .collect();
                package.lexical_call_locals.insert(new_site_id, remapped);
            }
        }
        let mut expanded = item.clone();
        if is_arm_instance {
            let template_owner = template_owner.ok_or_else(|| {
                error(
                    template.span,
                    "match arm template instance requires a declaration template",
                )
            })?;
            let Some([first_param, ..]) = explicit_parameters else {
                return Err(error(
                    template.span,
                    "match arm template instance requires an explicit case parameter",
                ));
            };
            let T::Case(case_pattern) = first_param.ty.kind else {
                return Err(error(
                    first_param.span,
                    "match arm template instance requires a case first parameter",
                ));
            };
            let (pattern, guard) = match &case_pattern.kind {
                hir::pattern::PatternKind::Guard(pat, guard) => (*pat, Some(*guard)),
                _ => (case_pattern, None),
            };
            package.quote_fn_arms.insert(
                owner,
                hir::item::QuoteFnArm {
                    template: *template,
                    template_owner,
                    clauses: clause_bindings.clone(),
                    pattern,
                    guard,
                    sig: sig.clone(),
                    body: expanded_body,
                    span: item.span,
                },
            );
            expanded.kind = ItemKind::FnDeclaration(sig);
        } else {
            expanded.kind = ItemKind::Fn(sig, expanded_body);
        }
        let mut info = info.clone();
        info.node = hir::owner::OwnerNode::Item(arena.alloc_item(expanded));
        package.insert_owner(owner, info);
    }
    package
        .pending_semantics
        .retain(|(_, feature)| feature != "function template expansion");
    Ok(package)
}

#[derive(Clone, Copy)]
pub(super) enum InputCapture {
    Definition(hir::common::DefId),
    Local(HirId),
}

struct Rebind<'s, 'h> {
    source: &'s Package<'h>,
    arena: &'h HirArena,
    namespace: OwnerId,
    bindings: BTreeMap<HirId, HirId>,
    budget: usize,
    bodies: Vec<(hir::BodyId, hir::body::Body<'h>)>,
    definitions: BTreeMap<hir::common::DefId, hir::common::DefId>,
    member_owner: Option<OwnerId>,
    captures: BTreeMap<HirId, InputCapture>,
    capture_uses: BTreeSet<hir::common::DefId>,
    self_type: Option<&'h Expr<'h>>,
    locals: local_definitions::Locals<'h>,
}

impl<'h> Rebind<'_, 'h> {
    fn charge(&mut self, span: rustc_span::Span, depth: usize) -> Result<(), Error> {
        if depth >= 128 || self.budget == 0 {
            return Err(error(
                span,
                "function template signature substitution budget exhausted",
            ));
        }
        self.budget -= 1;
        Ok(())
    }

    fn body(
        &mut self,
        id: hir::BodyId,
        span: rustc_span::Span,
        depth: usize,
    ) -> Result<hir::BodyId, Error> {
        self.charge(span, depth)?;
        let body = self
            .source
            .body(id)
            .ok_or_else(|| error(span, "function template signature body missing"))?
            .clone();
        let mut params = Vec::new();
        for param in body.params {
            let mut param = param.clone();
            param.hir_id = self.id(param.hir_id);
            param.ty = self.ty(&param.ty, depth + 1)?;
            params.push(param);
        }
        let value = self.expr(body.value, depth + 1)?;
        let id = hir::BodyId::new(self.id(id.hir_id));
        self.bodies.push((
            id,
            hir::body::Body {
                params: self.arena.alloc_param_slice(params),
                value,
            },
        ));
        Ok(id)
    }

    fn block(&mut self, block: &hir::Block<'h>, depth: usize) -> Result<&'h hir::Block<'h>, Error> {
        self.charge(block.span, depth)?;
        let depth = depth + 1;
        let stmts = block
            .stmts
            .iter()
            .map(|e| self.expr(e, depth).cloned())
            .collect::<Result<Vec<_>, _>>()?;
        let expr = block.expr.map(|e| self.expr(e, depth)).transpose()?;
        Ok(self.arena.alloc_block(hir::Block {
            hir_id: self.id(block.hir_id),
            stmts: self.arena.alloc_expr_slice(stmts),
            expr,
            span: block.span,
        }))
    }

    fn id(&mut self, id: HirId) -> HirId {
        // Nested bodies may have different owners with equal local indices.
        // Map the entire source identity, never only its local component.
        let next = HirId::new(
            self.namespace,
            hir::ItemLocalId::new(self.bindings.len() as u32 + 1),
        );
        *self.bindings.entry(id).or_insert(next)
    }

    fn parameter(
        &mut self,
        parameter: &hir::common::FnParam<'h>,
        depth: usize,
    ) -> Result<hir::common::FnParam<'h>, Error> {
        let mut parameter = parameter.clone();
        parameter.hir_id = self.id(parameter.hir_id);
        parameter.ty = self.ty(&parameter.ty, depth)?;
        parameter.template_annotation = parameter
            .template_annotation
            .map(|annotation| self.expr(annotation, depth))
            .transpose()?;
        Ok(parameter)
    }

    fn ty(&mut self, ty: &TyParam<'h>, depth: usize) -> Result<TyParam<'h>, Error> {
        self.charge(ty.span, depth)?;
        let depth = depth + 1;
        let mut ty = ty.clone();
        ty.hir_id = self.id(ty.hir_id);
        ty.kind = match ty.kind {
            T::Positional(e) => T::Positional(self.expr(e, depth)?),
            T::PositionalDependencyCatched(name, e) => {
                T::PositionalDependencyCatched(name, self.expr(e, depth)?)
            }
            T::Optional(name, e, default) => {
                T::Optional(name, self.expr(e, depth)?, self.expr(default, depth)?)
            }
            T::Varadic(name, e) => T::Varadic(name, self.expr(e, depth)?),
            T::Itself { is_ref } => T::Itself { is_ref },
            T::Case(pat) => T::Case(self.pattern(pat, depth)?),
        };
        Ok(ty)
    }

    fn substitutions(
        &mut self,
        substitutions: &[hir::expr::CodeSubstitution<'h>],
        depth: usize,
    ) -> Result<Vec<hir::expr::CodeSubstitution<'h>>, Error> {
        substitutions
            .iter()
            .map(|substitution| {
                Ok(hir::expr::CodeSubstitution {
                    port: substitution.port,
                    binding: self.expr(substitution.binding, depth)?,
                })
            })
            .collect()
    }

    fn code_context(
        &mut self,
        context: &[hir::expr::CodeContextBinding<'h>],
        depth: usize,
    ) -> Result<Vec<hir::expr::CodeContextBinding<'h>>, Error> {
        context
            .iter()
            .map(|binding| {
                Ok(hir::expr::CodeContextBinding {
                    hir_id: self.id(binding.hir_id),
                    name: binding.name,
                    ty: self.expr(binding.ty, depth)?,
                    default: binding
                        .default
                        .map(|value| self.expr(value, depth))
                        .transpose()?,
                })
            })
            .collect()
    }

    fn expr(&mut self, expr: &Expr<'h>, depth: usize) -> Result<&'h Expr<'h>, Error> {
        self.charge(expr.span, depth)?;
        let depth = depth + 1;
        if let E::ResolvedFnParam(name, id) | E::ResolvedLocal(name, id) = &expr.kind {
            if let Some(capture) = self.captures.get(id).copied() {
                let hir_id = self.id(expr.hir_id);
                return Ok(self.arena.alloc_expr(Expr {
                    hir_id,
                    span: expr.span,
                    kind: match capture {
                        InputCapture::Definition(def_id) => {
                            self.capture_uses.insert(def_id);
                            E::ResolvedDef {
                                name: *name,
                                def_id,
                                has_clause_param: false,
                            }
                        }
                        InputCapture::Local(id) => E::ResolvedLocal(*name, id),
                    },
                }));
            }
            if self.member_owner.is_some_and(|owner| id.owner != owner)
                && !self.bindings.contains_key(id)
            {
                return Err(error(
                    expr.span,
                    "generated member capture requires an explicit substitution",
                ));
            }
        }
        if matches!(expr.kind, E::TySelf) {
            if let Some(subject) = self.self_type {
                return self.expr(subject, depth);
            }
        }
        let kind = match &expr.kind {
            E::Item(owner) => E::Item(self.local_definition(*owner, expr.span, depth)?),
            // These are completed Type values, not source binders. Preserve
            // semantic identities and let ordinary destination admission check
            // closure, formation contracts and declaration availability again.
            E::DeliveredType(ty) => E::DeliveredType(ty.clone()),
            E::ResolvedClauseParam(name, id) => E::ResolvedClauseParam(
                *name,
                self.definitions.get(id).copied().ok_or_else(|| {
                    error(
                        expr.span,
                        "generated clause reference requires an explicit identity substitution",
                    )
                })?,
            ),
            E::ResolvedFnParam(name, id) => E::ResolvedFnParam(*name, self.id(*id)),
            E::ResolvedLocal(name, id) => E::ResolvedLocal(*name, self.id(*id)),
            E::ResolvedLoopLabel(name, id) => E::ResolvedLoopLabel(*name, self.id(*id)),
            // Positional placeholders belong to their tactic boundary, not to
            // the declaration's HIR-local namespace. Clone the boundary body
            // normally so captured template inputs still get fresh identities.
            E::TacticParameter(index) => E::TacticParameter(*index),
            E::TacticArgument(value) => E::TacticArgument(self.expr(value, depth)?),
            E::CodeQuote(value, substitutions) => E::CodeQuote(
                self.expr(value, depth)?,
                self.substitutions(substitutions, depth)?,
            ),
            E::CodePatternQuote(pattern, substitutions) => E::CodePatternQuote(
                self.pattern(pattern, depth)?,
                self.substitutions(substitutions, depth)?,
            ),
            E::CodeSplice(value, substitutions) => E::CodeSplice(
                self.expr(value, depth)?,
                self.substitutions(substitutions, depth)?,
            ),
            E::ContextualExprType(context, result) => E::ContextualExprType(
                self.code_context(context, depth)?,
                self.expr(result, depth)?,
            ),
            E::ContextualPatternType(subject, context) => E::ContextualPatternType(
                self.expr(subject, depth)?,
                self.code_context(context, depth)?,
            ),
            E::BreakTo(id) => E::BreakTo(self.id(*id)),
            E::ContinueTo(id) => E::ContinueTo(self.id(*id)),
            E::ResolvedDef {
                name,
                def_id,
                has_clause_param,
            } => E::ResolvedDef {
                name: *name,
                def_id: self.definitions.get(def_id).copied().unwrap_or(*def_id),
                has_clause_param: *has_clause_param,
            },
            E::Builtin(_)
            | E::Lit(_)
            | E::TyType
            | E::TyVoid
            | E::TyNoReturn
            | E::TyAny
            | E::TyPlaceholder
            | E::TySelf
            | E::SelfValue
            | E::Unit
            | E::Null
            | E::Undefined
            | E::Break(_)
            | E::Continue(_)
            | E::RefinementSubject => expr.kind.clone(),
            E::Binary(op, a, b) => E::Binary(*op, self.expr(a, depth)?, self.expr(b, depth)?),
            E::Unary(op, a) => E::Unary(*op, self.expr(a, depth)?),
            E::If(cond, block, other) => E::If(
                self.expr(cond, depth)?,
                self.block(block, depth)?,
                other.map(|e| self.expr(e, depth)).transpose()?,
            ),
            E::Block(block) => E::Block(self.block(block, depth)?),
            E::UnsafeBlock(block) => E::UnsafeBlock(self.block(block, depth)?),
            E::ComptimeBlock(block) => E::ComptimeBlock(self.block(block, depth)?),
            E::Loop(block) => E::Loop(self.block(block, depth)?),
            E::Match(value, arms) => E::Match(self.expr(value, depth)?, self.arms(arms, depth)?),
            E::EffectHandle(value, arms) => {
                E::EffectHandle(self.expr(value, depth)?, self.arms(arms, depth)?)
            }
            E::InlineMatch(arms) => E::InlineMatch(self.arms(arms, depth)?),
            E::Let(decl) => {
                let mut decl = (*decl).clone();
                decl.hir_id = self.id(decl.hir_id);
                decl.pattern = self.pattern(&decl.pattern, depth)?.clone();
                decl.ty = decl.ty.map(|e| self.expr(e, depth)).transpose()?;
                decl.init = decl.init.map(|e| self.expr(e, depth)).transpose()?;
                decl.guard = decl.guard.map(|e| self.expr(e, depth)).transpose()?;
                decl.otherwise = decl.otherwise.map(|e| self.expr(e, depth)).transpose()?;
                E::Let(self.arena.alloc_let_decl(decl))
            }
            E::Assign(a, b) => E::Assign(self.expr(a, depth)?, self.expr(b, depth)?),
            E::AssignOp(op, a, b) => E::AssignOp(*op, self.expr(a, depth)?, self.expr(b, depth)?),
            E::When(arms) => {
                let arms = arms
                    .iter()
                    .map(|arm| {
                        Ok(hir::expr::CondictionArm {
                            hir_id: self.id(arm.hir_id),
                            cond: arm.cond.map(|e| self.expr(e, depth)).transpose()?,
                            body: self.expr(arm.body, depth)?,
                            span: arm.span,
                        })
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                E::When(self.arena.alloc_cond_arm_slice(arms))
            }
            E::Closure(params, result, body) => {
                let params = params
                    .iter()
                    .map(|param| {
                        Ok(hir::expr::ClosureParam {
                            hir_id: self.id(param.hir_id),
                            pat: self.pattern(&param.pat, depth)?.clone(),
                            ty: param.ty.map(|e| self.expr(e, depth)).transpose()?,
                            span: param.span,
                        })
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                E::Closure(
                    self.arena.alloc_closure_param_slice(params),
                    result.map(|e| self.expr(e, depth)).transpose()?,
                    self.body(*body, expr.span, depth)?,
                )
            }
            E::PostLambdaBody(body) => E::PostLambdaBody(self.body(*body, expr.span, depth)?),
            E::For {
                label,
                pat,
                guard,
                iter,
                body,
            } => E::For {
                label: *label,
                pat: self.pattern(pat, depth)?,
                guard: guard.map(|e| self.expr(e, depth)).transpose()?,
                iter: self.expr(iter, depth)?,
                body: self.block(body, depth)?,
            },
            E::InlineFor {
                label,
                pat,
                iter,
                body,
            } => E::InlineFor {
                label: *label,
                pat: self.pattern(pat, depth)?,
                iter: self.expr(iter, depth)?,
                body: self.expr(body, depth)?,
            },
            E::InlineIf {
                cond,
                then_expr,
                else_expr,
            } => E::InlineIf {
                cond: self.expr(cond, depth)?,
                then_expr: self.expr(then_expr, depth)?,
                else_expr: else_expr.map(|e| self.expr(e, depth)).transpose()?,
            },
            E::Semi(e) => E::Semi(self.expr(e, depth)?),
            E::Assumes(e) => E::Assumes(self.expr(e, depth)?),
            E::Asserts(e) => E::Asserts(self.expr(e, depth)?),
            E::Invariant(e) => E::Invariant(self.expr(e, depth)?),
            E::Decreases(e) => E::Decreases(self.expr(e, depth)?),
            E::InlineControl(e) => E::InlineControl(self.expr(e, depth)?),
            E::Defer(e) => E::Defer(self.expr(e, depth)?),
            E::EffectRequest(e) => E::EffectRequest(self.expr(e, depth)?),
            E::Await(e) => E::Await(self.expr(e, depth)?),
            E::ErrorNew(e) => E::ErrorNew(self.expr(e, depth)?),
            E::ErrorPropagate(e) => E::ErrorPropagate(self.expr(e, depth)?),
            E::OptionPropagate(e) => E::OptionPropagate(self.expr(e, depth)?),
            E::Resume(e) => E::Resume(e.map(|e| self.expr(e, depth)).transpose()?),
            E::ErrorHandle {
                value,
                before,
                arms,
                after,
            } => {
                let before = before
                    .map(|arm| self.arm(arm, depth))
                    .transpose()?
                    .map(|arm| self.arena.alloc_arm(arm));
                let after = after
                    .map(|arm| self.arm(arm, depth))
                    .transpose()?
                    .map(|arm| self.arena.alloc_arm(arm));
                E::ErrorHandle {
                    value: self.expr(value, depth)?,
                    before,
                    arms: self.arms(arms, depth)?,
                    after,
                }
            }
            E::Return(e) => E::Return(e.map(|e| self.expr(e, depth)).transpose()?),
            E::ConstantObjectEntry(value, index) => {
                E::ConstantObjectEntry(self.expr(value, depth)?, *index)
            }
            E::Projection(a, field) => E::Projection(self.expr(a, depth)?, *field),
            E::TyPtr(a) => E::TyPtr(self.expr(a, depth)?),
            E::TyOptional(a) => E::TyOptional(self.expr(a, depth)?),
            E::TyTraitObject(a) => E::TyTraitObject(self.expr(a, depth)?),
            E::LiftType(a) => E::LiftType(self.expr(a, depth)?),
            E::TyClosure(environment, signature) => {
                E::TyClosure(self.expr(environment, depth)?, self.expr(signature, depth)?)
            }
            E::TyClosureEnvironment(bindings) => {
                let bindings = bindings
                    .iter()
                    .map(|binding| {
                        Ok(hir::expr::ClosureEnvironmentBinding {
                            name: binding.name,
                            ty: self.expr(binding.ty, depth)?,
                            value: binding.value.map(|e| self.expr(e, depth)).transpose()?,
                        })
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                E::TyClosureEnvironment(
                    self.arena.alloc_closure_environment_binding_slice(bindings),
                )
            }
            E::TypeOf(a) => E::TypeOf(self.expr(a, depth)?),
            E::TakeOld(a) => E::TakeOld(self.expr(a, depth)?),
            E::TakeCell(a) => E::TakeCell(self.expr(a, depth)?),
            E::TakeRefCell { target, range } => E::TakeRefCell {
                target: self.expr(target, depth)?,
                range: range.map(|r| self.expr(r, depth)).transpose()?,
            },
            E::ReachabilityQualifiedType { targets, inner } => {
                let mut cloned = Vec::with_capacity(targets.len());
                for t in *targets {
                    cloned.push(self.expr(t, depth)?.clone());
                }
                E::ReachabilityQualifiedType {
                    targets: self.arena.alloc_expr_slice(cloned),
                    inner: self.expr(inner, depth)?,
                }
            }
            E::TakeBitVec(a) => E::TakeBitVec(self.expr(a, depth)?),
            E::TakeIntrinsic(a) => E::TakeIntrinsic(self.expr(a, depth)?),
            E::TakeAttribute(a) => E::TakeAttribute(self.expr(a, depth)?),
            E::TakeTagName(a) => E::TakeTagName(self.expr(a, depth)?),
            E::TakeTupleEnumerate(a) => E::TakeTupleEnumerate(self.expr(a, depth)?),
            E::TakeTupleIndexed(a) => E::TakeTupleIndexed(self.expr(a, depth)?),
            E::MultiDeref(a) => E::MultiDeref(self.expr(a, depth)?),
            E::Ref(a) => E::Ref(self.expr(a, depth)?),
            E::Deref(a) => E::Deref(self.expr(a, depth)?),
            E::TyFnArrow(a, b) => E::TyFnArrow(self.expr(a, depth)?, self.expr(b, depth)?),
            E::ErrorQualifiedType(a, b) => {
                E::ErrorQualifiedType(self.expr(a, depth)?, self.expr(b, depth)?)
            }
            E::EffectQualifiedType(a, b) => {
                E::EffectQualifiedType(self.expr(a, depth)?, self.expr(b, depth)?)
            }
            E::TraitBound(a, b) => E::TraitBound(self.expr(a, depth)?, self.expr(b, depth)?),
            E::Cast(a, b) => E::Cast(self.expr(a, depth)?, self.expr(b, depth)?),
            E::HandlerApplication(a, b) => {
                E::HandlerApplication(self.expr(a, depth)?, self.expr(b, depth)?)
            }
            E::DynCast(a, b) => E::DynCast(self.expr(a, depth)?, self.expr(b, depth)?),
            E::Range {
                start,
                end,
                inclusive,
            } => E::Range {
                start: start.map(|e| self.expr(e, depth)).transpose()?,
                end: end.map(|e| self.expr(e, depth)).transpose()?,
                inclusive: *inclusive,
            },
            E::LiteralConversion { literal, suffix } => E::LiteralConversion {
                literal: self.expr(literal, depth)?,
                suffix: *suffix,
            },
            E::Object(entries) => {
                let entries = entries
                    .iter()
                    .map(|entry| {
                        Ok(match entry {
                            hir::expr::ObjectEntry::Value(e) => {
                                hir::expr::ObjectEntry::Value(self.expr(e, depth)?)
                            }
                            hir::expr::ObjectEntry::Property(field) => {
                                hir::expr::ObjectEntry::Property(hir::expr::FieldExpr {
                                    ident: field.ident,
                                    expr: self.expr(field.expr, depth)?,
                                    span: field.span,
                                })
                            }
                        })
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                E::Object(entries)
            }
            E::CollectedProperties(fields) => {
                let fields = fields
                    .iter()
                    .map(|field| {
                        Ok(hir::expr::FieldExpr {
                            ident: field.ident,
                            expr: self.expr(field.expr, depth)?,
                            span: field.span,
                        })
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                E::CollectedProperties(self.arena.alloc_field_expr_slice(fields))
            }
            E::RefinedType { requirement, base } => E::RefinedType {
                requirement: self.expr(requirement, depth)?,
                base: self.expr(base, depth)?,
            },
            E::Application(callee, args)
            | E::NFApplication(callee, args)
            | E::ExtendedApplication(callee, args)
            | E::Index(callee, args) => {
                let callee = self.expr(callee, depth)?;
                let args = args
                    .iter()
                    .map(|arg| {
                        Ok(match arg {
                            Arg::Positional(e) => Arg::Positional(self.expr(e, depth)?),
                            Arg::Named(name, e) => Arg::Named(*name, self.expr(e, depth)?),
                            Arg::Expand(e) => Arg::Expand(self.expr(e, depth)?),
                            Arg::Implicit(e) => Arg::Implicit(self.expr(e, depth)?),
                            Arg::PostLambda(e) => Arg::PostLambda(self.expr(e, depth)?),
                        })
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                let args = self.arena.alloc_arg_slice(args);
                match expr.kind {
                    E::Application(..) => E::Application(callee, args),
                    E::NFApplication(..) => E::NFApplication(callee, args),
                    E::ExtendedApplication(..) => E::ExtendedApplication(callee, args),
                    _ => E::Index(callee, args),
                }
            }
            E::TyFn(params)
            | E::TyComptimeFn(params)
            | E::TyModifiedFn(_, params)
            | E::TyNFFn(params) => {
                let params = params
                    .iter()
                    .map(|p| self.ty(p, depth))
                    .collect::<Result<Vec<_>, _>>()?;
                let params = self.arena.alloc_ty_param_slice(params);
                match expr.kind {
                    E::TyFn(..) => E::TyFn(params),
                    E::TyComptimeFn(..) => E::TyComptimeFn(params),
                    E::TyModifiedFn(modifiers, _) => E::TyModifiedFn(modifiers, params),
                    _ => E::TyNFFn(params),
                }
            }
            E::Tuple(items) | E::List(items) => {
                let items = items
                    .iter()
                    .map(|e| self.expr(e, depth).cloned())
                    .collect::<Result<Vec<_>, _>>()?;
                let items = self.arena.alloc_expr_slice(items);
                if matches!(expr.kind, E::Tuple(_)) {
                    E::Tuple(items)
                } else {
                    E::List(items)
                }
            }
            _ => {
                return Err(error(
                    expr.span,
                    "this expression in a function template signature requires substitution not yet implemented",
                ));
            }
        };
        let hir_id = self.id(expr.hir_id);
        Ok(self.arena.alloc_expr(Expr {
            hir_id,
            kind,
            span: expr.span,
        }))
    }
}

pub(super) fn implementation_draft<'h>(
    source: &Package<'h>,
    arena: &'h HirArena,
    request_owner: OwnerId,
    owner: OwnerId,
    request: &hir::item::DeriveRequest<'h>,
    request_trait_ref: &'h Expr<'h>,
    strategy_trait: &'h Expr<'h>,
    members: Vec<OwnerId>,
    definitions: &BTreeMap<hir::common::DefId, hir::common::DefId>,
    captures: &BTreeMap<HirId, InputCapture>,
    fuel: &mut usize,
) -> Result<ClonedMember<'h>, Error> {
    *fuel = fuel
        .checked_sub(definitions.len().saturating_add(captures.len()))
        .ok_or_else(|| {
            error(
                request.self_ty.span,
                "generated impl identity budget exhausted",
            )
        })?;
    let mut rebind = Rebind {
        source,
        arena,
        namespace: owner,
        bindings: BTreeMap::new(),
        budget: *fuel,
        bodies: Vec::new(),
        definitions: definitions.clone(),
        member_owner: Some(request_owner),
        captures: captures.clone(),
        capture_uses: BTreeSet::new(),
        self_type: None,
        locals: Default::default(),
    };
    let result = (|| {
        let clause_params = rebind.clauses(request.clause_params)?;
        let clause_constraints = rebind.constraints(request.clause_constraints)?;
        let self_ty = rebind.expr(request.self_ty, 0)?;
        let trait_ref = rebind.expr(request_trait_ref, 0)?;
        let generation_trait = rebind.expr(strategy_trait, 0)?;
        let resolution = rebind.resolution(request.self_ty.span)?;
        let original = source.item(request_owner).ok_or_else(|| {
            error(
                request.self_ty.span,
                "missing generated derive request source item",
            )
        })?;
        let item = hir::Item {
            owner_id: owner,
            ident: original.ident,
            span: original.span,
            kind: ItemKind::Impl(hir::ImplDef {
                generation_trait: Some(generation_trait),
                phase: request.phase,
                self_ty,
                trait_ref: Some(trait_ref),
                clause_params,
                clause_constraints,
                items: members,
            }),
        };
        let mut nodes = hir::OwnerNodes::new();
        for parameter in clause_params {
            nodes.insert(
                parameter.hir_id.local_id,
                hir::ItemLocalId::new(0),
                hir::Node::ClauseParam(parameter),
            );
        }
        Ok((item, resolution, nodes))
    })();
    *fuel = rebind.budget;
    let (item, resolution, nodes) = result?;
    Ok(ClonedMember {
        item,
        resolution,
        bodies: rebind.bodies,
        capture_uses: rebind.capture_uses,
        bindings: rebind.bindings,
        nodes,
        attributes: Vec::new(),
        staged_parameters: Vec::new(),
    })
}
