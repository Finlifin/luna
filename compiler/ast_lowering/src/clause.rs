//! Preserve declaration parameters and bounds for staged elaboration.
//! `T` is a Type parameter, `x: Ty` a typed value parameter, and
//! `T :- Bound` a Type parameter with a trait bound. Defaults and quote
//! wrappers survive lowering; this pass does not invoke them.
use crate::{LoweringContext, expr::ExprContext};
use ast::{NodeIndex, NodeKind};
use hir::{
    ClauseParam,
    clause::{
        ClauseConstraint, ClauseConstraintKind, ClauseParamKind, OutcomeCase, OutcomeExpr,
        WhereUse, WhereUseBinding, WhereUseRename,
    },
    expr::{Expr, ExprKind},
};

pub struct LoweredClauses<'hir> {
    pub params: Vec<ClauseParam<'hir>>,
    pub constraints: Vec<ClauseConstraint<'hir>>,
    pub where_uses: Vec<WhereUse<'hir>>,
}

impl<'hir, 'ast, 'resolver: 'ast> LoweringContext<'hir, 'ast, 'resolver> {
    pub fn lower_clauses(&mut self, nodes: &[NodeIndex]) -> LoweredClauses<'hir> {
        self.lower_clauses_with_result(nodes, None)
    }

    pub(crate) fn lower_clauses_with_result(
        &mut self,
        nodes: &[NodeIndex],
        result_binding: Option<(hir::Ident, NodeIndex, hir::HirId)>,
    ) -> LoweredClauses<'hir> {
        let mut local_clause_defs = std::collections::HashSet::new();
        self.collect_clause_list_defs(nodes, &mut local_clause_defs);
        let mut declared_so_far = std::collections::HashSet::new();
        let lowered = self.lower_clauses_inner(
            nodes,
            result_binding,
            false,
            &local_clause_defs,
            &mut declared_so_far,
        );
        if !lowered.where_uses.is_empty() && self.current_owner != hir::OwnerId::INVALID {
            let slice = self.arena.alloc_where_use_slice(lowered.where_uses.clone());
            self.package
                .owner_where_uses
                .insert(self.current_owner, slice);
        }
        lowered
    }

    fn collect_clause_list_defs(
        &self,
        nodes: &[NodeIndex],
        out: &mut std::collections::HashSet<hir::common::DefId>,
    ) {
        for &node in nodes {
            if node == 0 {
                continue;
            }
            let Some((kind, _, children)) = self.ast.get_node(node) else {
                continue;
            };
            if kind == NodeKind::WhereUse {
                let site = self.ast_node_ref(node);
                if let Some(scope) = self.resolver.scope_tree().get(self.file_scope) {
                    if let Some(rwu) = scope.resolved_where_uses.iter().find(|r| r.site == site) {
                        for &(_, _, def_id, _) in &rwu.introduced {
                            out.insert(def_id);
                        }
                    }
                }
                continue;
            }
            let mut inner = node;
            let mut inner_kind = kind;
            let mut inner_children = children;
            while matches!(inner_kind, NodeKind::QuoteDeclClause | NodeKind::QuoteParam) {
                let next = inner_children[0];
                if let Some((nk, _, nch)) = self.ast.get_node(next) {
                    inner = next;
                    inner_kind = nk;
                    inner_children = nch;
                } else {
                    break;
                }
            }
            if matches!(
                inner_kind,
                NodeKind::Id
                    | NodeKind::TypeBoundParam
                    | NodeKind::TraitBoundParam
                    | NodeKind::TypeDeclClause
                    | NodeKind::TypeBoundDeclClause
                    | NodeKind::TraitBoundDeclClause
                    | NodeKind::OptionalParam
                    | NodeKind::OptionalDeclClause
                    | NodeKind::VarargDeclClause
                    | NodeKind::VarargParam
            ) {
                let name = self.node_to_ident(if inner_kind == NodeKind::Id {
                    inner
                } else {
                    inner_children[0]
                });
                if let Some(scope) = self.resolver.scope_tree().get(self.file_scope) {
                    if let Some(cb) = scope.items.clauses().iter().find(|c| c.name == name.name) {
                        if let resolve::BindingKind::ClauseParam(id, _) = cb.binding.kind {
                            out.insert(id);
                        }
                    }
                }
            }
        }
    }

    fn check_forward_clause_refs(
        &mut self,
        expr: &Expr<'hir>,
        local_clause_defs: &std::collections::HashSet<hir::common::DefId>,
        declared_so_far: &std::collections::HashSet<hir::common::DefId>,
    ) {
        if local_clause_defs.is_empty() {
            return;
        }
        match &expr.kind {
            ExprKind::ResolvedClauseParam(name, def_id) => {
                if local_clause_defs.contains(def_id) && !declared_so_far.contains(def_id) {
                    self.emit_malformed(
                        &format!(
                            "forward reference to clause parameter `{name}` before its declaration"
                        ),
                        expr.span,
                    );
                }
            }
            ExprKind::Binary(_, l, r)
            | ExprKind::TraitBound(l, r)
            | ExprKind::EffectQualifiedType(l, r)
            | ExprKind::ErrorQualifiedType(l, r)
            | ExprKind::TyClosure(l, r)
            | ExprKind::TyFnArrow(l, r)
            | ExprKind::Cast(l, r)
            | ExprKind::DynCast(l, r)
            | ExprKind::Assign(l, r) => {
                self.check_forward_clause_refs(l, local_clause_defs, declared_so_far);
                self.check_forward_clause_refs(r, local_clause_defs, declared_so_far);
            }
            ExprKind::RefinedType { requirement, base } => {
                self.check_forward_clause_refs(requirement, local_clause_defs, declared_so_far);
                self.check_forward_clause_refs(base, local_clause_defs, declared_so_far);
            }
            ExprKind::ReachabilityQualifiedType { targets, inner } => {
                for t in *targets {
                    self.check_forward_clause_refs(t, local_clause_defs, declared_so_far);
                }
                self.check_forward_clause_refs(inner, local_clause_defs, declared_so_far);
            }
            ExprKind::Unary(_, e)
            | ExprKind::TyOptional(e)
            | ExprKind::TyPtr(e)
            | ExprKind::LiftType(e)
            | ExprKind::TyTraitObject(e)
            | ExprKind::Projection(e, _)
            | ExprKind::Deref(e)
            | ExprKind::Ref(e)
            | ExprKind::Defer(e)
            | ExprKind::ErrorNew(e) => {
                self.check_forward_clause_refs(e, local_clause_defs, declared_so_far);
            }
            ExprKind::Application(head, args)
            | ExprKind::NFApplication(head, args)
            | ExprKind::Index(head, args) => {
                self.check_forward_clause_refs(head, local_clause_defs, declared_so_far);
                for a in *args {
                    let ae = match a {
                        hir::common::Arg::Positional(e)
                        | hir::common::Arg::Named(_, e)
                        | hir::common::Arg::Implicit(e)
                        | hir::common::Arg::Expand(e)
                        | hir::common::Arg::PostLambda(e) => e,
                    };
                    self.check_forward_clause_refs(ae, local_clause_defs, declared_so_far);
                }
            }
            ExprKind::Tuple(es) | ExprKind::List(es) => {
                for e in *es {
                    self.check_forward_clause_refs(e, local_clause_defs, declared_so_far);
                }
            }
            ExprKind::If(cond, then_branch, else_branch) => {
                self.check_forward_clause_refs(cond, local_clause_defs, declared_so_far);
                for s in then_branch.stmts {
                    self.check_forward_clause_refs(s, local_clause_defs, declared_so_far);
                }
                if let Some(t) = then_branch.expr {
                    self.check_forward_clause_refs(t, local_clause_defs, declared_so_far);
                }
                if let Some(eb) = else_branch {
                    self.check_forward_clause_refs(eb, local_clause_defs, declared_so_far);
                }
            }
            ExprKind::Path(path) => {
                for seg in path.segments {
                    for a in seg.args {
                        let ae = match a {
                            hir::common::Arg::Positional(e)
                            | hir::common::Arg::Named(_, e)
                            | hir::common::Arg::Implicit(e)
                            | hir::common::Arg::Expand(e)
                            | hir::common::Arg::PostLambda(e) => e,
                        };
                        self.check_forward_clause_refs(ae, local_clause_defs, declared_so_far);
                    }
                }
            }
            ExprKind::ContextualExprType(context, result)
            | ExprKind::UnsafeContextualExprType(context, result) => {
                for binding in context {
                    self.check_forward_clause_refs(binding.ty, local_clause_defs, declared_so_far);
                }
                self.check_forward_clause_refs(result, local_clause_defs, declared_so_far);
            }
            ExprKind::ContextualPatternType(subject, context) => {
                self.check_forward_clause_refs(subject, local_clause_defs, declared_so_far);
                for binding in context {
                    self.check_forward_clause_refs(binding.ty, local_clause_defs, declared_so_far);
                }
            }
            _ => {}
        }
    }

    fn lower_clauses_inner(
        &mut self,
        nodes: &[NodeIndex],
        result_binding: Option<(hir::Ident, NodeIndex, hir::HirId)>,
        quoted: bool,
        local_clause_defs: &std::collections::HashSet<hir::common::DefId>,
        declared_so_far: &mut std::collections::HashSet<hir::common::DefId>,
    ) -> LoweredClauses<'hir> {
        let mut result = LoweredClauses {
            params: Vec::new(),
            constraints: Vec::new(),
            where_uses: Vec::new(),
        };
        for &node in nodes {
            if node == 0 {
                continue;
            }
            let Some((kind, span, children)) = self.ast.get_node(node) else {
                continue;
            };
            if kind == NodeKind::WhereUse {
                let path_node = children[0];
                let args_node = children[1];
                let rename_nodes = self
                    .ast
                    .get_multi_child_slice(children[2])
                    .unwrap_or(&[])
                    .to_vec();
                let path_text = self
                    .ast
                    .source_content(path_node, self.source_map)
                    .unwrap_or_else(|| "<where-use>".to_string());
                let explicit_args = if args_node != 0 {
                    let args_multi = self.ast.get_children(args_node)[0];
                    let lowered_args = self.lower_args(ExprContext::ComptimeArgument, args_multi);
                    for a in lowered_args {
                        let ae = match a {
                            hir::common::Arg::Positional(e)
                            | hir::common::Arg::Named(_, e)
                            | hir::common::Arg::Implicit(e)
                            | hir::common::Arg::Expand(e)
                            | hir::common::Arg::PostLambda(e) => e,
                        };
                        self.check_forward_clause_refs(ae, local_clause_defs, declared_so_far);
                    }
                    Some(lowered_args)
                } else {
                    None
                };
                let mut renames = Vec::with_capacity(rename_nodes.len());
                for rnode in rename_nodes {
                    if let Some((NodeKind::WhereUseRename, rspan, rch)) = self.ast.get_node(rnode) {
                        renames.push(WhereUseRename {
                            from: self.node_to_ident(rch[0]),
                            to: self.node_to_ident(rch[1]),
                            span: rspan,
                        });
                    }
                }
                let site = self.ast_node_ref(node);
                let resolved = self
                    .resolver
                    .scope_tree()
                    .get(self.file_scope)
                    .and_then(|s| {
                        s.resolved_where_uses
                            .iter()
                            .find(|r| r.site == site)
                            .cloned()
                    });
                let (target_def, introduced_vec) = if let Some(rwu) = resolved {
                    let bindings: Vec<WhereUseBinding> = rwu
                        .introduced
                        .iter()
                        .map(|&(original_name, final_name, def_id, is_fixed)| {
                            declared_so_far.insert(def_id);
                            WhereUseBinding {
                                original_name,
                                final_name,
                                def_id,
                                is_fixed,
                            }
                        })
                        .collect();
                    (Some(rwu.target_def), bindings)
                } else {
                    (None, Vec::new())
                };
                result.where_uses.push(WhereUse {
                    hir_id: self.next_hir_id(),
                    param_index: result.params.len() as u32,
                    constraint_index: result.constraints.len() as u32,
                    target_def,
                    path_text,
                    explicit_args,
                    renames: self.arena.alloc_where_use_rename_slice(renames),
                    introduced: self.arena.alloc_where_use_binding_slice(introduced_vec),
                    span,
                });
                continue;
            }
            if matches!(
                kind,
                NodeKind::Requires | NodeKind::Ensures | NodeKind::Decreases
            ) {
                let result_scope = if kind == NodeKind::Ensures {
                    result_binding.map(|(name, node, binding)| {
                        let scope = self.local_enter(resolve::RibKind::Block);
                        self.define_local(name, node, binding);
                        scope
                    })
                } else {
                    None
                };
                let value = self.lower_expr(ExprContext::RuntimeProposition, children[1]);
                if let Some(scope) = result_scope {
                    self.local_exit(scope);
                }
                if kind == NodeKind::Requires {
                    self.check_forward_clause_refs(&value, local_clause_defs, declared_so_far);
                }
                let value = self.arena.alloc_expr(value);
                let label = (children[0] != 0).then(|| self.node_to_ident(children[0]));
                let kind = match kind {
                    NodeKind::Requires => ClauseConstraintKind::Requires(value),
                    NodeKind::Ensures => ClauseConstraintKind::Ensures(value),
                    _ => ClauseConstraintKind::Decreases(value),
                };
                result.constraints.push(ClauseConstraint {
                    label,
                    hir_id: self.next_hir_id(),
                    kind,
                    span,
                });
                continue;
            }
            if kind == NodeKind::Outcomes {
                let outcome = if children[0] != 0 {
                    let effect = self.lower_expr(ExprContext::RuntimeProposition, children[0]);
                    OutcomeExpr::Unconditional(self.arena.alloc_expr(effect))
                } else {
                    let case_nodes = self
                        .ast
                        .get_multi_child_slice(children[1])
                        .unwrap_or(&[])
                        .to_vec();
                    let mut cases = Vec::with_capacity(case_nodes.len());
                    for case_node in case_nodes {
                        let Some((NodeKind::OutcomeCase, case_span, case_children)) =
                            self.ast.get_node(case_node)
                        else {
                            continue;
                        };
                        let label =
                            (case_children[0] != 0).then(|| self.node_to_ident(case_children[0]));
                        let condition = (case_children[1] != 0).then(|| {
                            let cond =
                                self.lower_expr(ExprContext::RuntimeProposition, case_children[1]);
                            &*self.arena.alloc_expr(cond)
                        });
                        let effect =
                            self.lower_expr(ExprContext::RuntimeProposition, case_children[2]);
                        cases.push(OutcomeCase {
                            label,
                            condition,
                            effect: self.arena.alloc_expr(effect),
                            span: case_span,
                        });
                    }
                    OutcomeExpr::Cases(self.arena.alloc_outcome_case_slice(cases))
                };
                result.constraints.push(ClauseConstraint {
                    label: None,
                    hir_id: self.next_hir_id(),
                    kind: ClauseConstraintKind::Outcome(outcome),
                    span,
                });
                continue;
            }
            if matches!(kind, NodeKind::QuoteDeclClause | NodeKind::QuoteParam) {
                let mut inner = self.lower_clauses_inner(
                    &[children[0]],
                    None,
                    true,
                    local_clause_defs,
                    declared_so_far,
                );
                if inner.params.len() != 1
                    || !inner.constraints.is_empty()
                    || !inner.where_uses.is_empty()
                {
                    self.emit_unsupported_clause("quote requires a declaration parameter", span);
                } else {
                    let mut parameter = inner.params.pop().unwrap();
                    parameter.kind = ClauseParamKind::Quote(Box::new(parameter.kind));
                    parameter.span = span;
                    result.params.push(parameter);
                }
                continue;
            }
            if !matches!(
                kind,
                NodeKind::Id
                    | NodeKind::TypeBoundParam
                    | NodeKind::TraitBoundParam
                    | NodeKind::TypeDeclClause
                    | NodeKind::TypeBoundDeclClause
                    | NodeKind::TraitBoundDeclClause
                    | NodeKind::OptionalParam
                    | NodeKind::OptionalDeclClause
                    | NodeKind::VarargDeclClause
                    | NodeKind::VarargParam
            ) {
                self.emit_unsupported_clause(
                    &format!(
                        "{} is not a valid `where` clause form",
                        crate::error::describe_node_kind(kind)
                    ),
                    span,
                );
                continue;
            }
            let name = self.node_to_ident(if kind == NodeKind::Id {
                node
            } else {
                children[0]
            });
            let definition = self
                .resolve(name)
                .ok()
                .and_then(|binding| match binding.kind {
                    resolve::BindingKind::ClauseParam(id, _) => Some(id),
                    _ => None,
                });
            let is_trait_bound = matches!(
                kind,
                NodeKind::TraitBoundParam | NodeKind::TraitBoundDeclClause
            );
            if is_trait_bound && let Some(id) = definition {
                declared_so_far.insert(id);
            }
            let kind = if matches!(kind, NodeKind::Id | NodeKind::TypeDeclClause) {
                ClauseParamKind::Type(name)
            } else {
                let context = if is_trait_bound {
                    ExprContext::Trait
                } else {
                    ExprContext::ClauseParamType
                };
                let ty = self.lower_expr(context, children[1]);
                self.check_forward_clause_refs(&ty, local_clause_defs, declared_so_far);
                let ty = self.arena.alloc_expr(ty);
                match kind {
                    NodeKind::TraitBoundDeclClause | NodeKind::TraitBoundParam => {
                        ClauseParamKind::TraitBound(name, ty)
                    }
                    NodeKind::TypeBoundDeclClause | NodeKind::TypeBoundParam => {
                        ClauseParamKind::Positional(name, ty)
                    }
                    NodeKind::VarargDeclClause | NodeKind::VarargParam => {
                        ClauseParamKind::Varadic(name, ty)
                    }
                    NodeKind::OptionalDeclClause | NodeKind::OptionalParam => {
                        // A quoted clause optional default is evaluated as a runtime
                        // dependency expression rather than a comptime argument.
                        let default_context = if quoted {
                            ExprContext::QuoteArgument
                        } else {
                            ExprContext::ComptimeArgument
                        };
                        let default = self.lower_expr(default_context, children[2]);
                        self.check_forward_clause_refs(
                            &default,
                            local_clause_defs,
                            declared_so_far,
                        );
                        ClauseParamKind::Optional(name, ty, self.arena.alloc_expr(default))
                    }
                    _ => unreachable!(),
                }
            };
            if let Some(id) = definition {
                declared_so_far.insert(id);
            }
            result.params.push(ClauseParam {
                definition,
                hir_id: self.next_hir_id(),
                name,
                kind,
                span,
            });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use crate::LoweringContext;
    use ast::{Ast, NodeBuilder, NodeKind};
    use diagnostic::DiagnosticContext;
    use hir::{HirArena, Package, clause::ClauseParamKind, common::Symbol, expr::ExprKind};
    use resolve::{
        ModuleTree, Resolver, ScopeId,
        ids::DefId,
        scope::{Scope, ScopeKind, ScopeTree},
    };
    use rustc_span::{BytePos, SourceMap, Span, source_map::FilePathMapping};
    use vfs::FileId;

    fn add_id(ast: &mut Ast, name: &str, span: Span) -> ast::NodeIndex {
        let (hi, lo) = Symbol::intern(name).to_raw_parts();
        NodeBuilder::new(NodeKind::Id, span)
            .add_single_child(hi)
            .add_single_child(lo)
            .build(ast)
    }

    fn empty_module_tree() -> ModuleTree {
        let mut scopes = ScopeTree::new();
        scopes.add_scope(Scope::new(
            ScopeId::ROOT,
            ScopeKind::Package,
            None,
            None,
            DefId::new(0, 0),
            false,
        ));
        ModuleTree {
            scope_tree: scopes,
            def_names: Default::default(),
            def_count: 1,
            impls: vec![],
            errors: vec![],
            file_scopes: Default::default(),
        }
    }

    #[test]
    fn lowers_quote_lift_clause_and_optional_default_with_lift_expr() {
        let mut ast = Ast::new(BytePos(0));
        let span = Span::default();
        let req_name = add_id(&mut ast, "allocator", span);
        let pointee = NodeBuilder::new(NodeKind::Wildcard, span).build(&mut ast);
        let ptr_ty = NodeBuilder::new(NodeKind::PointerType, span)
            .add_single_child(pointee)
            .build(&mut ast);
        let lift_ty = NodeBuilder::new(NodeKind::LiftType, span)
            .add_single_child(ptr_ty)
            .build(&mut ast);
        let req_clause = NodeBuilder::new(NodeKind::TypeBoundDeclClause, span)
            .add_single_child(req_name)
            .add_single_child(lift_ty)
            .build(&mut ast);
        let req_quote = NodeBuilder::new(NodeKind::QuoteDeclClause, span)
            .add_single_child(req_clause)
            .build(&mut ast);

        let opt_name = add_id(&mut ast, "default_alloc", span);
        let default_expr = NodeBuilder::new(NodeKind::Null, span).build(&mut ast);
        let opt_clause = NodeBuilder::new(NodeKind::OptionalDeclClause, span)
            .add_single_child(opt_name)
            .add_single_child(lift_ty)
            .add_single_child(default_expr)
            .build(&mut ast);
        let opt_quote = NodeBuilder::new(NodeKind::QuoteDeclClause, span)
            .add_single_child(opt_clause)
            .build(&mut ast);

        let arena = HirArena::default();
        let source_map = SourceMap::new(FilePathMapping::empty());
        let diag_ctx = DiagnosticContext::new(&source_map);
        let mut package = Package::new();
        let tree = empty_module_tree();
        let mut resolver = Resolver::new(&tree);
        let mut ctx = LoweringContext::new(
            &ast,
            FileId::from_raw(0),
            &arena,
            &source_map,
            &diag_ctx,
            &mut package,
            &mut resolver,
            ScopeId::ROOT,
        );

        let lowered = ctx.lower_clauses(&[req_quote, opt_quote]);
        assert!(diag_ctx.diagnostics().is_empty());
        assert_eq!(lowered.params.len(), 2);

        let ClauseParamKind::Quote(req_inner) = &lowered.params[0].kind else {
            panic!("expected quoted positional clause");
        };
        let ClauseParamKind::Positional(_, req_ty) = req_inner.as_ref() else {
            panic!("expected positional inner clause");
        };
        assert!(matches!(
            req_ty.kind,
            ExprKind::LiftType(inner) if matches!(inner.kind, ExprKind::TyPtr(_))
        ));
        assert!(
            req_ty.kind.to_string().starts_with("(lift (type (expr ")
                && req_ty.kind.to_string().contains("(kind (ty-ptr (type "),
            "{req_ty}"
        );

        let ClauseParamKind::Quote(opt_inner) = &lowered.params[1].kind else {
            panic!("expected quoted optional clause");
        };
        let ClauseParamKind::Optional(_, opt_ty, opt_default) = opt_inner.as_ref() else {
            panic!("expected optional inner clause");
        };
        assert!(matches!(opt_ty.kind, ExprKind::LiftType(_)));
        assert!(matches!(opt_default.kind, ExprKind::Null));
    }
}
