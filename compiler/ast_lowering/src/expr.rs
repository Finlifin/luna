//! Expression lowering — AST expression nodes → HIR [`Expr`].

use ast::{NodeIndex, NodeKind};
use hir::{
    body::Body,
    common::{Arg, BinOp, Ident, Lit, LitKind, Symbol, TyParam, TyParamKind, UnOp},
    decl::LetDecl,
    expr::{Block, ClosureParam, CondictionArm, Expr, ExprKind},
    pattern::{Pattern, PatternArm, PatternKind},
};
use resolve::{BindingKind, RibKind};
use rustc_span::Span;

use crate::LoweringContext;

#[derive(Debug, PartialEq, Eq)]
enum LiteralDecodeError {
    Invalid(&'static str),
    UnsupportedInterpolation,
}

/// Decode source spelling without treating decoded dollar signs as syntax.
fn decode_quoted_literal(text: &str, quote: char) -> Result<String, LiteralDecodeError> {
    use LiteralDecodeError::{Invalid, UnsupportedInterpolation};

    let body = text
        .strip_prefix(quote)
        .and_then(|text| text.strip_suffix(quote))
        .ok_or(Invalid("literal is missing its surrounding quotes"))?;
    let mut chars = body.chars().peekable();
    let mut value = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                let escaped = match chars.next().ok_or(Invalid("incomplete literal escape"))? {
                    '\\' => '\\',
                    '\'' => '\'',
                    '"' => '"',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    '0' => '\0',
                    '$' => '$',
                    'x' => {
                        if chars.next() != Some('{') {
                            return Err(Invalid("Unicode escape must use \\x{...}"));
                        }
                        let mut scalar = 0;
                        let mut digits = 0;
                        loop {
                            match chars.next() {
                                Some('}') => break,
                                Some(digit) if digit.is_ascii_hexdigit() => {
                                    digits += 1;
                                    if digits > 6 {
                                        return Err(Invalid(
                                            "Unicode escape exceeds six hex digits",
                                        ));
                                    }
                                    scalar = scalar * 16 + digit.to_digit(16).unwrap();
                                }
                                Some(_) => return Err(Invalid("invalid Unicode escape digit")),
                                None => return Err(Invalid("unterminated Unicode escape")),
                            }
                        }
                        if digits == 0 {
                            return Err(Invalid("Unicode escape requires at least one hex digit"));
                        }
                        char::from_u32(scalar)
                            .ok_or(Invalid("Unicode escape is not a Unicode scalar value"))?
                    }
                    _ => return Err(Invalid("unsupported literal escape")),
                };
                value.push(escaped);
            }
            '$' if quote == '"' && chars.peek().is_some_and(|&ch| begins_interpolation(ch)) => {
                return Err(UnsupportedInterpolation);
            }
            ch if ch == quote => return Err(Invalid("unescaped quote in literal")),
            ch => value.push(ch),
        }
    }
    Ok(value)
}

fn begins_interpolation(ch: char) -> bool {
    // Match lexer identifier starts, excluding its dedicated `$` and `@` tokens.
    ch.is_alphabetic()
        || matches!(ch, '{' | '_' | '\u{1F000}'..='\u{1F9FF}' | '\u{2600}'..='\u{26FF}' | '\u{2700}'..='\u{27BF}')
}

fn decode_character_literal(text: &str) -> Result<char, LiteralDecodeError> {
    let value = decode_quoted_literal(text, '\'')?;
    let mut chars = value.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Ok(ch),
        _ => Err(LiteralDecodeError::Invalid(
            "character literal must contain exactly one Unicode scalar value",
        )),
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ExprContext {
    // Phase follows the associated declaration's eventual type/phase contract.
    AssociatedDefault,
    // comptime contexts
    Type,
    Trait,
    CastType, // this syntax is no just used for type casts, so needed to distinguish from general Type context
    ClauseParamType,
    ConstDefValue,
    Attribute,
    Configuration,
    ComptimeFunctionBody,
    ComptimeArgument,
    ComptimeProposition,
    EnumVariantConstant,
    PatternConstant,

    // runtime contexts
    StructFieldDefault,
    OptionalParameterDefault,
    RuntimeFunctionBody,
    RuntimeProposition,
    QuoteArgument,
    Location,

    // others
    ReachabilityAnnotation,
    TemplateRef,
}

fn binary_operator(ast: &ast::Ast, node: NodeIndex, kind: NodeKind) -> Option<BinOp> {
    match kind {
        NodeKind::Add => Some(BinOp::Add(ast::OpPostfix::EMPTY)),
        NodeKind::Sub => Some(BinOp::Sub(ast::OpPostfix::EMPTY)),
        NodeKind::Mul => Some(BinOp::Mul(ast::OpPostfix::EMPTY)),
        NodeKind::Div => Some(BinOp::Div(ast::OpPostfix::EMPTY)),
        NodeKind::Mod => Some(BinOp::Rem(ast::OpPostfix::EMPTY)),
        NodeKind::PostfixAdd => Some(BinOp::Add(ast.decode_op_postfix(node))),
        NodeKind::PostfixSub => Some(BinOp::Sub(ast.decode_op_postfix(node))),
        NodeKind::PostfixMul => Some(BinOp::Mul(ast.decode_op_postfix(node))),
        NodeKind::PostfixDiv => Some(BinOp::Div(ast.decode_op_postfix(node))),
        NodeKind::PostfixRem => Some(BinOp::Rem(ast.decode_op_postfix(node))),
        NodeKind::PostfixLt => Some(BinOp::Lt(ast.decode_op_postfix(node))),
        NodeKind::PostfixGt => Some(BinOp::Gt(ast.decode_op_postfix(node))),
        NodeKind::BoolEq => Some(BinOp::Eq),
        NodeKind::BoolNotEq => Some(BinOp::Ne),
        NodeKind::BoolGt => Some(BinOp::Gt(ast::OpPostfix::EMPTY)),
        NodeKind::BoolGtEq => Some(BinOp::Ge),
        NodeKind::BoolLt => Some(BinOp::Lt(ast::OpPostfix::EMPTY)),
        NodeKind::BoolLtEq => Some(BinOp::Le),
        NodeKind::BoolAnd => Some(BinOp::And),
        NodeKind::BoolOr => Some(BinOp::Or),
        NodeKind::BoolImplies => Some(BinOp::Implies),
        _ => None,
    }
}

impl<'hir, 'ast, 'resolver: 'ast> LoweringContext<'hir, 'ast, 'resolver> {
    fn record_trait_sources(&mut self, hir_id: hir::HirId, span: Span) {
        let source_plan = self
            .resolver
            .visible_trait_sources_shared(self.file_scope, span);
        if let Some((prev_src, prev_hir)) = &self.last_trait_sources
            && std::sync::Arc::ptr_eq(prev_src, &source_plan)
        {
            self.package.trait_sources.insert(hir_id, prev_hir.clone());
            return;
        }
        let sites = |values: &[resolve::ids::AstNodeRef]| {
            values
                .iter()
                .map(|site| (site.file.raw(), site.node))
                .collect()
        };
        let plan = hir::trait_sources::TraitSourcePlan {
            pending_exports: sites(&source_plan.pending_exports),
            names: source_plan
                .names
                .iter()
                .map(|name| hir::trait_sources::TraitSourceName {
                    name: name.name,
                    ambiguous_traits: match &name.fallback {
                        Err(resolve::ResolveError::AmbiguousGlob { traits, .. }) => {
                            Some(traits.clone())
                        }
                        _ => None,
                    },
                    pending_exports: sites(&name.pending_outputs),
                    fallback: name
                        .fallback
                        .as_ref()
                        .map(|resolution| match resolution.kind {
                            BindingKind::Definition(id, _) => Some(id),
                            _ => None,
                        })
                        .map_err(|error| error.message()),
                })
                .collect(),
        };
        let shared = match &self.last_trait_sources {
            Some((_, previous)) if **previous == plan => previous.clone(),
            _ => std::sync::Arc::new(plan),
        };
        self.last_trait_sources = Some((source_plan, shared.clone()));
        self.package.trait_sources.insert(hir_id, shared);
    }

    /// Lower an AST node in expression position into an HIR [`Expr`].
    pub(crate) fn lower_expr(&mut self, ctx: ExprContext, node: NodeIndex) -> Expr<'hir> {
        let kind = self.ast.get_node_kind(node).expect("valid expression node");
        // Non-recursive leaves (over half of all expressions) never deepen the stack.
        if kind == NodeKind::Id {
            return self.lower_id_expr(ctx, node);
        }
        const MAX_LOWER_EXPR_DEPTH: u32 = 512;
        let depth = self.recursion_depth;
        if depth >= MAX_LOWER_EXPR_DEPTH {
            let span = self.ast.get_span(node).unwrap_or(rustc_span::DUMMY_SP);
            if depth == MAX_LOWER_EXPR_DEPTH {
                self.emit_malformed(
                    &format!("expression nesting depth exceeded limit ({MAX_LOWER_EXPR_DEPTH})"),
                    span,
                );
            }
            return self.make_invalid_expr(span);
        }
        self.recursion_depth = depth + 1;
        let out = if depth & 15 == 15 {
            stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
                if binary_operator(self.ast, node, kind).is_some()
                    || matches!(kind, NodeKind::Negative | NodeKind::BoolNot)
                {
                    self.lower_operator_expr(ctx, node)
                } else {
                    self.lower_non_operator_expr(ctx, node)
                }
            })
        } else if binary_operator(self.ast, node, kind).is_some()
            || matches!(kind, NodeKind::Negative | NodeKind::BoolNot)
        {
            self.lower_operator_expr(ctx, node)
        } else {
            self.lower_non_operator_expr(ctx, node)
        };
        self.recursion_depth = depth;
        out
    }

    #[inline(never)]
    fn lower_non_operator_expr(&mut self, ctx: ExprContext, node: NodeIndex) -> Expr<'hir> {
        let (kind, span, children) = self.ast.get_node(node).expect("valid expression node");
        match kind {
            NodeKind::ContextualExprType
            | NodeKind::UnsafeContextualExprType
            | NodeKind::ContextualPatternType => {
                let subject = (kind == NodeKind::ContextualPatternType)
                    .then(|| self.lower_expr(ExprContext::Type, children[0]));
                let scope = self.local_enter(resolve::RibKind::MatchBody);
                let mut bindings = Vec::new();
                for &entry in self.ast.get_multi_child_slice(children[1]).unwrap_or(&[]) {
                    let parts = self.ast.get_children(entry);
                    let name = self.node_to_ident(parts[0]);
                    let default = if matches!(
                        kind,
                        NodeKind::ContextualExprType | NodeKind::UnsafeContextualExprType
                    ) && self.resolve(name).is_ok_and(|resolved| {
                        matches!(
                            resolved.kind,
                            BindingKind::Local(_)
                                | BindingKind::ExpandedLocal(..)
                                | BindingKind::FnParam(_)
                        )
                    }) {
                        let value = self.lower_expr(ctx, parts[0]);
                        Some(&*self.arena.alloc_expr(value))
                    } else {
                        None
                    };
                    let ty = self.lower_expr(ExprContext::Type, parts[1]);
                    let hir_id = self.next_hir_id();
                    self.define_local(name, entry, hir_id);
                    bindings.push(hir::expr::CodeContextBinding {
                        hir_id,
                        name,
                        ty: self.arena.alloc_expr(ty),
                        default,
                    });
                }
                let result =
                    subject.unwrap_or_else(|| self.lower_expr(ExprContext::Type, children[0]));
                self.local_exit(scope);
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: if kind == NodeKind::ContextualPatternType {
                        ExprKind::ContextualPatternType(self.arena.alloc_expr(result), bindings)
                    } else if kind == NodeKind::UnsafeContextualExprType {
                        ExprKind::UnsafeContextualExprType(bindings, self.arena.alloc_expr(result))
                    } else {
                        ExprKind::ContextualExprType(bindings, self.arena.alloc_expr(result))
                    },
                }
            }
            NodeKind::QuotePattern => {
                let scope = self.local_enter(resolve::RibKind::MatchBody);
                let pattern = self.lower_pattern(children[0]);
                self.bind_arm_pattern(children[0], &pattern);
                let substitutions = self
                    .ast
                    .get_multi_child_slice(children[1])
                    .unwrap_or(&[])
                    .iter()
                    .map(|&entry| {
                        let parts = self.ast.get_children(entry);
                        let port = self.node_to_ident(parts[0]);
                        let binding = self.lower_expr(ctx, parts[1]);
                        hir::expr::CodeSubstitution {
                            port,
                            binding: self.arena.alloc_expr(binding),
                        }
                    })
                    .collect();
                self.local_exit(scope);
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::CodePatternQuote(
                        self.arena.alloc_pattern(pattern),
                        substitutions,
                    ),
                }
            }
            NodeKind::QuoteExpr | NodeKind::SpliceExpr => {
                let body = self.lower_expr(ctx, children[0]);
                let mut substitutions: Vec<hir::expr::CodeSubstitution<'hir>> = self
                    .ast
                    .get_multi_child_slice(children[1])
                    .unwrap_or(&[])
                    .iter()
                    .map(|&entry| {
                        let parts = self.ast.get_children(entry);
                        let port = self.node_to_ident(parts[0]);
                        let binding = self.lower_expr(ctx, parts[1]);
                        hir::expr::CodeSubstitution {
                            port,
                            binding: self.arena.alloc_expr(binding),
                        }
                    })
                    .collect();
                if kind == NodeKind::SpliceExpr {
                    use crate::function_templates::BodyBinding;
                    let input = match body.kind {
                        ExprKind::ResolvedClauseParam(_, definition) => {
                            Some((BodyBinding::Clause(definition), "test template"))
                        }
                        ExprKind::ResolvedFnParam(_, binding)
                        | ExprKind::ResolvedLocal(_, binding) => {
                            Some((BodyBinding::Parameter(binding), "function template"))
                        }
                        _ => None,
                    };
                    if let Some((binding, category)) = input {
                        if let Some(ports) = self.template_body_ports.get(&binding).cloned() {
                            let mut explicit = std::collections::HashSet::new();
                            for entry in &substitutions {
                                if !explicit.insert(entry.port.name) {
                                    self.emit_malformed(
                                        &format!("duplicate {category} splice port"),
                                        entry.port.span,
                                    );
                                }
                                if !ports.iter().any(|port| port.name == entry.port.name) {
                                    self.emit_malformed(
                                        &format!("unknown {category} splice port"),
                                        entry.port.span,
                                    );
                                }
                                if !matches!(
                                    entry.binding.kind,
                                    ExprKind::ResolvedLocal(..) | ExprKind::ResolvedFnParam(..)
                                ) {
                                    self.emit_malformed(&format!("{category} substitution requires a local binding, not a computed value or global declaration"), entry.binding.span);
                                }
                            }
                            for port in ports {
                                if substitutions
                                    .iter()
                                    .any(|entry| entry.port.name == port.name)
                                {
                                    continue;
                                }
                                let name = hir::Ident::new(port.name, span);
                                let binding_kind =
                                    self.resolve(name)
                                        .ok()
                                        .and_then(|resolution| match resolution.kind {
                                            BindingKind::Local(site) => self
                                                .lookup_hir_id(site)
                                                .map(|id| ExprKind::ResolvedLocal(port.name, id)),
                                            BindingKind::FnParam(site) => self
                                                .lookup_hir_id(site)
                                                .map(|id| ExprKind::ResolvedFnParam(port.name, id)),
                                            BindingKind::ExpandedLocal(site, output) => self
                                                .expanded_locals
                                                .get(&(site, output))
                                                .copied()
                                                .map(|id| ExprKind::ResolvedLocal(port.name, id)),
                                            _ => None,
                                        });
                                let Some(binding_kind) = binding_kind else {
                                    self.emit_malformed(&format!("{category} splice has no local binding for context port `{}`; supply an explicit substitution", port.name), span);
                                    continue;
                                };
                                let binding = Expr {
                                    hir_id: self.next_hir_id(),
                                    span,
                                    kind: binding_kind,
                                };
                                substitutions.push(hir::expr::CodeSubstitution {
                                    port: name,
                                    binding: self.arena.alloc_expr(binding),
                                });
                            }
                        }
                    }
                }
                let body = self.arena.alloc_expr(body);
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: if kind == NodeKind::QuoteExpr {
                        ExprKind::CodeQuote(body, substitutions)
                    } else {
                        ExprKind::CodeSplice(body, substitutions)
                    },
                }
            }
            NodeKind::Id => self.lower_id_expr(ctx, node),
            NodeKind::SelfLower => Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::SelfValue,
                span,
            },
            NodeKind::SelfCap => Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::TySelf,
                span,
            },
            NodeKind::ItselfLower => Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::RefinementValueSubject,
                span,
            },
            NodeKind::TakeView => {
                let view_kind = self.node_to_symbol(children[1]);
                match view_kind.as_str() {
                    "builtin" => self.lower_builtin_view_expr(ctx, node),
                    "old" => {
                        let inner_expr = self.lower_expr(ctx, children[0]);
                        let inner_ref = self.arena.alloc_expr(inner_expr);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeOld(inner_ref),
                            span,
                        }
                    }
                    "cell" => {
                        let inner_expr = self.lower_expr(ctx, children[0]);
                        let inner_ref = self.arena.alloc_expr(inner_expr);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeCell(inner_ref),
                            span,
                        }
                    }
                    "refcell" => {
                        let inner_expr = self.lower_expr(ctx, children[0]);
                        let inner_ref = self.arena.alloc_expr(inner_expr);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeRefCell {
                                target: inner_ref,
                                range: None,
                            },
                            span,
                        }
                    }
                    "reach" => {
                        let inner_expr = self.lower_expr(ctx, children[0]);
                        let inner_ref = self.arena.alloc_expr(inner_expr);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeReach(inner_ref),
                            span,
                        }
                    }
                    "call_outcomes" => {
                        let inner_expr = self.lower_expr(ctx, children[0]);
                        let inner_ref = self.arena.alloc_expr(inner_expr);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeCallOutcomes(inner_ref),
                            span,
                        }
                    }
                    "drop_outcomes" => {
                        let inner_expr = self.lower_expr(ctx, children[0]);
                        let inner_ref = self.arena.alloc_expr(inner_expr);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeDropOutcomes(inner_ref),
                            span,
                        }
                    }
                    "call_view" => {
                        let inner_expr = self.lower_expr(ctx, children[0]);
                        let inner_ref = self.arena.alloc_expr(inner_expr);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeCallView(inner_ref),
                            span,
                        }
                    }
                    "tuple_enumerate" => {
                        let value = self.lower_expr(ctx, children[0]);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeTupleEnumerate(self.arena.alloc_expr(value)),
                            span,
                        }
                    }
                    "tuple_indexed" => {
                        let value = self.lower_expr(ctx, children[0]);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeTupleIndexed(self.arena.alloc_expr(value)),
                            span,
                        }
                    }
                    "intrinsic" => {
                        let tag = self.lower_expr(ctx, children[0]);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeIntrinsic(self.arena.alloc_expr(tag)),
                            span,
                        }
                    }
                    "attribute" => {
                        let value = self.lower_expr(ctx, children[0]);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeAttribute(self.arena.alloc_expr(value)),
                            span,
                        }
                    }
                    "tag_name" => {
                        let value = self.lower_expr(ctx, children[0]);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeTagName(self.arena.alloc_expr(value)),
                            span,
                        }
                    }
                    "bitvec" => {
                        let inner_expr = self.lower_expr(ctx, children[0]);
                        let inner_ref = self.arena.alloc_expr(inner_expr);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TakeBitVec(inner_ref),
                            span,
                        }
                    }
                    "type" => {
                        let inner_expr = self.lower_expr(ctx, children[0]);
                        let inner_ref = self.arena.alloc_expr(inner_expr);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::TypeOf(inner_ref),
                            span,
                        }
                    }
                    "multi_deref" => {
                        let inner_expr = self.lower_expr(ctx, children[0]);
                        let inner_ref = self.arena.alloc_expr(inner_expr);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::MultiDeref(inner_ref),
                            span,
                        }
                    }
                    "dst_deref" => {
                        let inner_expr = self.lower_expr(ctx, children[0]);
                        let inner_ref = self.arena.alloc_expr(inner_expr);
                        Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::DstDeref(inner_ref),
                            span,
                        }
                    }
                    _ => {
                        self.emit_unsupported_node(&format!("take view '{view_kind}'"), span);
                        self.make_invalid_expr(span)
                    }
                }
            }
            NodeKind::Projection => {
                let base_expr = self.lower_expr(ctx, children[0]);
                if let ExprKind::NFApplication(head, _) = &base_expr.kind {
                    if let ExprKind::ResolvedDef { def_id, .. } = head.kind {
                        if self
                            .resolver
                            .find_scope_for_def(def_id)
                            .and_then(|id| self.resolver.scope_tree().get(id))
                            .is_some_and(|scope| scope.kind == resolve::scope::ScopeKind::AdtBody)
                        {
                            let field = self.node_to_ident(children[1]);
                            match self.resolver.resolve_member_without_suggestion(
                                def_id,
                                field.name,
                                self.file_scope,
                                span,
                            ) {
                                Ok(resolve::Resolution {
                                    kind: BindingKind::Definition(member, _),
                                }) => {
                                    let hir_id = self.next_hir_id();
                                    self.package.member_projections.insert(hir_id, member);
                                    return Expr {
                                        hir_id,
                                        span,
                                        kind: ExprKind::Projection(
                                            self.arena.alloc_expr(base_expr),
                                            field,
                                        ),
                                    };
                                }
                                // Enum variants are resolved from the nominal descriptor.
                                Err(resolve::ResolveError::UnresolvedIdentifier { .. }) => {}
                                Err(error) => {
                                    self.emit_resolve_error(error);
                                    return self.make_invalid_expr(span);
                                }
                                Ok(_) => {
                                    self.emit_malformed("static member is not a declaration", span);
                                    return self.make_invalid_expr(span);
                                }
                            }
                        }
                    }
                }
                if let ExprKind::ResolvedDef { def_id, .. } = base_expr.kind {
                    if let Some(target_scope) = self
                        .resolver
                        .find_scope_for_def(def_id)
                        .and_then(|id| self.resolver.scope_tree().get(id))
                        .filter(|scope| {
                            scope.is_module() || scope.kind == resolve::scope::ScopeKind::AdtBody
                        })
                    {
                        let is_adt_body = target_scope.kind == resolve::scope::ScopeKind::AdtBody;
                        let field = self.node_to_ident(children[1]);
                        let member_res = if is_adt_body {
                            self.resolver.resolve_member_without_suggestion(
                                def_id,
                                field.name,
                                self.file_scope,
                                span,
                            )
                        } else {
                            self.resolver
                                .resolve_member(def_id, field.name, self.file_scope, span)
                        };
                        return match member_res {
                            Ok(resolve::Resolution {
                                kind: BindingKind::Definition(def_id, _),
                            }) => {
                                if !matches!(ctx, ExprContext::TemplateRef)
                                    && self.is_where_template_def(def_id)
                                {
                                    self.emit_malformed(
                                        &format!(
                                            "`template where` `{}` cannot be used as a value or type; use it in a `where use` clause",
                                            field.name
                                        ),
                                        span,
                                    );
                                    return self.make_invalid_expr(span);
                                }
                                Expr {
                                    hir_id: self.next_hir_id(),
                                    kind: ExprKind::ResolvedDef {
                                        name: field.name,
                                        has_clause_param: false,
                                        def_id,
                                    },
                                    span,
                                }
                            }
                            Ok(_) => {
                                self.emit_malformed("static member is not a declaration", span);
                                self.make_invalid_expr(span)
                            }
                            Err(error) => {
                                if is_adt_body
                                    && matches!(
                                        &error,
                                        resolve::ResolveError::UnresolvedIdentifier { .. }
                                    )
                                {
                                    // Variants are selected from the completed nominal
                                    // descriptor during elaboration, including forward defs.
                                    let hir_id = self.next_hir_id();
                                    self.record_trait_sources(hir_id, span);
                                    return Expr {
                                        hir_id,
                                        kind: ExprKind::Projection(
                                            self.arena.alloc_expr(base_expr),
                                            field,
                                        ),
                                        span,
                                    };
                                }
                                self.emit_resolve_error(error);
                                self.make_invalid_expr(span)
                            }
                        };
                    }
                }
                let base_ref = self.arena.alloc_expr(base_expr);
                let field_ident = self.node_to_ident(children[1]);
                let hir_id = self.next_hir_id();
                self.record_trait_sources(hir_id, span);
                let candidates = self
                    .resolver
                    .accessible_type_members(field_ident.name, self.file_scope);
                self.package
                    .member_access
                    .insert(hir_id, std::sync::Arc::clone(&candidates));
                let head = match base_ref.kind {
                    ExprKind::NFApplication(head, _) => head,
                    _ => base_ref,
                };
                if matches!(head.kind, ExprKind::ResolvedDef { def_id, .. }
                    if self.resolver.find_scope_for_def(def_id)
                        .and_then(|id| self.resolver.scope_tree().get(id))
                        .is_some_and(|scope| scope.kind == resolve::scope::ScopeKind::TypeAlias))
                    || self.package.member_projections.contains_key(&head.hir_id)
                    || self
                        .package
                        .deferred_member_projections
                        .contains_key(&head.hir_id)
                    || matches!(
                        base_ref.kind,
                        ExprKind::Application(..) | ExprKind::ExtendedApplication(..)
                    )
                {
                    self.package
                        .deferred_member_projections
                        .insert(hir_id, candidates);
                }
                Expr {
                    hir_id,
                    kind: ExprKind::Projection(base_ref, field_ident),
                    span,
                }
            }
            NodeKind::Int => self.make_lit_expr(LitKind::Integer(self.source_text(node)), span),
            NodeKind::Real => self.make_lit_expr(LitKind::Float(self.source_text(node)), span),
            NodeKind::Str | NodeKind::StringConcat | NodeKind::StringInterpolation => {
                self.lower_string_literal(ctx, node, span)
            }
            NodeKind::Char => match self
                .with_source_text(node, decode_character_literal)
                .unwrap_or_else(|| decode_character_literal(""))
            {
                Ok(value) => self.make_lit_expr(LitKind::Char(value), span),
                Err(error) => self.invalid_literal(error, span),
            },
            NodeKind::LiteralExtension => {
                let literal = self.lower_expr(ctx, children[0]);
                let literal = self.arena.alloc_expr(literal);
                let suffix = self.node_to_ident(children[1]);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::LiteralConversion { literal, suffix },
                    span,
                }
            }
            NodeKind::Bool => {
                let val = self
                    .with_source_text(node, |text| text == "true")
                    .unwrap_or(false);
                self.make_lit_expr(LitKind::Bool(val), span)
            }
            NodeKind::Symbol => {
                self.make_lit_expr(LitKind::Symbol(self.node_to_symbol(children[0])), span)
            }
            NodeKind::Unit => Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::Unit,
                span,
            },
            NodeKind::Null => Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::Null,
                span,
            },
            NodeKind::Undefined => Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::Undefined,
                span,
            },

            NodeKind::Wildcard => Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::TyPlaceholder,
                span,
            },
            NodeKind::TraitBound => {
                let subject = self.lower_expr(ctx, children[0]);
                let interface = self.lower_expr(ctx, children[1]);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::TraitBound(
                        self.arena.alloc_expr(subject),
                        self.arena.alloc_expr(interface),
                    ),
                    span,
                }
            }
            NodeKind::Refer => {
                let inner = self.lower_expr(ctx, children[0]);
                let inner_ref = self.arena.alloc_expr(inner);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::Ref(inner_ref),
                    span,
                }
            }
            NodeKind::Deref => {
                let inner = self.lower_expr(ctx, children[0]);
                let inner_ref = self.arena.alloc_expr(inner);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::Deref(inner_ref),
                    span,
                }
            }
            NodeKind::ErrorNew => {
                let inner = self.lower_expr(ctx, children[0]);
                let inner_ref = self.arena.alloc_expr(inner);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::ErrorNew(inner_ref),
                    span,
                }
            }
            NodeKind::Application => {
                self.lower_application_expr(ctx, children[0], children[1], span)
            }
            NodeKind::ExtendedApplication => {
                let callee = self.lower_expr(ctx, children[0]);
                let callee_ref = self.arena.alloc_expr(callee);
                let args = self.lower_extend_args(ctx, children[1]);
                let hir_id = self.next_hir_id();
                self.capture_lexical_call_locals(hir_id);
                Expr {
                    hir_id,
                    kind: ExprKind::ExtendedApplication(callee_ref, args),
                    span,
                }
            }
            NodeKind::NormalFormHeadApplication => {
                let base = self.lower_expr(ctx, children[0]);
                let base_ref = self.arena.alloc_expr(base);
                let args: &'hir [Arg<'hir>] = self.lower_args(ctx, children[1]);

                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::NFApplication(base_ref, args),
                    span,
                }
            }
            NodeKind::RangeFull
            | NodeKind::RangeTo
            | NodeKind::RangeToInclusive
            | NodeKind::RangeFrom
            | NodeKind::RangeFromTo
            | NodeKind::RangeFromToInclusive => {
                let (start, end) = match kind {
                    NodeKind::RangeFull => (None, None),
                    NodeKind::RangeTo | NodeKind::RangeToInclusive => (None, Some(children[0])),
                    NodeKind::RangeFrom => (Some(children[0]), None),
                    _ => (Some(children[0]), Some(children[1])),
                };
                let start = start.map(|node| {
                    let value = self.lower_expr(ctx, node);
                    self.arena.alloc_expr(value) as &Expr<'hir>
                });
                let end = end.map(|node| {
                    let value = self.lower_expr(ctx, node);
                    self.arena.alloc_expr(value) as &Expr<'hir>
                });
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::Range {
                        start,
                        end,
                        inclusive: matches!(
                            kind,
                            NodeKind::RangeToInclusive | NodeKind::RangeFromToInclusive
                        ),
                    },
                }
            }
            NodeKind::IndexApplication => {
                self.lower_index_expr(ctx, children[0], children[1], span)
            }
            NodeKind::Object => {
                let nodes = self
                    .ast
                    .get_multi_child_slice(children[0])
                    .unwrap_or(&[])
                    .to_vec();
                let mut entries = Vec::with_capacity(nodes.len());
                for node in nodes {
                    if self.ast.get_node_kind(node) == Some(NodeKind::Property) {
                        let parts = self.ast.get_children(node);
                        let ident = self.node_to_ident(parts[0]);
                        let value = self.lower_expr(ctx, parts[1]);
                        entries.push(hir::expr::ObjectEntry::Property(hir::expr::FieldExpr {
                            ident,
                            expr: self.arena.alloc_expr(value),
                            span: self.ast.get_span(node).unwrap_or(span),
                        }));
                    } else {
                        let value = self.lower_expr(ctx, node);
                        entries.push(hir::expr::ObjectEntry::Value(self.arena.alloc_expr(value)));
                    }
                }
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::Object(entries),
                }
            }
            NodeKind::TokenBuffer => self.lower_token_buffer(ctx, children[0], span),
            NodeKind::Tuple => self.lower_tuple_expr(ctx, children[0], span),
            NodeKind::ListOf => self.lower_list_expr(ctx, children[0], span),
            NodeKind::Block
            | NodeKind::DoBlock
            | NodeKind::UnsafeBlock
            | NodeKind::AsyncBlock
            | NodeKind::ComptimeBlock => {
                if matches!(kind, NodeKind::AsyncBlock) {
                    self.package
                        .pending_semantics
                        .push((span, format!("{kind:?}")));
                }
                let block = self.lower_block(ctx, node);
                let block_ref = self.arena.alloc_block(block);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: match kind {
                        NodeKind::UnsafeBlock => ExprKind::UnsafeBlock(block_ref),
                        NodeKind::ComptimeBlock => ExprKind::ComptimeBlock(block_ref),
                        _ => ExprKind::Block(block_ref),
                    },
                    span,
                }
            }
            NodeKind::IfStatement => {
                self.lower_if_stmt(ctx, children[0], children[1], children[2], span)
            }
            NodeKind::ErrorQualifiedType => {
                let errors = self.lower_expr(ExprContext::Type, children[0]);
                let result = self.lower_expr(ExprContext::Type, children[1]);
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::ErrorQualifiedType(
                        self.arena.alloc_expr(errors),
                        self.arena.alloc_expr(result),
                    ),
                }
            }
            NodeKind::ErrorPropagation => {
                let value = self.lower_expr(ctx, children[0]);
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::ErrorPropagate(self.arena.alloc_expr(value)),
                }
            }
            NodeKind::ErrorElimination => {
                let value = self.lower_expr(ctx, children[0]);
                let value = self.arena.alloc_expr(value);
                let nodes = self
                    .ast
                    .get_multi_child_slice(children[1])
                    .unwrap_or(&[])
                    .to_vec();
                let mut catches = Vec::new();
                let mut arms = Vec::new();
                for (index, node) in nodes.iter().copied().enumerate() {
                    let mut head = node;
                    while let Some((
                        NodeKind::Attribute | NodeKind::AttributeSetTrue,
                        _,
                        children,
                    )) = self.ast.get_node(head)
                    {
                        head = children[1];
                    }
                    let is_catch =
                        matches!(self.ast.get_node(head), Some((NodeKind::CatchArm, _, _)));
                    let arm = self.lower_match_arm(ctx, node);
                    if is_catch {
                        catches.push((index, arm));
                    } else {
                        arms.push(arm);
                    }
                }
                let valid = match catches.as_slice() {
                    [] => true,
                    [(index, _)] => *index == 0 || *index + 1 == nodes.len(),
                    [(first, _), (last, _)] => *first == 0 && *last + 1 == nodes.len(),
                    _ => false,
                };
                if !valid {
                    self.emit_malformed(
                        "error elimination permits at most one leading catch and at most one trailing catch",
                        span,
                    );
                }
                let mut before = None;
                let mut after = None;
                if catches.len() == 2 {
                    let (_, first) = catches.remove(0);
                    let (_, last) = catches.remove(0);
                    before = Some(&self.arena.alloc_arm_slice(vec![first])[0]);
                    after = Some(&self.arena.alloc_arm_slice(vec![last])[0]);
                } else if let Some((index, arm)) = catches.into_iter().next() {
                    // A lone `catch` (no ordinary arms, `nodes.len() == 1`) or a `catch` after
                    // ordinary arms (`index + 1 == nodes.len()`) is trailing; a `catch` placed
                    // before ordinary arms (`index == 0 && nodes.len() > 1`) is leading.
                    if index + 1 == nodes.len() {
                        after = Some(&self.arena.alloc_arm_slice(vec![arm])[0]);
                    } else {
                        before = Some(&self.arena.alloc_arm_slice(vec![arm])[0]);
                    }
                }
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::ErrorHandle {
                        value,
                        before,
                        arms: self.arena.alloc_arm_slice(arms),
                        after,
                    },
                }
            }
            NodeKind::EffectQualifiedType => {
                let effects = self.lower_expr(ExprContext::Type, children[0]);
                let result = self.lower_expr(ExprContext::Type, children[1]);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::EffectQualifiedType(
                        self.arena.alloc_expr(effects),
                        self.arena.alloc_expr(result),
                    ),
                    span,
                }
            }
            NodeKind::ReachabilityQualifiedType => {
                let target_nodes: Vec<NodeIndex> =
                    if let Some((NodeKind::Tuple, _, tuple_children)) =
                        self.ast.get_node(children[0])
                    {
                        self.ast
                            .get_multi_child_slice(tuple_children[0])
                            .unwrap_or(&[])
                            .to_vec()
                    } else {
                        vec![children[0]]
                    };
                let targets: Vec<_> = target_nodes
                    .into_iter()
                    .map(|target| self.lower_expr(ExprContext::ReachabilityAnnotation, target))
                    .collect();
                let inner = self.lower_expr(ExprContext::Type, children[1]);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::ReachabilityQualifiedType {
                        targets: self.arena.alloc_expr_slice(targets),
                        inner: self.arena.alloc_expr(inner),
                    },
                    span,
                }
            }
            NodeKind::OptionPropagation => {
                let value = self.lower_expr(ctx, children[0]);
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::OptionPropagate(self.arena.alloc_expr(value)),
                }
            }
            NodeKind::EffectPropagation => {
                let computation = self.lower_expr(ctx, children[0]);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::EffectRequest(self.arena.alloc_expr(computation)),
                    span,
                }
            }
            NodeKind::Await => {
                let inner = self.lower_expr(ctx, children[0]);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::Await(self.arena.alloc_expr(inner)),
                    span,
                }
            }
            NodeKind::EffectElimination => {
                // Reuse lexical pattern binding, not match evaluation semantics.
                let computation = self.lower_expr(ctx, children[0]);
                let computation = self.arena.alloc_expr(computation);
                let nodes = self
                    .ast
                    .get_multi_child_slice(children[1])
                    .unwrap_or(&[])
                    .to_vec();
                let arms: Vec<_> = nodes
                    .into_iter()
                    .map(|node| self.lower_match_arm(ctx, node))
                    .collect();
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::EffectHandle(computation, self.arena.alloc_arm_slice(arms)),
                    span,
                }
            }
            NodeKind::HandlerApplication => {
                let value = self.lower_expr(ctx, children[0]);
                let handler = self.lower_expr(ctx, children[1]);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::HandlerApplication(
                        self.arena.alloc_expr(value),
                        self.arena.alloc_expr(handler),
                    ),
                    span,
                }
            }
            NodeKind::PostMatch => self.lower_post_match_expr(ctx, children[0], children[1], span),
            NodeKind::Assign => self.lower_assign_expr(ctx, children[0], children[1], span),
            NodeKind::AddAssign
            | NodeKind::SubAssign
            | NodeKind::MulAssign
            | NodeKind::DivAssign
            | NodeKind::RemAssign => {
                self.lower_assign_op_expr(ctx, kind, children[0], children[1], span)
            }
            NodeKind::Assumes => {
                let condition = self.lower_expr(ExprContext::RuntimeProposition, children[1]);
                let hir_id = self.next_hir_id();
                if children[0] != 0 {
                    let label = self.node_to_ident(children[0]);
                    self.package.statement_labels.insert(hir_id, label);
                }
                Expr {
                    hir_id,
                    kind: ExprKind::Assumes(self.arena.alloc_expr(condition)),
                    span,
                }
            }
            NodeKind::Asserts => {
                let condition = self.lower_expr(ExprContext::RuntimeProposition, children[1]);
                let hir_id = self.next_hir_id();
                if children[0] != 0 {
                    let label = self.node_to_ident(children[0]);
                    self.package.statement_labels.insert(hir_id, label);
                }
                Expr {
                    hir_id,
                    kind: ExprKind::Asserts(self.arena.alloc_expr(condition)),
                    span,
                }
            }
            NodeKind::Invariant => {
                let condition = self.lower_expr(ExprContext::RuntimeProposition, children[1]);
                let hir_id = self.next_hir_id();
                if children[0] != 0 {
                    let label = self.node_to_ident(children[0]);
                    self.package.statement_labels.insert(hir_id, label);
                }
                Expr {
                    hir_id,
                    kind: ExprKind::Invariant(self.arena.alloc_expr(condition)),
                    span,
                }
            }
            NodeKind::Decreases => {
                let metric = self.lower_expr(ExprContext::RuntimeProposition, children[1]);
                let hir_id = self.next_hir_id();
                if children[0] != 0 {
                    let label = self.node_to_ident(children[0]);
                    self.package.statement_labels.insert(hir_id, label);
                }
                Expr {
                    hir_id,
                    kind: ExprKind::Decreases(self.arena.alloc_expr(metric)),
                    span,
                }
            }
            NodeKind::RefinedType => {
                let base = self.lower_expr(ctx, children[1]);
                self.refinement_depth += 1;
                let requirement = self.lower_expr(ExprContext::ComptimeProposition, children[0]);
                self.refinement_depth -= 1;
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::RefinedType {
                        requirement: self.arena.alloc_expr(requirement),
                        base: self.arena.alloc_expr(base),
                    },
                }
            }
            NodeKind::Defer => {
                let value = self.lower_expr(ctx, children[0]);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::Defer(self.arena.alloc_expr(value)),
                    span,
                }
            }
            NodeKind::ReturnStatement => {
                self.lower_return_stmt(ctx, children[0], children[1], span)
            }
            NodeKind::ResumeStatement => {
                self.lower_resume_stmt(ctx, children[0], children[1], span)
            }
            NodeKind::BreakStatement => self.lower_break_stmt(ctx, children[0], children[1], span),
            NodeKind::ContinueStatement => {
                self.lower_continue_stmt(ctx, children[0], children[1], span)
            }
            NodeKind::TypeCast => {
                let expr = self.lower_expr(ctx, children[0]);
                let ty = self.lower_expr(ExprContext::CastType, children[1]);
                let expr_ref = self.arena.alloc_expr(expr);
                let ty_ref = self.arena.alloc_expr(ty);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::Cast(expr_ref, ty_ref),
                    span,
                }
            }
            NodeKind::DynCast => {
                let expr = self.lower_expr(ctx, children[0]);
                let interface = self.lower_expr(ExprContext::Trait, children[1]);
                let hir_id = self.next_hir_id();
                self.record_trait_sources(hir_id, span);
                Expr {
                    hir_id,
                    kind: ExprKind::DynCast(
                        self.arena.alloc_expr(expr),
                        self.arena.alloc_expr(interface),
                    ),
                    span,
                }
            }
            NodeKind::Lambda => self.lower_lambda_expr(ctx, node, span),
            NodeKind::PostLambda => {
                self.lower_post_lambda_expr(ctx, children[0], children[1], span)
            }
            NodeKind::PointerType => {
                let inner = self.lower_expr(ExprContext::Type, children[0]);
                let inner_ref = self.arena.alloc_expr(inner);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::TyPtr(inner_ref),
                    span,
                }
            }
            NodeKind::OptionalType => {
                let inner = self.lower_expr(ExprContext::Type, children[0]);
                let inner_ref = self.arena.alloc_expr(inner);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::TyOptional(inner_ref),
                    span,
                }
            }
            NodeKind::TraitObjectType => {
                let inner = self.lower_expr(ExprContext::Trait, children[0]);
                let inner_ref = self.arena.alloc_expr(inner);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::TyTraitObject(inner_ref),
                    span,
                }
            }
            NodeKind::LiftType => {
                let inner = self.lower_expr(ExprContext::Type, children[0]);
                let inner_ref = self.arena.alloc_expr(inner);
                Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::LiftType(inner_ref),
                    span,
                }
            }
            NodeKind::ClosureQualifiedType => {
                let context = self.lower_expr(ExprContext::Type, children[0]);
                let body = self.lower_expr(ExprContext::Type, children[1]);
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::TyClosure(
                        self.arena.alloc_expr(context),
                        self.arena.alloc_expr(body),
                    ),
                }
            }
            NodeKind::ClosureEnvironment => {
                let mut bindings = Vec::new();
                for node in self.ast.get_multi_child_slice(children[0]).unwrap_or(&[]) {
                    let fields = self.ast.get_children(*node);
                    let name = self.node_to_ident(fields[0]);
                    let ty = self.lower_expr(ExprContext::Type, fields[1]);
                    let value = if fields[2] == 0 {
                        None
                    } else {
                        let value = self.lower_expr(ctx, fields[2]);
                        Some(self.arena.alloc_expr(value))
                    };
                    bindings.push(hir::expr::ClosureEnvironmentBinding {
                        name,
                        ty: self.arena.alloc_expr(ty),
                        value,
                    });
                }
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::TyClosureEnvironment(
                        self.arena.alloc_closure_environment_binding_slice(bindings),
                    ),
                }
            }
            NodeKind::FnType => self.lower_fn_type_expr(node, span),
            NodeKind::Attribute => {
                let attr = self.lower_expr(ctx, children[0]);
                let target = self.lower_expr(ctx, children[1]);
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::Attributed(
                        self.arena.alloc_expr(attr),
                        self.arena.alloc_expr(target),
                    ),
                }
            }
            NodeKind::ForType => self.lower_for_type_expr(children[0], children[1], span),
            NodeKind::Arrow => self.lower_arrow_type_expr(children[0], children[1], span),
            NodeKind::ExprStatement => self.lower_expr(ctx, children[0]),
            NodeKind::TypeBindPattern => self.lower_expr(ctx, children[0]),
            NodeKind::InlineStatement => {
                let inner_node = children[0];
                let unwrapped = match self.ast.get_node(inner_node) {
                    Some((NodeKind::ExprStatement, _, inner_children)) => {
                        inner_children.first().copied().unwrap_or(inner_node)
                    }
                    _ => inner_node,
                };
                if matches!(
                    self.ast.get_node(unwrapped),
                    Some((NodeKind::PostMatch, _, _))
                ) {
                    self.emit_unsupported_node(
                        "`inline expr match` is not valid Flurry syntax; use `inline if expr is do { ... }` instead",
                        span,
                    );
                    return self.make_invalid_expr(span);
                }
                let control = self.lower_expr(ctx, inner_node);
                if !matches!(
                    &control.kind,
                    ExprKind::If(..)
                        | ExprKind::When(..)
                        | ExprKind::Match(..)
                        | ExprKind::For { .. }
                ) {
                    self.emit_unsupported_node(
                        "inline requires if, when, pattern matching or for control flow",
                        span,
                    );
                    return self.make_invalid_expr(span);
                }
                Expr {
                    hir_id: self.next_hir_id(),
                    span,
                    kind: ExprKind::InlineControl(self.arena.alloc_expr(control)),
                }
            }

            // ── Desugaring: bool matches ─────────────────────────────────
            // `a matches b`  →  `match a { b => true, _ => false }`
            NodeKind::BoolMatches => {
                self.lower_bool_matches_expr(ctx, children[0], children[1], span)
            }

            // ── Desugaring: if-is-match ──────────────────────────────────
            // `if a is b do { c } else { d }`  →  `match a { b => c, _ => d }`
            NodeKind::IfIsMatch => self.lower_if_is_match_expr(
                ctx,
                children[0],
                children[1],
                children[2],
                children[3],
                span,
            ),

            // ── Desugaring: if-match (same as post-match) ────────────────
            // `if a is { b => c, … }`  →  `match a { b => c, … }`
            NodeKind::IfMatch => self.lower_post_match_expr(ctx, children[0], children[1], span),

            // ── WhenStatement ────────────────────────────────────────────
            // `when { cond1 => body1, cond2 => body2, … }`
            NodeKind::WhenStatement => {
                self.lower_when_stmt(ctx, children.first().copied().unwrap_or(0), span)
            }

            // ── Desugaring: while ────────────────────────────────────────
            // `while :label? cond { body }`
            //   →  `loop { if !cond { break :label }; body }`
            NodeKind::WhileStatement => {
                self.lower_while_stmt(ctx, children[0], children[1], children[2], span)
            }

            // ── Desugaring: while-is-match ───────────────────────────────
            // `while :label? scrutinee is pat { body }`
            //   →  `loop { match scrutinee { pat => body, _ => break :label } }`
            NodeKind::WhileIsMatch => self.lower_while_is_match_expr(
                ctx,
                children[0],
                children[1],
                children[2],
                children[3],
                span,
            ),

            // ── Desugaring: while-match ──────────────────────────────────
            // `while :label? scrutinee is do { arms… }`
            //   →  `loop { match scrutinee { arms… } }`
            NodeKind::WhileMatch => {
                self.lower_while_match_expr(ctx, children[0], children[1], children[2], span)
            }

            // Preserve the iterable, pattern, guard and loop identity in HIR.
            // Protocol selection belongs to elaboration, not AST lowering.
            NodeKind::ForStatement => self.lower_for_stmt(ctx, node),
            NodeKind::PipePrepend => {
                self.emit_unsupported_node("pipeline operator `|>` (reserved)", span);
                self.make_invalid_expr(span)
            }

            other => {
                self.emit_unsupported_node(&crate::error::describe_node_kind(other), span);
                self.make_invalid_expr(span)
            }
        }
    }

    pub(crate) fn lower_id_expr(&mut self, ctx: ExprContext, node: NodeIndex) -> Expr<'hir> {
        let Some((NodeKind::Id, span, _children)) = self.ast.get_node(node) else {
            unreachable!(
                "not an id node or invalid id node: no such node index {:?}",
                node
            );
        };

        let identifier = self.node_to_ident(node);
        let next_hir_id = self.next_hir_id();
        if self.refinement_depth > 0 && identifier.name.as_str() == "Itself" {
            return Expr {
                hir_id: next_hir_id,
                kind: ExprKind::RefinementSubject,
                span,
            };
        }
        if let Some(digits) = identifier.name.as_str().strip_prefix('_') {
            if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return Expr {
                    hir_id: next_hir_id,
                    kind: ExprKind::TacticParameter(digits.parse().unwrap_or(usize::MAX)),
                    span,
                };
            }
        }
        match self.resolve(identifier) {
            Ok(resolution) => match resolution.kind {
                BindingKind::FnParam(ast_node_ref) => {
                    let hir_id = self.lookup_hir_id(ast_node_ref).unwrap();
                    Expr {
                        hir_id: next_hir_id,
                        kind: ExprKind::ResolvedFnParam(identifier.name, hir_id),
                        span,
                    }
                }
                BindingKind::Local(ast_node_ref) => {
                    let hir_id = self.lookup_hir_id(ast_node_ref).unwrap();
                    Expr {
                        hir_id: next_hir_id,
                        kind: ExprKind::ResolvedLocal(identifier.name, hir_id),
                        span,
                    }
                }
                BindingKind::ExpandedLocal(site, output) => {
                    let hir_id = self.expanded_locals[&(site, output)];
                    Expr {
                        hir_id: next_hir_id,
                        span,
                        kind: ExprKind::ResolvedLocal(identifier.name, hir_id),
                    }
                }
                BindingKind::ClauseParam(def_id, _) => Expr {
                    hir_id: next_hir_id,
                    kind: ExprKind::ResolvedClauseParam(identifier.name, def_id),
                    span,
                },
                BindingKind::Definition(def_id, _scope_id) => {
                    if !matches!(ctx, ExprContext::TemplateRef)
                        && self.is_where_template_def(def_id)
                    {
                        self.emit_malformed(
                            &format!(
                                "`template where` `{}` cannot be used as a value or type; use it in a `where use` clause",
                                identifier.name
                            ),
                            span,
                        );
                        return self.make_invalid_expr(span);
                    }
                    Expr {
                        hir_id: next_hir_id,
                        kind: ExprKind::ResolvedDef {
                            name: identifier.name,
                            has_clause_param: false,
                            def_id,
                            // scope_id: ..
                        },
                        span,
                    }
                }
                BindingKind::LoopLabel(_) => {
                    self.emit_malformed("loop label cannot be used as an expression", span);
                    self.make_invalid_expr(span)
                }
            },
            Err(err) => {
                // Definition metadata is still awaiting attribute elaboration.
                // Preserve unresolved names in the tree, as in its source-text
                // predecessor; access errors must not be hidden by deferral.
                if !matches!(ctx, ExprContext::Attribute | ExprContext::Configuration)
                    || !matches!(err, resolve::ResolveError::UnresolvedIdentifier { .. })
                {
                    self.emit_resolve_error(err);
                }
                Expr {
                    hir_id: next_hir_id,
                    kind: ExprKind::UnresolvedIdent(identifier.name),
                    span,
                }
            }
        }
    }

    pub(crate) fn lower_builtin_view_expr(
        &mut self,
        _ctx: ExprContext,
        node: NodeIndex,
    ) -> Expr<'hir> {
        let Some((NodeKind::TakeView, _span, children)) = self.ast.get_node(node) else {
            unreachable!(
                "not a take view node or invalid take view node: no such node index {:?}",
                node
            );
        };

        let Some((expected_symbol, span, symbol_children)) = self.ast.get_node(children[0]) else {
            unreachable!(
                "not a builtin view node or invalid builtin view node: no such node index {:?}",
                children[0]
            );
        };

        if NodeKind::Symbol != expected_symbol {
            self.emit_unsupported_node("builtin view with a non-symbol operand", span);
            return self.make_invalid_expr(span);
        }

        let builtin_name = self.node_to_symbol(symbol_children[0]);

        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Builtin(builtin_name),
            span,
        }
    }

    /// Lower an AST block (or block-like) node into an HIR [`Block`].
    pub(crate) fn lower_block(&mut self, ctx: ExprContext, node: NodeIndex) -> Block<'hir> {
        let depth = self.recursion_depth;
        self.recursion_depth = depth + 1;
        let out = if depth & 15 == 15 {
            stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
                self.lower_block_inner(ctx, node)
            })
        } else {
            self.lower_block_inner(ctx, node)
        };
        self.recursion_depth = depth;
        out
    }

    fn lower_block_inner(&mut self, ctx: ExprContext, node: NodeIndex) -> Block<'hir> {
        let Some((kind, span, children)) = self.ast.get_node(node) else {
            unreachable!("invalid block node: no such node index {:?}", node);
        };

        // For single-child block variants (DoBlock, AsyncBlock, etc.),
        // the child is the actual Block node.
        let block_node = match kind {
            NodeKind::DoBlock
            | NodeKind::AsyncBlock
            | NodeKind::UnsafeBlock
            | NodeKind::ComptimeBlock => children[0],
            _ => node,
        };

        let block_kind = self.ast.get_node_kind(block_node);

        match block_kind {
            Some(NodeKind::Block | NodeKind::FileScope) => {
                let children = self.ast.get_children(block_node);
                let elems_node = children[0];
                let elem_nodes = self.ast.get_multi_child_slice(elems_node).unwrap_or(&[]);
                let previous_scope = self.file_scope;
                let previous_depth = self.resolver.ribs().depth();
                if let Some(scope) = self.resolver.block_scope(self.ast_node_ref(block_node)) {
                    self.file_scope = scope;
                    self.resolver
                        .ribs_mut()
                        .push(resolve::Rib::new(RibKind::Block, scope));
                }
                let block = self.lower_stmts_to_block(ctx, elem_nodes, span);
                self.local_exit(previous_depth);
                self.file_scope = previous_scope;
                block
            }
            _ => {
                // Single expression treated as a block with a trailing expr
                let expr = self.lower_expr(ctx, block_node);
                let expr_ref = self.arena.alloc_expr(expr);
                Block {
                    hir_id: self.next_hir_id(),
                    stmts: &[],
                    expr: Some(expr_ref),
                    span,
                }
            }
        }
    }

    /// Lower a list of statement-level nodes into a Block.
    fn lower_stmts_to_block(
        &mut self,
        ctx: ExprContext,
        stmt_nodes: &[NodeIndex],
        span: Span,
    ) -> Block<'hir> {
        let depth = self.recursion_depth;
        self.recursion_depth = depth + 1;
        let out = if depth & 15 == 15 {
            stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
                self.lower_stmts_to_block_inner(ctx, stmt_nodes, span)
            })
        } else {
            self.lower_stmts_to_block_inner(ctx, stmt_nodes, span)
        };
        self.recursion_depth = depth;
        out
    }

    fn lower_stmts_to_block_inner(
        &mut self,
        ctx: ExprContext,
        stmt_nodes: &[NodeIndex],
        span: Span,
    ) -> Block<'hir> {
        let rib = self.local_enter(RibKind::Block);
        let mut stmts: Vec<Expr<'hir>> = Vec::new();
        let mut trailing_expr: Option<&'hir Expr<'hir>> = None;

        for (i, &stmt_node) in stmt_nodes.iter().enumerate() {
            let Some((kind, span, _children)) = self.ast.get_node(stmt_node) else {
                continue;
            };

            let is_last = i == stmt_nodes.len() - 1;

            match kind {
                // Item definitions → ExprKind::Item
                NodeKind::Function
                | NodeKind::FunctionTemplateDef
                | NodeKind::FunctionTemplateInstance
                | NodeKind::FunctionTemplateInstanceWithParams
                | NodeKind::StructDef
                | NodeKind::EnumDef
                | NodeKind::TraitDef
                | NodeKind::DeriverDef
                | NodeKind::DeriveDef
                | NodeKind::NamedDeriveDef
                | NodeKind::AssocDecl
                | NodeKind::ImplDef
                | NodeKind::NamedImplDef
                | NodeKind::ImplTraitDef
                | NodeKind::NegImplTraitDef
                | NodeKind::NamedImplTraitDef
                | NodeKind::TypealiasDef
                | NodeKind::ModuleDef
                | NodeKind::NormalFormHeadDef
                | NodeKind::AlgebraicEffect
                | NodeKind::EffectEnumDef
                | NodeKind::UnionDef
                | NodeKind::ExtendDef
                | NodeKind::ExtendTraitDef
                | NodeKind::CaseDef
                | NodeKind::NewtypeDef
                | NodeKind::ConstDef
                | NodeKind::StaticDef
                | NodeKind::StaticVarDef
                | NodeKind::TestDef
                | NodeKind::TestTemplateDef
                | NodeKind::TestTemplateInstance => {
                    let owner_id = self.lower_item_in_block(stmt_node);
                    let stmt_span = self.ast.get_span(stmt_node).unwrap_or(span);
                    stmts.push(Expr {
                        hir_id: self.next_hir_id(),
                        kind: ExprKind::Item(owner_id),
                        span: stmt_span,
                    });
                }

                // Let / Const declarations → ExprKind::Let
                NodeKind::LetDecl | NodeKind::VarDecl | NodeKind::ConstDecl => {
                    let let_decl = self.lower_let_decl(ctx, stmt_node);
                    let let_ref = self.arena.alloc_let_decl(let_decl);
                    let stmt_span = self.ast.get_span(stmt_node).unwrap_or(span);
                    stmts.push(Expr {
                        hir_id: self.next_hir_id(),
                        kind: ExprKind::Let(let_ref),
                        span: stmt_span,
                    });
                }

                // Use/mod statements → ExprKind::Item
                NodeKind::UseStatement | NodeKind::ModStatement => {
                    let owner_id = self.lower_item_in_block(stmt_node);
                    let stmt_span = self.ast.get_span(stmt_node).unwrap_or(span);
                    stmts.push(Expr {
                        hir_id: self.next_hir_id(),
                        kind: ExprKind::Item(owner_id),
                        span: stmt_span,
                    });
                }

                NodeKind::ImplUse => {
                    let stmt_span = self.ast.get_span(stmt_node).unwrap_or(span);
                    self.emit_malformed(
                        "`impl use` is only allowed at module or type scope, not inside a block expression",
                        stmt_span,
                    );
                }

                // Expression statements → ExprKind::Semi
                NodeKind::ExprStatement => {
                    let children = self.ast.get_children(stmt_node);
                    let expr = self.lower_expr(ctx, children[0]);
                    let expr_ref = self.arena.alloc_expr(expr);
                    let stmt_span = self.ast.get_span(stmt_node).unwrap_or(span);
                    stmts.push(Expr {
                        hir_id: self.next_hir_id(),
                        kind: ExprKind::Semi(expr_ref),
                        span: stmt_span,
                    });
                }

                // Attributes wrapping definitions
                NodeKind::Attribute | NodeKind::AttributeSetTrue => {
                    let children = self.ast.get_children(stmt_node);
                    let mut def_node = children[1];
                    while matches!(
                        self.ast.get_node_kind(def_node),
                        Some(NodeKind::Attribute | NodeKind::AttributeSetTrue)
                    ) {
                        def_node = self.ast.get_children(def_node)[1];
                    }
                    let def_kind = self.ast.get_node_kind(def_node);
                    if matches!(
                        def_kind,
                        Some(
                            NodeKind::Function
                                | NodeKind::FunctionTemplateDef
                                | NodeKind::FunctionTemplateInstance
                                | NodeKind::FunctionTemplateInstanceWithParams
                                | NodeKind::StructDef
                                | NodeKind::EnumDef
                                | NodeKind::TraitDef
                                | NodeKind::DeriverDef
                                | NodeKind::DeriveDef
                                | NodeKind::NamedDeriveDef
                                | NodeKind::AssocDecl
                                | NodeKind::ImplDef
                                | NodeKind::NamedImplDef
                                | NodeKind::ImplTraitDef
                                | NodeKind::NegImplTraitDef
                                | NodeKind::NamedImplTraitDef
                                | NodeKind::TypealiasDef
                                | NodeKind::ModuleDef
                                | NodeKind::NormalFormHeadDef
                                | NodeKind::AlgebraicEffect
                                | NodeKind::EffectEnumDef
                                | NodeKind::UnionDef
                                | NodeKind::ExtendDef
                                | NodeKind::ExtendTraitDef
                                | NodeKind::CaseDef
                                | NodeKind::NewtypeDef
                                | NodeKind::ConstDef
                                | NodeKind::StaticDef
                                | NodeKind::StaticVarDef
                                | NodeKind::TestDef
                                | NodeKind::TestTemplateDef
                                | NodeKind::TestTemplateInstance
                        )
                    ) {
                        // Classify through wrappers, but lower the original chain so
                        // attributes retain their targets and lexical environment.
                        let owner_id = self.lower_item_in_block(stmt_node);
                        let stmt_span = self.ast.get_span(stmt_node).unwrap_or(span);
                        stmts.push(Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::Item(owner_id),
                            span: stmt_span,
                        });
                    } else {
                        self.package.pending_semantics.push((
                            self.ast.get_span(stmt_node).unwrap_or(span),
                            "block attribute or modifier".into(),
                        ));
                        let expr = self.lower_expr(ctx, children[1]);
                        let expr_ref = self.arena.alloc_expr(expr);
                        let stmt_span = self.ast.get_span(stmt_node).unwrap_or(span);
                        stmts.push(Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::Semi(expr_ref),
                            span: stmt_span,
                        });
                    }
                }

                // Last expression (no semicolon) becomes trailing expr
                _ if is_last => {
                    let expr = self.lower_expr(ctx, stmt_node);
                    let expr_ref = self.arena.alloc_expr(expr);
                    trailing_expr = Some(expr_ref);
                }

                // Everything else becomes a semi expression
                _ => {
                    let expr = self.lower_expr(ctx, stmt_node);
                    let expr_ref = self.arena.alloc_expr(expr);
                    let stmt_span = self.ast.get_span(stmt_node).unwrap_or(span);
                    stmts.push(Expr {
                        hir_id: self.next_hir_id(),
                        kind: ExprKind::Semi(expr_ref),
                        span: stmt_span,
                    });
                }
            }
        }

        self.local_exit(rib);
        let stmts_slice = self.arena.alloc_expr_slice(stmts);
        Block {
            hir_id: self.next_hir_id(),
            stmts: stmts_slice,
            expr: trailing_expr,
            span,
        }
    }

    fn lower_for_stmt(&mut self, ctx: ExprContext, node: NodeIndex) -> Expr<'hir> {
        let Some((NodeKind::ForStatement, span, children)) = self.ast.get_node(node) else {
            unreachable!(
                "not a for stmt node or invalid for statement node: no such node index {:?}",
                node
            );
        };

        // The iterable is outside the element binding and loop-label scope.
        let iterable = self.lower_expr(ctx, children[2]);
        let iter = self.arena.alloc_expr(iterable);
        let scope = self.local_enter(RibKind::Block);
        let identity = self.next_hir_id();
        let label = if children[0] != 0 {
            let label = self.node_to_ident(children[0]);
            self.define_loop_label(label, children[0], identity);
            Some(label)
        } else {
            None
        };
        let (pattern, guard) = self.lower_arm_head(ctx, children[1]);
        let pat = self.arena.alloc_pattern(pattern);
        let body = self.lower_block(ctx, children[3]);
        let body = self.arena.alloc_block(body);
        self.local_exit(scope);
        Expr {
            hir_id: identity,
            kind: ExprKind::For {
                label,
                pat,
                guard,
                iter,
                body,
            },
            span,
        }
    }

    // Keep unary/binary mixtures on one postorder frontier. Returning through
    // lower_expr for unary operands would reintroduce recursive stack growth.
    fn lower_operator_expr(&mut self, ctx: ExprContext, node: NodeIndex) -> Expr<'hir> {
        enum Work {
            Operand(NodeIndex),
            Finish(BinOp, Span),
            Unary(UnOp, Span),
        }
        let mut pending = vec![Work::Operand(node)];
        let mut values = Vec::new();
        while let Some(work) = pending.pop() {
            match work {
                Work::Operand(node) => {
                    let (kind, span, children) =
                        self.ast.get_node(node).expect("operator operand AST node");
                    if let Some(op) = binary_operator(self.ast, node, kind) {
                        pending.push(Work::Finish(op, span));
                        pending.push(Work::Operand(children[1]));
                        pending.push(Work::Operand(children[0]));
                    } else if matches!(kind, NodeKind::Negative | NodeKind::BoolNot) {
                        let op = if kind == NodeKind::Negative {
                            UnOp::Neg
                        } else {
                            UnOp::Not
                        };
                        pending.push(Work::Unary(op, span));
                        pending.push(Work::Operand(children[0]));
                    } else {
                        values.push(self.lower_non_operator_expr(ctx, node));
                    }
                }
                Work::Unary(op, span) => {
                    let value = values.pop().expect("lowered unary operand");
                    let value = self.arena.alloc_expr(value);
                    values.push(Expr {
                        hir_id: self.next_hir_id(),
                        kind: ExprKind::Unary(op, value),
                        span,
                    });
                }
                Work::Finish(op, span) => {
                    let rhs = values.pop().expect("lowered right operand");
                    let lhs = values.pop().expect("lowered left operand");
                    // Allocate the parent only after both operands. This keeps
                    // binding/owner identities and lexical lookup order equal
                    // to ordinary left-to-right recursive lowering.
                    let lhs_ref = self.arena.alloc_expr(lhs);
                    let rhs_ref = self.arena.alloc_expr(rhs);
                    values.push(Expr {
                        hir_id: self.next_hir_id(),
                        kind: ExprKind::Binary(op, lhs_ref, rhs_ref),
                        span,
                    });
                }
            }
        }
        values.pop().expect("lowered operator expression")
    }

    #[inline(never)]
    fn capture_lexical_call_locals(&mut self, call_hir_id: hir::HirId) {
        if self.resolver.ribs().is_empty() {
            return;
        }
        if self.call_locals_dirty {
            let mut locals = std::collections::BTreeMap::new();
            for rib in self.resolver.ribs().inner_to_outer() {
                for (name, binding) in &rib.bindings {
                    let key = name.as_str();
                    if locals.contains_key(key) {
                        continue;
                    }
                    let target = match binding.kind {
                        BindingKind::Local(ast_ref) | BindingKind::FnParam(ast_ref) => {
                            self.lookup_hir_id(ast_ref)
                        }
                        BindingKind::ExpandedLocal(site, idx) => {
                            self.expanded_locals.get(&(site, idx)).copied()
                        }
                        _ => None,
                    };
                    if let Some(hir_id) = target {
                        locals.insert(key.to_owned(), hir_id);
                    }
                }
            }
            self.cached_call_locals = locals;
            self.call_locals_dirty = false;
        }
        if !self.cached_call_locals.is_empty() {
            self.package
                .lexical_call_locals
                .insert(call_hir_id, self.cached_call_locals.clone());
        }
    }

    #[inline(never)]
    fn lower_application_expr(
        &mut self,
        ctx: ExprContext,
        callee_node: NodeIndex,
        args_multi: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        if let Some((NodeKind::TakeView, _, view_children)) = self.ast.get_node(callee_node)
            && self.node_to_symbol(view_children[1]).as_str() == "refcell"
        {
            let target = self.lower_expr(ctx, view_children[0]);
            let target_ref = self.arena.alloc_expr(target);
            let args = self.lower_args(ctx, args_multi);
            let range = match args {
                [] => None,
                [hir::common::Arg::Positional(expr)] => Some(*expr),
                _ => {
                    self.emit_malformed(
                        "`'refcell(...)` expects at most one positional index or range argument",
                        span,
                    );
                    None
                }
            };
            return Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::TakeRefCell {
                    target: target_ref,
                    range,
                },
                span,
            };
        }
        let callee = self.lower_expr(ctx, callee_node);
        let callee_ref = self.arena.alloc_expr(callee);
        let args = self.lower_args(ctx, args_multi);
        let hir_id = self.next_hir_id();
        self.capture_lexical_call_locals(hir_id);
        Expr {
            hir_id,
            kind: ExprKind::Application(callee_ref, args),
            span,
        }
    }

    fn lower_index_expr(
        &mut self,
        ctx: ExprContext,
        base_node: NodeIndex,
        index_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let base = self.lower_expr(ctx, base_node);
        let base_ref = self.arena.alloc_expr(base);
        let args: &'hir [Arg<'hir>] = self.lower_args(ctx, index_node);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Index(base_ref, args),
            span,
        }
    }

    fn lower_tuple_expr(
        &mut self,
        ctx: ExprContext,
        elems_multi: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let elem_nodes = self.ast.get_multi_child_slice(elems_multi).unwrap_or(&[]);
        let elems: Vec<_> = elem_nodes
            .iter()
            .map(|&n| self.lower_expr(ctx, n))
            .collect();
        let elems_slice = self.arena.alloc_expr_slice(elems);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Tuple(elems_slice),
            span,
        }
    }

    fn lower_list_expr(
        &mut self,
        ctx: ExprContext,
        elems_multi: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let elem_nodes = self.ast.get_multi_child_slice(elems_multi).unwrap_or(&[]);
        let elems: Vec<_> = elem_nodes
            .iter()
            .map(|&n| self.lower_expr(ctx, n))
            .collect();
        let elems_slice = self.arena.alloc_expr_slice(elems);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::List(elems_slice),
            span,
        }
    }

    fn resolve_meta_ast_fn(&mut self, name: &str, span: Span) -> Result<hir::common::DefId, ()> {
        let segments = [
            Symbol::intern("meta"),
            Symbol::intern("ast"),
            Symbol::intern(name),
        ];
        match self
            .resolver
            .resolve_root_path(&segments, self.file_scope, span)
        {
            Ok(resolve::Resolution {
                kind: BindingKind::Definition(def_id, _),
            }) => Ok(def_id),
            Ok(_) => {
                self.emit_malformed(
                    &format!("`meta.ast.{name}` is not a callable definition"),
                    span,
                );
                Err(())
            }
            Err(_) => {
                self.emit_malformed(
                    "token buffer literal `{{ ... }}` requires the `meta` package (pass `--sysroot`)",
                    span,
                );
                Err(())
            }
        }
    }

    fn make_resolved_def_expr(
        &mut self,
        name: &str,
        def_id: hir::common::DefId,
        span: Span,
    ) -> Expr<'hir> {
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::ResolvedDef {
                name: Symbol::intern(name),
                has_clause_param: false,
                def_id,
            },
            span,
        }
    }

    fn make_call_expr(
        &mut self,
        fn_name: &str,
        def_id: hir::common::DefId,
        args: Vec<Expr<'hir>>,
        span: Span,
    ) -> Expr<'hir> {
        let callee = self.make_resolved_def_expr(fn_name, def_id, span);
        let callee_ref = self.arena.alloc_expr(callee);
        let arg_items: Vec<Arg<'hir>> = args
            .into_iter()
            .map(|expr| Arg::Positional(self.arena.alloc_expr(expr)))
            .collect();
        let arg_slice = self.arena.alloc_arg_slice(arg_items);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Application(callee_ref, arg_slice),
            span,
        }
    }

    fn lower_token_buffer(
        &mut self,
        ctx: ExprContext,
        parts_multi: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let Ok(empty_buffer_def) = self.resolve_meta_ast_fn("empty_buffer", span) else {
            return self.make_invalid_expr(span);
        };
        let Ok(token_literal_def) = self.resolve_meta_ast_fn("token_literal", span) else {
            return self.make_invalid_expr(span);
        };
        let Ok(buffer_from_tokens_def) = self.resolve_meta_ast_fn("buffer_from_tokens", span)
        else {
            return self.make_invalid_expr(span);
        };
        let Ok(concat_buffers_def) = self.resolve_meta_ast_fn("concat_buffers", span) else {
            return self.make_invalid_expr(span);
        };
        let Ok(into_tokens_def) = self.resolve_meta_ast_fn("into_tokens", span) else {
            return self.make_invalid_expr(span);
        };
        let Ok(into_tokens_with_spacing_def) =
            self.resolve_meta_ast_fn("into_tokens_with_spacing", span)
        else {
            return self.make_invalid_expr(span);
        };

        let parts = self
            .ast
            .get_multi_child_slice(parts_multi)
            .unwrap_or(&[])
            .to_vec();
        if parts.is_empty() {
            return self.make_call_expr("empty_buffer", empty_buffer_def, Vec::new(), span);
        }

        let source_file = self.source_map.lookup_source_file(span.lo());
        let file_name = match &source_file.name {
            rustc_span::FileName::Real(real) => real
                .local_path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| format!("{:?}", real)),
            other => format!("{other:?}"),
        };
        let file_base = source_file.start_pos.0;
        let file_src = source_file.src.as_deref().map(String::as_str).unwrap_or("");

        let gap_between = |lo: u32, hi: u32| -> &str {
            let start = lo.saturating_sub(file_base) as usize;
            let end = hi.saturating_sub(file_base) as usize;
            file_src.get(start..end).unwrap_or("")
        };

        let classify_token_kind =
            |snippet: &str, lead_ws: bool, trail_ws: bool| -> lex::TokenKind {
                let mut probe = String::with_capacity(snippet.len() + 2);
                if lead_ws {
                    probe.push(' ');
                }
                probe.push_str(snippet);
                if trail_ws {
                    probe.push(' ');
                }
                let (lexed, _, _) = lex::lex(&probe, rustc_span::BytePos(0));
                lexed
                    .into_iter()
                    .find(|tok| {
                        !matches!(
                            tok.kind,
                            lex::TokenKind::Sof | lex::TokenKind::Eof | lex::TokenKind::Comment
                        )
                    })
                    .map(|tok| tok.kind)
                    .unwrap_or(lex::TokenKind::Invalid)
            };

        let spacing_symbol = |gap: &str| -> &'static str {
            if gap.is_empty() {
                "joint"
            } else if gap.contains('\n') {
                "newline"
            } else {
                "alone"
            }
        };

        let mut segments: Vec<Expr<'hir>> = Vec::new();
        let mut static_tokens: Vec<Expr<'hir>> = Vec::new();

        for (idx, &part) in parts.iter().enumerate() {
            let Some((part_kind, part_span, part_children)) = self.ast.get_node(part) else {
                return self.make_invalid_expr(span);
            };
            let prev_hi = if idx == 0 {
                span.lo().0.saturating_add(2)
            } else {
                self.ast
                    .get_span(parts[idx - 1])
                    .map_or(span.lo().0, |s| s.hi().0)
            };
            let next_lo = if idx + 1 < parts.len() {
                self.ast
                    .get_span(parts[idx + 1])
                    .map_or(span.hi().0.saturating_sub(2), |s| s.lo().0)
            } else {
                span.hi().0.saturating_sub(2)
            };
            let lead_gap = gap_between(prev_hi, part_span.lo().0);
            let trail_gap = gap_between(part_span.hi().0, next_lo);
            let trail_spacing = if idx + 1 < parts.len() {
                spacing_symbol(trail_gap)
            } else {
                "alone"
            };

            let rel_start = part_span.lo().0.saturating_sub(file_base);
            let rel_end = part_span.hi().0.saturating_sub(file_base);

            match part_kind {
                NodeKind::TokenBufferToken => {
                    let snippet = file_src
                        .get(rel_start as usize..rel_end as usize)
                        .unwrap_or("")
                        .to_string();
                    let tok_kind =
                        classify_token_kind(&snippet, !lead_gap.is_empty(), !trail_gap.is_empty());
                    let args = vec![
                        self.make_lit_expr(
                            LitKind::Symbol(Symbol::intern(tok_kind.symbol_name())),
                            part_span,
                        ),
                        self.make_lit_expr(LitKind::String(snippet), part_span),
                        self.make_lit_expr(
                            LitKind::Symbol(Symbol::intern(trail_spacing)),
                            part_span,
                        ),
                        self.make_lit_expr(LitKind::String(file_name.clone()), part_span),
                        self.make_lit_expr(LitKind::Integer(rel_start.to_string()), part_span),
                        self.make_lit_expr(LitKind::Integer(rel_end.to_string()), part_span),
                    ];
                    static_tokens.push(self.make_call_expr(
                        "token_literal",
                        token_literal_def,
                        args,
                        part_span,
                    ));
                }
                NodeKind::TokenBufferDollar => {
                    let args = vec![
                        self.make_lit_expr(
                            LitKind::Symbol(Symbol::intern(lex::TokenKind::Dollar.symbol_name())),
                            part_span,
                        ),
                        self.make_lit_expr(LitKind::String("$".to_string()), part_span),
                        self.make_lit_expr(
                            LitKind::Symbol(Symbol::intern(trail_spacing)),
                            part_span,
                        ),
                        self.make_lit_expr(LitKind::String(file_name.clone()), part_span),
                        self.make_lit_expr(LitKind::Integer(rel_start.to_string()), part_span),
                        self.make_lit_expr(LitKind::Integer(rel_end.to_string()), part_span),
                    ];
                    static_tokens.push(self.make_call_expr(
                        "token_literal",
                        token_literal_def,
                        args,
                        part_span,
                    ));
                }
                NodeKind::TokenBufferInterp => {
                    if !static_tokens.is_empty() {
                        let batch = std::mem::take(&mut static_tokens);
                        let list_expr = Expr {
                            hir_id: self.next_hir_id(),
                            kind: ExprKind::List(self.arena.alloc_expr_slice(batch)),
                            span,
                        };
                        segments.push(self.make_call_expr(
                            "buffer_from_tokens",
                            buffer_from_tokens_def,
                            vec![list_expr],
                            span,
                        ));
                    }
                    let inner_node = part_children.first().copied().unwrap_or(0);
                    let lowered_inner = if inner_node == 0 {
                        self.make_invalid_expr(part_span)
                    } else {
                        self.lower_expr(ctx, inner_node)
                    };
                    if idx + 1 < parts.len() {
                        let spacing_arg = self.make_lit_expr(
                            LitKind::Symbol(Symbol::intern(trail_spacing)),
                            part_span,
                        );
                        segments.push(self.make_call_expr(
                            "into_tokens_with_spacing",
                            into_tokens_with_spacing_def,
                            vec![lowered_inner, spacing_arg],
                            part_span,
                        ));
                    } else {
                        segments.push(self.make_call_expr(
                            "into_tokens",
                            into_tokens_def,
                            vec![lowered_inner],
                            part_span,
                        ));
                    }
                }
                other => {
                    self.emit_malformed(
                        &format!("unexpected node `{other:?}` in token buffer"),
                        part_span,
                    );
                    return self.make_invalid_expr(span);
                }
            }
        }

        if !static_tokens.is_empty() {
            let list_expr = Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::List(self.arena.alloc_expr_slice(static_tokens)),
                span,
            };
            segments.push(self.make_call_expr(
                "buffer_from_tokens",
                buffer_from_tokens_def,
                vec![list_expr],
                span,
            ));
        }

        if segments.len() == 1 {
            segments.pop().unwrap()
        } else {
            let list_expr = Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::List(self.arena.alloc_expr_slice(segments)),
                span,
            };
            self.make_call_expr("concat_buffers", concat_buffers_def, vec![list_expr], span)
        }
    }

    fn lower_if_stmt(
        &mut self,
        ctx: ExprContext,
        cond_node: NodeIndex,
        then_node: NodeIndex,
        else_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let cond = self.lower_expr(ctx, cond_node);
        let cond_ref = self.arena.alloc_expr(cond);
        let then_block = self.lower_block(ctx, then_node);
        let then_ref = self.arena.alloc_block(then_block);
        let else_expr = if else_node != 0 {
            let e = self.lower_expr(ctx, else_node);
            Some(self.arena.alloc_expr(e) as &_)
        } else {
            None
        };
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::If(cond_ref, then_ref, else_expr),
            span,
        }
    }

    fn lower_post_match_expr(
        &mut self,
        ctx: ExprContext,
        scrutinee_node: NodeIndex,
        arms_multi: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let scrutinee = self.lower_expr(ctx, scrutinee_node);
        let scrutinee_ref = self.arena.alloc_expr(scrutinee);
        let arm_nodes = self.ast.get_multi_child_slice(arms_multi).unwrap_or(&[]);
        let arms: Vec<_> = arm_nodes
            .iter()
            .map(|&n| self.lower_match_arm(ctx, n))
            .collect();
        let arms_slice = self.arena.alloc_arm_slice(arms);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Match(scrutinee_ref, arms_slice),
            span,
        }
    }

    fn lower_assign_expr(
        &mut self,
        ctx: ExprContext,
        lhs_node: NodeIndex,
        rhs_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let lhs = self.lower_expr(ExprContext::Location, lhs_node);
        let rhs = self.lower_expr(ctx, rhs_node);
        let lhs_ref = self.arena.alloc_expr(lhs);
        let rhs_ref = self.arena.alloc_expr(rhs);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Assign(lhs_ref, rhs_ref),
            span,
        }
    }

    fn lower_assign_op_expr(
        &mut self,
        ctx: ExprContext,
        kind: NodeKind,
        lhs_node: NodeIndex,
        rhs_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let op = match kind {
            NodeKind::AddAssign => BinOp::Add(ast::OpPostfix::EMPTY),
            NodeKind::SubAssign => BinOp::Sub(ast::OpPostfix::EMPTY),
            NodeKind::MulAssign => BinOp::Mul(ast::OpPostfix::EMPTY),
            NodeKind::DivAssign => BinOp::Div(ast::OpPostfix::EMPTY),
            NodeKind::RemAssign => BinOp::Rem(ast::OpPostfix::EMPTY),
            _ => unreachable!(),
        };
        let lhs = self.lower_expr(ExprContext::Location, lhs_node);
        let rhs = self.lower_expr(ctx, rhs_node);
        let lhs_ref = self.arena.alloc_expr(lhs);
        let rhs_ref = self.arena.alloc_expr(rhs);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::AssignOp(op, lhs_ref, rhs_ref),
            span,
        }
    }

    fn lower_return_stmt(
        &mut self,
        ctx: ExprContext,
        val_node: NodeIndex,
        guard_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let val = if val_node != 0 {
            let e = self.lower_expr(ctx, val_node);
            Some(self.arena.alloc_expr(e) as &_)
        } else {
            None
        };
        let return_expr = Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Return(val),
            span,
        };
        // while guard: `return val while guard`  →  `if guard { return val }`
        if guard_node != 0 {
            self.wrap_with_guard(ctx, guard_node, return_expr, span)
        } else {
            return_expr
        }
    }

    fn lower_resume_stmt(
        &mut self,
        ctx: ExprContext,
        val_node: NodeIndex,
        guard_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let val = if val_node != 0 {
            let e = self.lower_expr(ctx, val_node);
            Some(self.arena.alloc_expr(e) as &_)
        } else {
            None
        };
        let resume_expr = Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Resume(val),
            span,
        };
        if guard_node != 0 {
            self.wrap_with_guard(ctx, guard_node, resume_expr, span)
        } else {
            resume_expr
        }
    }

    fn lower_break_stmt(
        &mut self,
        ctx: ExprContext,
        label_node: NodeIndex,
        guard_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let kind = if label_node != 0 {
            let label = self.node_to_ident(label_node);
            match self.resolve(label) {
                Ok(resolution) => match resolution.kind {
                    BindingKind::LoopLabel(reference) => {
                        let Some(target) = self.lookup_hir_id(reference) else {
                            self.emit_malformed("loop label has no HIR target", span);
                            return self.make_invalid_expr(span);
                        };
                        ExprKind::BreakTo(target)
                    }
                    _ => {
                        self.emit_malformed("selected binding is not a loop label", span);
                        return self.make_invalid_expr(span);
                    }
                },
                Err(error) => {
                    self.emit_resolve_error(error);
                    return self.make_invalid_expr(span);
                }
            }
        } else {
            ExprKind::Break(Ident::new(Symbol::invalid(), span))
        };
        let break_expr = Expr {
            hir_id: self.next_hir_id(),
            kind,
            span,
        };
        // while guard: `break :l while guard`  →  `if guard { break :l }`
        if guard_node != 0 {
            self.wrap_with_guard(ctx, guard_node, break_expr, span)
        } else {
            break_expr
        }
    }

    fn lower_continue_stmt(
        &mut self,
        ctx: ExprContext,
        label_node: NodeIndex,
        guard_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let kind = if label_node != 0 {
            let label = self.node_to_ident(label_node);
            match self.resolve(label) {
                Ok(resolution) => match resolution.kind {
                    BindingKind::LoopLabel(reference) => {
                        let Some(target) = self.lookup_hir_id(reference) else {
                            self.emit_malformed("loop label has no HIR target", span);
                            return self.make_invalid_expr(span);
                        };
                        ExprKind::ContinueTo(target)
                    }
                    _ => {
                        self.emit_malformed("selected binding is not a loop label", span);
                        return self.make_invalid_expr(span);
                    }
                },
                Err(error) => {
                    self.emit_resolve_error(error);
                    return self.make_invalid_expr(span);
                }
            }
        } else {
            ExprKind::Continue(Ident::new(Symbol::invalid(), span))
        };
        let cont_expr = Expr {
            hir_id: self.next_hir_id(),
            kind,
            span,
        };
        // while guard: `continue :l while guard`  →  `if guard { continue :l }`
        if guard_node != 0 {
            self.wrap_with_guard(ctx, guard_node, cont_expr, span)
        } else {
            cont_expr
        }
    }

    fn lower_post_lambda_expr(
        &mut self,
        ctx: ExprContext,
        callee_node: NodeIndex,
        lambda_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let callee = self.lower_expr(ctx, callee_node);
        let lambda = if self
            .ast
            .get_node(lambda_node)
            .is_some_and(|(kind, _, _)| kind == NodeKind::Lambda)
        {
            self.lower_expr(ctx, lambda_node)
        } else {
            let rib = self.local_enter(RibKind::Lambda);
            let body_expr = self.lower_expr(ctx, lambda_node);
            let body = Body {
                params: &[],
                value: self.arena.alloc_expr(body_expr),
            };
            let id = self.next_hir_id();
            let body_id = self.alloc_body(id, body);
            self.local_exit(rib);
            Expr {
                hir_id: id,
                kind: ExprKind::PostLambdaBody(body_id),
                span,
            }
        };
        let lambda_ref = self.arena.alloc_expr(lambda);
        let (callee_ref, mut args, extended) = match callee.kind {
            ExprKind::Application(head, args) => (head, args.to_vec(), false),
            ExprKind::ExtendedApplication(head, args) => (head, args.to_vec(), true),
            _ => (self.arena.alloc_expr(callee) as &_, Vec::new(), false),
        };
        args.push(Arg::PostLambda(lambda_ref));
        let args_slice = self.arena.alloc_arg_slice(args);
        Expr {
            hir_id: self.next_hir_id(),
            kind: if extended {
                ExprKind::ExtendedApplication(callee_ref, args_slice)
            } else {
                ExprKind::Application(callee_ref, args_slice)
            },
            span,
        }
    }

    fn lower_arrow_type_expr(
        &mut self,
        input_node: NodeIndex,
        output_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        // The input telescope owns names used by later inputs and the result.
        // Nested result callables introduce their own scope without hiding
        // differently named outer inputs.
        let rib = self.local_enter(RibKind::Block);
        let input = if self.ast.get_node_kind(input_node) == Some(NodeKind::FnType) {
            self.lower_fn_type_telescope(input_node, self.ast.get_span(input_node).unwrap_or(span))
        } else {
            self.lower_expr(ExprContext::Type, input_node)
        };
        let output = self.lower_expr(ExprContext::Type, output_node);
        self.local_exit(rib);
        let input_ref = self.arena.alloc_expr(input);
        let output_ref = self.arena.alloc_expr(output);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::TyFnArrow(input_ref, output_ref),
            span,
        }
    }

    fn lower_bool_matches_expr(
        &mut self,
        ctx: ExprContext,
        scrutinee_node: NodeIndex,
        pat_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let scrutinee = self.lower_expr(ctx, scrutinee_node);
        let scrutinee_ref = self.arena.alloc_expr(scrutinee);
        let scope = self.local_enter(RibKind::MatchBody);
        let (pat, guard) = self.lower_arm_head(ctx, pat_node);

        let true_expr = self.make_lit_expr(LitKind::Bool(true), span);
        let true_ref = self.arena.alloc_expr(true_expr);
        let arm_true = PatternArm {
            guard,
            hir_id: self.next_hir_id(),
            pat,
            body: true_ref,
            span,
        };

        self.local_exit(scope);
        let false_expr = self.make_lit_expr(LitKind::Bool(false), span);
        let false_ref = self.arena.alloc_expr(false_expr);
        let wild_pat = self.make_wild_pattern(span);
        let arm_false = PatternArm {
            guard: None,
            hir_id: self.next_hir_id(),
            pat: wild_pat,
            body: false_ref,
            span,
        };

        let arms_slice = self.arena.alloc_arm_slice([arm_true, arm_false]);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Match(scrutinee_ref, arms_slice),
            span,
        }
    }

    fn lower_if_is_match_expr(
        &mut self,
        ctx: ExprContext,
        scrutinee_node: NodeIndex,
        pat_node: NodeIndex,
        then_node: NodeIndex,
        else_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let scrutinee = self.lower_expr(ctx, scrutinee_node);
        let scrutinee_ref = self.arena.alloc_expr(scrutinee);
        let scope = self.local_enter(RibKind::MatchBody);
        let (pat, guard) = self.lower_arm_head(ctx, pat_node);

        let then_expr = self.lower_expr(ctx, then_node);
        let then_ref = self.arena.alloc_expr(then_expr);
        let arm_then = PatternArm {
            guard,
            hir_id: self.next_hir_id(),
            pat,
            body: then_ref,
            span,
        };

        self.local_exit(scope);
        let else_expr = if else_node != 0 {
            self.lower_expr(ctx, else_node)
        } else {
            Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::Unit,
                span,
            }
        };
        let else_ref = self.arena.alloc_expr(else_expr);
        let wild_pat = self.make_wild_pattern(span);
        let arm_else = PatternArm {
            guard: None,
            hir_id: self.next_hir_id(),
            pat: wild_pat,
            body: else_ref,
            span,
        };

        let arms_slice = self.arena.alloc_arm_slice([arm_then, arm_else]);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Match(scrutinee_ref, arms_slice),
            span,
        }
    }

    fn lower_when_stmt(
        &mut self,
        ctx: ExprContext,
        arms_multi: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let arm_nodes = self.ast.get_multi_child_slice(arms_multi).unwrap_or(&[]);
        let cond_arms: Vec<CondictionArm<'hir>> = arm_nodes
            .iter()
            .map(|&n| {
                let arm_span = self.ast.get_span(n).unwrap_or(span);
                let ac = self.ast.get_children(n);
                if ac.len() >= 2 {
                    let cond_ref = if ac[0] == 0 {
                        None
                    } else {
                        let cond = self.lower_expr(ctx, ac[0]);
                        Some(self.arena.alloc_expr(cond) as &Expr<'hir>)
                    };
                    // An arm accepts a statement as well as an expression.
                    // Give even an unbraced declaration its own lexical block;
                    // this also carries binding cleanup into executable NIR.
                    let body_block = if matches!(
                        self.ast.get_node_kind(ac[1]),
                        Some(NodeKind::LetDecl | NodeKind::VarDecl | NodeKind::ConstDecl)
                    ) {
                        self.lower_stmts_to_block(ctx, &[ac[1]], arm_span)
                    } else {
                        let rib = self.local_enter(RibKind::Block);
                        let value = self.lower_expr(ctx, ac[1]);
                        let value = self.arena.alloc_expr(value);
                        self.local_exit(rib);
                        Block {
                            hir_id: self.next_hir_id(),
                            stmts: &[],
                            expr: Some(value),
                            span: arm_span,
                        }
                    };
                    let body_block = self.arena.alloc_block(body_block);
                    let body = Expr {
                        hir_id: self.next_hir_id(),
                        kind: ExprKind::Block(body_block),
                        span: arm_span,
                    };
                    let body_ref = self.arena.alloc_expr(body);
                    CondictionArm {
                        hir_id: self.next_hir_id(),
                        cond: cond_ref,
                        body: body_ref,
                        span: arm_span,
                    }
                } else {
                    let inv1 = self.make_invalid_expr(arm_span);
                    let inv2 = self.make_invalid_expr(arm_span);
                    let r1 = self.arena.alloc_expr(inv1);
                    let r2 = self.arena.alloc_expr(inv2);
                    CondictionArm {
                        hir_id: self.next_hir_id(),
                        cond: Some(r1),
                        body: r2,
                        span: arm_span,
                    }
                }
            })
            .collect();
        let arms_slice = self.arena.alloc_cond_arm_slice(cond_arms);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::When(arms_slice),
            span,
        }
    }

    fn lower_while_stmt(
        &mut self,
        ctx: ExprContext,
        label_node: NodeIndex,
        cond_node: NodeIndex,
        body_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let scope = self.local_enter(RibKind::Block);
        let loop_id = self.next_hir_id();
        if label_node != 0 {
            let label = self.node_to_ident(label_node);
            self.define_loop_label(label, label_node, loop_id);
        }

        // if not cond { break :label }
        let cond = self.lower_expr(ctx, cond_node);
        let cond_ref = self.arena.alloc_expr(cond);
        let not_cond = Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Unary(UnOp::Not, cond_ref),
            span,
        };
        let not_cond_ref = self.arena.alloc_expr(not_cond);
        let break_expr = Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::BreakTo(loop_id),
            span,
        };
        let break_ref = self.arena.alloc_expr(break_expr);
        let guard_then = Block {
            hir_id: self.next_hir_id(),
            stmts: &[],
            expr: Some(break_ref),
            span,
        };
        let guard_then_ref = self.arena.alloc_block(guard_then);
        let guard_if = Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::If(not_cond_ref, guard_then_ref, None),
            span,
        };
        let guard_if_ref = self.arena.alloc_expr(guard_if);
        let guard_semi = Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Semi(guard_if_ref),
            span,
        };

        // body
        let body_block = self.lower_block(ctx, body_node);
        let body_block_ref = self.arena.alloc_block(body_block);
        let body_expr = Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Block(body_block_ref),
            span,
        };
        let body_expr_ref = self.arena.alloc_expr(body_expr);

        let loop_stmts = self.arena.alloc_expr_slice([guard_semi]);
        let loop_block = Block {
            hir_id: self.next_hir_id(),
            stmts: loop_stmts,
            expr: Some(body_expr_ref),
            span,
        };
        let loop_block_ref = self.arena.alloc_block(loop_block);
        self.local_exit(scope);
        Expr {
            hir_id: loop_id,
            kind: ExprKind::Loop(loop_block_ref),
            span,
        }
    }

    fn lower_while_is_match_expr(
        &mut self,
        ctx: ExprContext,
        label_node: NodeIndex,
        scrutinee_node: NodeIndex,
        pat_node: NodeIndex,
        body_node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let scope = self.local_enter(RibKind::Block);
        let loop_id = self.next_hir_id();
        if label_node != 0 {
            self.define_loop_label(self.node_to_ident(label_node), label_node, loop_id);
        }

        let scrutinee = self.lower_expr(ctx, scrutinee_node);
        let scrutinee_ref = self.arena.alloc_expr(scrutinee);
        let arm_scope = self.local_enter(RibKind::MatchBody);
        let (pat, guard) = self.lower_arm_head(ctx, pat_node);

        let body_expr = self.lower_expr(ctx, body_node);
        let body_ref = self.arena.alloc_expr(body_expr);
        let arm_body = PatternArm {
            guard,
            hir_id: self.next_hir_id(),
            pat,
            body: body_ref,
            span,
        };

        self.local_exit(arm_scope);
        let break_expr = Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::BreakTo(loop_id),
            span,
        };
        let break_ref = self.arena.alloc_expr(break_expr);
        let wild_pat = self.make_wild_pattern(span);
        let arm_break = PatternArm {
            guard: None,
            hir_id: self.next_hir_id(),
            pat: wild_pat,
            body: break_ref,
            span,
        };

        let arms_slice = self.arena.alloc_arm_slice([arm_body, arm_break]);
        let match_expr = Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Match(scrutinee_ref, arms_slice),
            span,
        };
        let match_ref = self.arena.alloc_expr(match_expr);
        let loop_block = Block {
            hir_id: self.next_hir_id(),
            stmts: &[],
            expr: Some(match_ref),
            span,
        };
        let loop_block_ref = self.arena.alloc_block(loop_block);
        self.local_exit(scope);
        Expr {
            hir_id: loop_id,
            kind: ExprKind::Loop(loop_block_ref),
            span,
        }
    }

    fn lower_while_match_expr(
        &mut self,
        ctx: ExprContext,
        label_node: NodeIndex,
        scrutinee_node: NodeIndex,
        arms_multi: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let scope = self.local_enter(RibKind::Block);
        let loop_id = self.next_hir_id();
        if label_node != 0 {
            self.define_loop_label(self.node_to_ident(label_node), label_node, loop_id);
        }
        let scrutinee = self.lower_expr(ctx, scrutinee_node);
        let scrutinee_ref = self.arena.alloc_expr(scrutinee);
        let arm_nodes = self.ast.get_multi_child_slice(arms_multi).unwrap_or(&[]);
        let arms: Vec<_> = arm_nodes
            .iter()
            .map(|&n| self.lower_match_arm(ctx, n))
            .collect();
        let arms_slice = self.arena.alloc_arm_slice(arms);
        let match_expr = Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Match(scrutinee_ref, arms_slice),
            span,
        };
        let match_ref = self.arena.alloc_expr(match_expr);
        let loop_block = Block {
            hir_id: self.next_hir_id(),
            stmts: &[],
            expr: Some(match_ref),
            span,
        };
        let loop_block_ref = self.arena.alloc_block(loop_block);
        self.local_exit(scope);
        Expr {
            hir_id: loop_id,
            kind: ExprKind::Loop(loop_block_ref),
            span,
        }
    }

    fn lower_let_decl(&mut self, ctx: ExprContext, node: NodeIndex) -> LetDecl<'hir> {
        let Some((
            kind @ (NodeKind::LetDecl | NodeKind::VarDecl | NodeKind::ConstDecl),
            span,
            children,
        )) = self.ast.get_node(node)
        else {
            unreachable!(
                "not a let declaration node or invalid let/const declaration node: no such node index {:?}",
                node
            );
        };

        let ty = if children[1] != 0 {
            let ty_expr = self.lower_expr(ExprContext::Type, children[1]);
            Some(self.arena.alloc_expr(ty_expr) as &_)
        } else {
            None
        };

        let code_scope = if let Some(Expr {
            kind:
                ExprKind::ContextualExprType(bindings, _)
                | ExprKind::UnsafeContextualExprType(bindings, _),
            ..
        }) = ty
        {
            let scope = self.local_enter(resolve::RibKind::MatchBody);
            let type_children = self.ast.get_children(children[1]);
            for (binding, &node) in bindings.iter().zip(
                self.ast
                    .get_multi_child_slice(type_children[1])
                    .unwrap_or(&[]),
            ) {
                self.define_local(binding.name, node, binding.hir_id);
            }
            Some(scope)
        } else {
            None
        };
        let init: Option<&'hir Expr<'hir>> = if children[2] != 0 {
            let init_expr = self.lower_expr(ctx, children[2]);
            Some(self.arena.alloc_expr(init_expr) as &_)
        } else {
            None
        };

        if let Some(scope) = code_scope {
            self.local_exit(scope);
        }

        // Failure executes in the preceding scope, before success bindings exist.
        let otherwise = if let Some(&node) = children.get(3).filter(|&&node| node != 0) {
            let expr = self.lower_expr(ctx, node);
            Some(&*self.arena.alloc_expr(expr))
        } else {
            None
        };
        self.local_enter(RibKind::MatchBody);
        let (pattern, guard) = self.lower_arm_head(ctx, children[0]);
        // Code interfaces also describe generator-local let/var bindings.
        // Stage legality remains the elaborator's responsibility.
        {
            let outputs = match ty.map(|ty| &ty.kind) {
                Some(ExprKind::ContextualPatternType(_, entries)) => {
                    Some(entries.iter().map(|entry| entry.name).collect::<Vec<_>>())
                }
                _ => init.and_then(|value| self.pattern_expression_outputs(value)),
            };
            if let Some(outputs) = outputs {
                let mut target = &pattern;
                while let PatternKind::Binding(_, _, inner) = &target.kind {
                    self.pattern_code_outputs
                        .insert(target.hir_id, outputs.clone());
                    match inner {
                        Some(inner) => target = inner,
                        None => break,
                    }
                }
            }
        }
        LetDecl {
            mutable: kind == NodeKind::VarDecl,
            comptime: kind == NodeKind::ConstDecl,
            hir_id: self.next_hir_id(),
            pattern,
            guard,
            otherwise,
            ty,
            init,
            span,
        }
    }

    pub(crate) fn is_where_template_def(&self, def_id: hir::common::DefId) -> bool {
        self.resolver
            .find_scope_for_def(def_id)
            .and_then(|s| self.resolver.scope_tree().get(s))
            .is_some_and(|s| s.kind == resolve::scope::ScopeKind::WhereTemplate)
    }

    pub(crate) fn lower_args(
        &mut self,
        ctx: ExprContext,
        args_multi: NodeIndex,
    ) -> &'hir [Arg<'hir>] {
        let arg_nodes = self.ast.get_multi_child_slice(args_multi).unwrap_or(&[]);
        let args: Vec<Arg<'hir>> = arg_nodes.iter().map(|&n| self.lower_arg(ctx, n)).collect();
        self.arena.alloc_arg_slice(args)
    }

    fn lower_arg(&mut self, ctx: ExprContext, node: NodeIndex) -> Arg<'hir> {
        let Some((kind, _, children)) = self.ast.get_node(node) else {
            unreachable!("invalid argument node: no such node index {:?}", node);
        };

        match kind {
            NodeKind::ExpandArg => {
                let expr = self.lower_expr(ctx, children[0]);
                let expr_ref = self.arena.alloc_expr(expr);
                Arg::Expand(expr_ref)
            }
            NodeKind::OptionalArg => {
                let ident = self.node_to_ident(children[0]);
                let expr = self.lower_expr(ctx, children[1]);
                let expr_ref = self.arena.alloc_expr(expr);
                Arg::Named(ident, expr_ref)
            }
            // otherwise we just expect it to be a normal expression
            _ => {
                let expr = self.lower_expr(ctx, node);
                let expr_ref = self.arena.alloc_expr(expr);
                Arg::Positional(expr_ref)
            }
        }
    }

    fn lower_match_arm(&mut self, ctx: ExprContext, node: NodeIndex) -> PatternArm<'hir> {
        if let Some((NodeKind::Attribute | NodeKind::AttributeSetTrue, span, children)) =
            self.ast.get_node(node)
        {
            // Multi-entry parsing applies attributes to the whole arm. Keep the
            // pending semantic obligation instead of treating it as a CaseArm
            // and panicking or silently accepting an unimplemented attribute.
            self.package
                .pending_semantics
                .push((span, "case arm attribute".into()));
            return self.lower_match_arm(ctx, children[1]);
        }
        if let Some((NodeKind::ArmImport, span, children)) = self.ast.get_node(node) {
            let import_expr = self.lower_expr(ExprContext::Type, children[0]);
            let import_ref = self.arena.alloc_expr(import_expr);
            let hir_id = self.next_hir_id();
            self.package.match_arm_imports.insert(hir_id, import_ref);
            self.capture_lexical_call_locals(import_ref.hir_id);
            return PatternArm {
                hir_id,
                pat: Pattern {
                    hir_id: self.next_hir_id(),
                    kind: PatternKind::Wild,
                    span,
                },
                guard: None,
                body: self.arena.alloc_expr(Expr {
                    hir_id: self.next_hir_id(),
                    kind: ExprKind::Unit,
                    span,
                }),
                span,
            };
        }
        let Some((NodeKind::CaseArm | NodeKind::CatchArm, span, children)) =
            self.ast.get_node(node)
        else {
            unreachable!(
                "not a pattern case arm node or invalid pattern arm node: no such node index {:?}",
                node
            );
        };

        let scope = self.local_enter(RibKind::MatchBody);
        let (pat, guard) = self.lower_arm_head(ctx, children[0]);
        let body = self.lower_expr(ctx, children[1]);
        let body = self.arena.alloc_expr(body);
        self.local_exit(scope);
        PatternArm {
            hir_id: self.next_hir_id(),
            pat,
            guard,
            body,
            span,
        }
    }

    fn lower_arm_head(
        &mut self,
        ctx: ExprContext,
        node: NodeIndex,
    ) -> (hir::pattern::Pattern<'hir>, Option<&'hir Expr<'hir>>) {
        let mut pat_node = node;
        let guard_node = if self.ast.get_node_kind(pat_node) == Some(NodeKind::IfGuardPattern) {
            let parts = self.ast.get_children(pat_node);
            pat_node = parts[0];
            Some(parts[1])
        } else {
            None
        };
        let pat = self.lower_pattern(pat_node);
        self.bind_arm_pattern(pat_node, &pat);
        let guard = guard_node.map(|node| {
            let expr = self.lower_expr(ctx, node);
            &*self.arena.alloc_expr(expr)
        });
        (pat, guard)
    }

    pub(crate) fn bind_arm_pattern(&mut self, node: NodeIndex, pat: &hir::pattern::Pattern<'hir>) {
        self.bind_arm_pattern_inner(node, pat, &mut std::collections::HashMap::new());
    }

    fn bind_arm_pattern_inner(
        &mut self,
        node: NodeIndex,
        pat: &hir::pattern::Pattern<'hir>,
        seen: &mut std::collections::HashMap<Symbol, Span>,
    ) {
        use hir::pattern::PatternKind;
        let children = self.ast.get_children(node);
        match &pat.kind {
            PatternKind::CodeSplice(_, outputs) => {
                for (index, output) in outputs.iter().enumerate() {
                    if let Some(&first_span) = seen.get(&output.name.name) {
                        self.emit_duplicate_binding(
                            "pattern binding",
                            output.name.name.as_str(),
                            Some(first_span),
                            output.name.span,
                        );
                    } else {
                        seen.insert(output.name.name, output.name.span);
                    }
                    let site = self.ast_node_ref(node);
                    let index =
                        u32::try_from(index).expect("pattern output count exceeds AST capacity");
                    self.expanded_locals.insert((site, index), output.hir_id);
                    self.define_symbol(output.name, BindingKind::ExpandedLocal(site, index));
                }
            }
            PatternKind::BitVec { segments, .. } => {
                let nodes = self
                    .ast
                    .get_multi_child_slice(children[0])
                    .unwrap_or(&[])
                    .to_vec();
                for (node, segment) in nodes.into_iter().zip(segments) {
                    if let hir::pattern::BitSegment::Typed { pattern, .. } = segment {
                        self.bind_arm_pattern_inner(self.ast.get_children(node)[0], pattern, seen);
                    }
                }
            }
            PatternKind::Then(first, _, next) => {
                self.bind_arm_pattern_inner(children[0], first, seen);
                self.bind_arm_pattern_inner(children[2], next, seen);
            }
            PatternKind::Concat(lhs, rhs) => {
                self.bind_arm_pattern_inner(children[0], lhs, seen);
                self.bind_arm_pattern_inner(children[1], rhs, seen);
            }
            PatternKind::Guard(pattern, _)
            | PatternKind::Typed(pattern, _)
            | PatternKind::HandlerBind(pattern, _)
            | PatternKind::OptionSome(pattern)
            | PatternKind::ErrorOk(pattern)
            | PatternKind::ErrorErr(pattern)
            | PatternKind::Async(pattern)
            | PatternKind::Ref(pattern) => self.bind_arm_pattern_inner(children[0], pattern, seen),
            PatternKind::Binding(_, name, inner) => {
                if let Some(inner) = inner {
                    self.bind_arm_pattern_inner(children[0], inner, seen);
                }
                if let Some(&first_span) = seen.get(&name.name) {
                    self.emit_duplicate_binding(
                        "pattern binding",
                        name.name.as_str(),
                        Some(first_span),
                        pat.span,
                    );
                } else {
                    seen.insert(name.name, pat.span);
                }
                let binding_node = if inner.is_some() { children[1] } else { node };
                self.define_local(*name, binding_node, pat.hir_id);
            }
            PatternKind::Struct(_, fields, _) => {
                let nodes = self
                    .ast
                    .get_multi_child_slice(
                        children[if self.ast.get_node_kind(node) == Some(NodeKind::StructPattern) {
                            0
                        } else {
                            1
                        }],
                    )
                    .unwrap_or(&[])
                    .iter()
                    .copied()
                    .filter(|&node| {
                        self.ast.get_node_kind(node) != Some(NodeKind::StructRestPattern)
                    })
                    .collect::<Vec<_>>();
                for (node, field) in nodes.into_iter().zip(*fields) {
                    let node = if self.ast.get_node_kind(node) == Some(NodeKind::PropertyPattern) {
                        self.ast.get_children(node)[1]
                    } else {
                        node
                    };
                    self.bind_arm_pattern_inner(node, &field.pat, seen);
                }
            }
            PatternKind::NormalForm(_, arguments) => {
                let nodes = self
                    .ast
                    .get_multi_child_slice(children[1])
                    .unwrap_or(&[])
                    .to_vec();
                for (node, argument) in nodes.into_iter().zip(*arguments) {
                    let node = if argument.name.is_some() {
                        self.ast.get_children(node)[1]
                    } else {
                        node
                    };
                    self.bind_arm_pattern_inner(node, &argument.pattern, seen);
                }
            }
            PatternKind::List(fields, rest) => {
                let nodes = self
                    .ast
                    .get_multi_child_slice(children[0])
                    .unwrap_or(&[])
                    .to_vec();
                for (&node, field) in nodes.iter().zip(*fields) {
                    self.bind_arm_pattern_inner(node, field, seen);
                }
                if let (Some(rest), Some(node)) = (rest, nodes.last()) {
                    if self.ast.get_node_kind(*node) == Some(ast::NodeKind::ListRestPattern) {
                        self.bind_arm_pattern_inner(self.ast.get_children(*node)[0], rest, seen);
                    }
                }
            }
            PatternKind::Tuple(fields) | PatternKind::AppTuple(_, fields) => {
                let child = if matches!(pat.kind, PatternKind::Tuple(_)) {
                    0
                } else {
                    1
                };
                let nodes = self
                    .ast
                    .get_multi_child_slice(children[child])
                    .unwrap_or(&[])
                    .to_vec();
                for (node, field) in nodes.into_iter().zip(*fields) {
                    self.bind_arm_pattern_inner(node, field, seen);
                }
            }
            PatternKind::Or(alternatives) => {
                // Name lookup uses the first branch's exported identities.
                // Elaboration checks every branch and maps corresponding binders.
                if let Some(first) = alternatives.first() {
                    self.bind_arm_pattern_inner(children[0], first, seen);
                }
            }
            _ => {}
        }
    }

    fn lower_lambda_expr(&mut self, ctx: ExprContext, node: NodeIndex, span: Span) -> Expr<'hir> {
        // Lambda: a, b, N  (return_type, body, params)
        let Some((NodeKind::Lambda, _, children)) = self.ast.get_node(node) else {
            unreachable!(
                "not a lambda node or invalid lambda node: no such node index {:?}",
                node
            );
        };

        let return_type_node = children[0];
        let body_node = children[1];
        let params_multi = children[2];

        let param_nodes = self.ast.get_multi_child_slice(params_multi).unwrap_or(&[]);

        let rib = self.local_enter(RibKind::Lambda);
        let closure_params: Vec<ClosureParam<'hir>> = param_nodes
            .iter()
            .map(|&p| self.lower_closure_param(p))
            .collect();
        for (parameter, &node) in closure_params.iter().zip(param_nodes) {
            if let PatternKind::Binding(_, name, None) = parameter.pat.kind {
                self.define_local(name, node, parameter.hir_id);
            }
        }
        let params_slice = self.arena.alloc_closure_param_slice(closure_params);

        let ret_ty = if return_type_node != 0 {
            let ty = self.lower_expr(ExprContext::Type, return_type_node);
            Some(self.arena.alloc_expr(ty) as &_)
        } else {
            None
        };

        // Create a body for the closure
        let body_expr = self.lower_expr(ctx, body_node);
        let body_expr_ref = self.arena.alloc_expr(body_expr);
        let body = Body {
            params: &[],
            value: body_expr_ref,
        };
        let closure_hir_id = self.next_hir_id();
        let body_id = self.alloc_body(closure_hir_id, body);

        self.local_exit(rib);
        Expr {
            hir_id: closure_hir_id,
            kind: ExprKind::Closure(params_slice, ret_ty, body_id),
            span,
        }
    }

    fn lower_closure_param(&mut self, node: NodeIndex) -> ClosureParam<'hir> {
        let Some((kind, span, children)) = self.ast.get_node(node) else {
            unreachable!(
                "invalid closure parameter node: no such node index {:?}",
                node
            );
        };

        match kind {
            NodeKind::TypeBoundParam => {
                let pat = self.lower_pattern(children[0]);

                let ty = if children[1] != 0 {
                    let ty_expr = self.lower_expr(ExprContext::Type, children[1]);
                    Some(self.arena.alloc_expr(ty_expr) as &_)
                } else {
                    None
                };
                ClosureParam {
                    hir_id: self.next_hir_id(),
                    pat,
                    ty,
                    span,
                }
            }
            _ => {
                let pat = self.lower_pattern(node);
                ClosureParam {
                    hir_id: self.next_hir_id(),
                    pat,
                    ty: None,
                    span,
                }
            }
        }
    }

    fn lower_fn_type_expr(&mut self, node: NodeIndex, span: Span) -> Expr<'hir> {
        let rib = self.local_enter(RibKind::Block);
        let result = self.lower_fn_type_telescope(node, span);
        self.local_exit(rib);
        result
    }

    fn lower_for_type_expr(
        &mut self,
        body_node: NodeIndex,
        params_multi: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let rib = self.local_enter(RibKind::Block);
        let params_slice = self.lower_ty_params_slice(params_multi, span);
        let input = Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::TyNFFn(params_slice),
            span,
        };
        let output = self.lower_expr(ExprContext::Type, body_node);
        self.local_exit(rib);
        let input_ref = self.arena.alloc_expr(input);
        let output_ref = self.arena.alloc_expr(output);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::TyFnArrow(input_ref, output_ref),
            span,
        }
    }

    fn lower_ty_params_slice(
        &mut self,
        params_multi: NodeIndex,
        span: Span,
    ) -> &'hir [TyParam<'hir>] {
        let param_nodes = self.ast.get_multi_child_slice(params_multi).unwrap_or(&[]);

        // Result types are separate TyFnArrow nodes. Preserve each input's
        // staging modifier instead of lowering its wrapper as a Type expression.
        let mut names = std::collections::HashSet::new();
        let ty_params: Vec<TyParam<'hir>> = param_nodes
            .iter()
            .map(|&n| {
                let mut inner = n;
                let mut flags = 0;
                while let Some((kind, _, children)) = self.ast.get_node(inner) {
                    use hir::common::*;
                    let flag = match kind {
                        NodeKind::ComptimeParam => TPARAM_COMPTIME,
                        NodeKind::ImplicitParam => TPARAM_IMPLICIT,
                        NodeKind::QuoteParam => TPARAM_QUOTE,
                        NodeKind::ErrorParam => TPARAM_ERROR,
                        NodeKind::CatchParam => TPARAM_CATCH,
                        NodeKind::LambdaParam => TPARAM_LAMBDA,
                        NodeKind::AssocParam => TPARAM_ASSOC,
                        NodeKind::OptionalTypeParam => TPARAM_OPTIONAL,
                        _ => break,
                    };
                    flags |= flag;
                    inner = children[0];
                }
                let kind = match self.ast.get_node(inner) {
                    Some((
                        NodeKind::TypeBoundDeclClause | NodeKind::VarargDeclClause,
                        _,
                        children,
                    )) => {
                        let name = self.node_to_ident(children[0]);
                        let ty = self.lower_expr(ExprContext::Type, children[1]);
                        let ty = self.arena.alloc_expr(ty);
                        if self.ast.get_node_kind(inner) == Some(NodeKind::VarargDeclClause) {
                            TyParamKind::Varadic(name, ty)
                        } else {
                            TyParamKind::PositionalDependencyCatched(name, ty)
                        }
                    }
                    Some((NodeKind::ItselfParam, _, _)) => TyParamKind::Itself { is_ref: false },
                    Some((NodeKind::ItselfRefParam, _, _)) => TyParamKind::Itself { is_ref: true },
                    _ => {
                        let ty = self.lower_expr(ExprContext::Type, inner);
                        TyParamKind::Positional(self.arena.alloc_expr(ty))
                    }
                };
                let parameter_span = self.ast.get_span(n).unwrap_or(span);
                let mut parameter = TyParam::new(self.next_hir_id(), kind, parameter_span);
                parameter.flags = flags;
                if let TyParamKind::PositionalDependencyCatched(name, _)
                | TyParamKind::Varadic(name, _) = parameter.kind
                {
                    if !names.insert(name.name) {
                        self.emit_unsupported_node(
                            "duplicate function type parameter name",
                            name.span,
                        );
                    } else {
                        self.define_local(name, n, parameter.hir_id);
                    }
                }
                parameter
            })
            .collect();

        self.arena.alloc_ty_param_slice(ty_params)
    }

    fn lower_fn_type_telescope(&mut self, node: NodeIndex, span: Span) -> Expr<'hir> {
        // FnType: flags_u32, N (modifier_flags, parameter_types)
        let Some((NodeKind::FnType, _, children)) = self.ast.get_node(node) else {
            unreachable!(
                "not a function type node or invalid function type node: no such node index {:?}",
                node
            );
        };

        let flags = children[0]; // raw u32 bitmask
        let normal_form = flags & ast::FN_MOD_NORMAL_FORM != 0;
        let supported = if normal_form {
            ast::FN_MOD_NORMAL_FORM | ast::FN_MOD_PURE | ast::FN_MOD_COMPTIME
        } else {
            ast::FN_MOD_COMPTIME | ast::FN_MOD_UNSAFE | ast::FN_MOD_PURE | ast::FN_MOD_INLINE
        };
        if flags & !supported != 0 {
            self.package
                .pending_semantics
                .push((span, "function type modifiers".into()));
        }
        let params_slice = self.lower_ty_params_slice(children[1], span);
        Expr {
            hir_id: self.next_hir_id(),
            kind: if normal_form {
                ExprKind::TyNFFn(params_slice)
            } else if flags & !ast::FN_MOD_COMPTIME != 0 {
                ExprKind::TyModifiedFn(
                    hir::expr::FnTypeModifiers {
                        is_pure: flags & ast::FN_MOD_PURE != 0,
                        is_comptime: flags & ast::FN_MOD_COMPTIME != 0,
                        is_inline: flags & ast::FN_MOD_INLINE != 0,
                        is_unsafe: flags & ast::FN_MOD_UNSAFE != 0,
                        is_spec: flags & ast::FN_MOD_SPEC != 0,
                        is_verified: flags & ast::FN_MOD_VERIFIED != 0,
                    },
                    params_slice,
                )
            } else if flags & ast::FN_MOD_COMPTIME != 0 {
                ExprKind::TyComptimeFn(params_slice)
            } else {
                ExprKind::TyFn(params_slice)
            },
            span,
        }
    }

    fn lower_extend_args(&mut self, ctx: ExprContext, args_multi: NodeIndex) -> &'hir [Arg<'hir>] {
        let arg_nodes = self.ast.get_multi_child_slice(args_multi).unwrap_or(&[]);
        let args: Vec<Arg<'hir>> = arg_nodes
            .iter()
            .map(|&n| self.lower_extend_arg(ctx, n))
            .collect();
        self.arena.alloc_arg_slice(args)
    }

    // 类似div { element1, element2, style: "color: red" }，
    // 这样的extend application，property会采用Arg::Named来表达，而element则采用Arg::Positional
    fn lower_extend_arg(&mut self, ctx: ExprContext, node: NodeIndex) -> Arg<'hir> {
        let Some((kind, _, children)) = self.ast.get_node(node) else {
            unreachable!(
                "invalid extend argument node: no such node index {:?}",
                node
            );
        };

        match kind {
            NodeKind::ExpandArg => self.lower_arg(ctx, node),
            NodeKind::Property => {
                let ident = self.node_to_ident(children[0]);
                let expr = self.lower_expr(ctx, children[1]);
                let expr_ref = self.arena.alloc_expr(expr);
                Arg::Named(ident, expr_ref)
            }
            _ => {
                // If it's not a Property, just lower it as a normal expression.
                Arg::Positional(self.arena.alloc_expr(self.lower_expr(ctx, node)))
            }
        }
    }

    /// Create an `Invalid` expression node.
    pub(crate) fn make_invalid_expr(&mut self, span: Span) -> Expr<'hir> {
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Invalid,
            span,
        }
    }

    /// Create a literal expression.
    fn make_lit_expr(&mut self, kind: LitKind, span: Span) -> Expr<'hir> {
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::Lit(Lit { kind, span }),
            span,
        }
    }

    fn invalid_literal(&mut self, error: LiteralDecodeError, span: Span) -> Expr<'hir> {
        match error {
            LiteralDecodeError::Invalid(message) => self.emit_malformed(message, span),
            LiteralDecodeError::UnsupportedInterpolation => {
                self.emit_unsupported_node("string interpolation", span);
            }
        }
        self.make_invalid_expr(span)
    }

    fn lower_string_literal(
        &mut self,
        ctx: ExprContext,
        node: NodeIndex,
        span: Span,
    ) -> Expr<'hir> {
        let mut parts: Vec<Expr<'hir>> = Vec::new();

        let leaves: Vec<NodeIndex> = match self.ast.get_node_kind(node) {
            Some(NodeKind::Str | NodeKind::StringInterpolation) => vec![node],
            _ => {
                let children = self.ast.get_children(node);
                let Some(slice) = children
                    .first()
                    .and_then(|&index| self.ast.get_multi_child_slice(index))
                    .filter(|leaves| leaves.len() >= 2)
                else {
                    self.emit_malformed("string concatenation requires at least two leaves", span);
                    return self.make_invalid_expr(span);
                };
                slice.to_vec()
            }
        };

        let mut plain_acc = String::new();
        for leaf in leaves {
            let leaf_span = self.ast.get_span(leaf).unwrap_or(span);
            match self.ast.get_node_kind(leaf) {
                Some(NodeKind::Str) => {
                    match self
                        .with_source_text(leaf, |text| decode_quoted_literal(text, '"'))
                        .unwrap_or_else(|| decode_quoted_literal("", '"'))
                    {
                        Ok(decoded) => plain_acc.push_str(&decoded),
                        Err(error) => return self.invalid_literal(error, leaf_span),
                    }
                }
                Some(NodeKind::StringInterpolation) => {
                    let raw = self.source_text(leaf);
                    let interp_nodes: Vec<NodeIndex> = self
                        .ast
                        .get_children(leaf)
                        .first()
                        .and_then(|&idx| self.ast.get_multi_child_slice(idx))
                        .map(|s| s.to_vec())
                        .unwrap_or_default();
                    let Some(body) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
                        return self.invalid_literal(
                            LiteralDecodeError::Invalid(
                                "literal is missing its surrounding quotes",
                            ),
                            leaf_span,
                        );
                    };
                    let mut chars = body.chars().peekable();
                    let mut interp_idx = 0usize;
                    while let Some(ch) = chars.next() {
                        match ch {
                            '\\' => {
                                let escaped = match chars.next() {
                                    Some('\\') => '\\',
                                    Some('\'') => '\'',
                                    Some('"') => '"',
                                    Some('n') => '\n',
                                    Some('r') => '\r',
                                    Some('t') => '\t',
                                    Some('0') => '\0',
                                    Some('$') => '$',
                                    Some('x') => {
                                        if chars.next() != Some('{') {
                                            return self.invalid_literal(
                                                LiteralDecodeError::Invalid(
                                                    "Unicode escape must use \\x{...}",
                                                ),
                                                leaf_span,
                                            );
                                        }
                                        let mut scalar = 0u32;
                                        let mut digits = 0usize;
                                        loop {
                                            match chars.next() {
                                                Some('}') => break,
                                                Some(d) if d.is_ascii_hexdigit() => {
                                                    digits += 1;
                                                    if digits > 6 {
                                                        return self.invalid_literal(
                                                            LiteralDecodeError::Invalid(
                                                                "Unicode escape exceeds six hex digits",
                                                            ),
                                                            leaf_span,
                                                        );
                                                    }
                                                    scalar = scalar * 16 + d.to_digit(16).unwrap();
                                                }
                                                Some(_) => {
                                                    return self.invalid_literal(
                                                        LiteralDecodeError::Invalid(
                                                            "invalid Unicode escape digit",
                                                        ),
                                                        leaf_span,
                                                    );
                                                }
                                                None => {
                                                    return self.invalid_literal(
                                                        LiteralDecodeError::Invalid(
                                                            "unterminated Unicode escape",
                                                        ),
                                                        leaf_span,
                                                    );
                                                }
                                            }
                                        }
                                        if digits == 0 {
                                            return self.invalid_literal(
                                                LiteralDecodeError::Invalid(
                                                    "Unicode escape requires at least one hex digit",
                                                ),
                                                leaf_span,
                                            );
                                        }
                                        match char::from_u32(scalar) {
                                            Some(c) => c,
                                            None => {
                                                return self.invalid_literal(
                                                    LiteralDecodeError::Invalid(
                                                        "Unicode escape is not a Unicode scalar value",
                                                    ),
                                                    leaf_span,
                                                );
                                            }
                                        }
                                    }
                                    _ => {
                                        return self.invalid_literal(
                                            LiteralDecodeError::Invalid(
                                                "unsupported literal escape",
                                            ),
                                            leaf_span,
                                        );
                                    }
                                };
                                plain_acc.push(escaped);
                            }
                            '$' if chars.peek().is_some_and(|&c| begins_interpolation(c)) => {
                                if !plain_acc.is_empty() {
                                    let chunk = std::mem::take(&mut plain_acc);
                                    parts.push(
                                        self.make_lit_expr(LitKind::String(chunk), leaf_span),
                                    );
                                }
                                if chars.peek() == Some(&'{') {
                                    chars.next();
                                    let mut depth = 1usize;
                                    let mut in_str = false;
                                    while let Some(c) = chars.next() {
                                        if in_str {
                                            if c == '\\' {
                                                chars.next();
                                            } else if c == '"' {
                                                in_str = false;
                                            }
                                            continue;
                                        }
                                        match c {
                                            '"' => in_str = true,
                                            '{' => depth += 1,
                                            '}' => {
                                                depth -= 1;
                                                if depth == 0 {
                                                    break;
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                } else {
                                    while chars.peek().is_some_and(|&c| {
                                        c.is_alphanumeric()
                                            || c == '_'
                                            || begins_interpolation(c) && c != '{'
                                    }) {
                                        chars.next();
                                    }
                                }
                                if let Some(&expr_node) = interp_nodes.get(interp_idx) {
                                    interp_idx += 1;
                                    let lowered = self.lower_expr(ctx, expr_node);
                                    parts.push(lowered);
                                }
                            }
                            other => plain_acc.push(other),
                        }
                    }
                }
                _ => {
                    self.emit_malformed("string concatenation requires string leaves", span);
                    return self.make_invalid_expr(span);
                }
            }
        }

        if parts.is_empty() {
            return self.make_lit_expr(LitKind::String(plain_acc), span);
        }
        if !plain_acc.is_empty() {
            parts.push(self.make_lit_expr(LitKind::String(plain_acc), span));
        }
        let mut iter = parts.into_iter();
        let mut acc = iter.next().unwrap();
        for next in iter {
            let lhs = self.arena.alloc_expr(acc);
            let rhs = self.arena.alloc_expr(next);
            acc = Expr {
                hir_id: self.next_hir_id(),
                kind: ExprKind::Binary(BinOp::Add(ast::OpPostfix::PLUS), lhs, rhs),
                span,
            };
        }
        acc
    }

    /// Create a wildcard pattern `_`.
    fn make_wild_pattern(&mut self, span: Span) -> Pattern<'hir> {
        Pattern {
            hir_id: self.next_hir_id(),
            kind: PatternKind::Wild,
            span,
        }
    }

    /// Wrap `inner` in `if guard { inner }` (no else branch).
    fn wrap_with_guard(
        &mut self,
        ctx: ExprContext,
        guard_node: NodeIndex,
        inner: Expr<'hir>,
        span: Span,
    ) -> Expr<'hir> {
        let guard = self.lower_expr(ctx, guard_node);
        let guard_ref = self.arena.alloc_expr(guard);
        let inner_ref = self.arena.alloc_expr(inner);
        let then_block = Block {
            hir_id: self.next_hir_id(),
            stmts: &[],
            expr: Some(inner_ref),
            span,
        };
        let then_ref = self.arena.alloc_block(then_block);
        Expr {
            hir_id: self.next_hir_id(),
            kind: ExprKind::If(guard_ref, then_ref, None),
            span,
        }
    }
}

#[cfg(test)]
mod literal_tests {
    use super::{LiteralDecodeError, decode_character_literal, decode_quoted_literal};

    #[test]
    fn strings_decode_documented_escapes_and_unicode_scalars() {
        for (source, expected) in [
            (r#""\\\'\"\n\r\t\0\$""#, "\\'\"\n\r\t\0$"),
            (
                r#""\x{0}\x{41}\x{000061}\x{3A3}\x{1F980}\x{10FFFF}""#,
                "\0AaΣ🦀\u{10FFFF}",
            ),
            ("\"中文 e\u{301} 🦀 {}\"", "中文 e\u{301} 🦀 {}"),
            (
                r#""$5 $! $$ $@ $ {} cost \$name \${name} \x{24}name""#,
                "$5 $! $$ $@ $ {} cost $name ${name} $name",
            ),
            (r#""\\\$name""#, "\\$name"),
        ] {
            assert_eq!(
                decode_quoted_literal(source, '"'),
                Ok(expected.into()),
                "{source}"
            );
        }
    }

    #[test]
    fn strings_reject_unimplemented_interpolation() {
        for source in [
            r#""$name""#,
            r#""${expr}""#,
            r#""$_value""#,
            r#""$中文""#,
            r#""$🦀""#,
            r#""\\$name""#,
        ] {
            assert_eq!(
                decode_quoted_literal(source, '"'),
                Err(LiteralDecodeError::UnsupportedInterpolation),
                "{source}",
            );
        }
    }

    #[test]
    fn invalid_escapes_never_produce_a_replacement_value() {
        for source in [
            r#""\u{41}""#,
            r#""\a""#,
            r#""\x41""#,
            r#""\x{}""#,
            r#""\x{0000000}""#,
            r#""\x{D800}""#,
            r#""\x{DFFF}""#,
            r#""\x{110000}""#,
            r#""\x{FF_FF}""#,
            r#""\x{g}""#,
            r#""\x{41""#,
            r#""\""#,
            "unquoted",
        ] {
            assert!(
                matches!(
                    decode_quoted_literal(source, '"'),
                    Err(LiteralDecodeError::Invalid(_))
                ),
                "{source}",
            );
        }
    }

    #[test]
    fn characters_require_exactly_one_decoded_scalar() {
        for (source, expected) in [
            ("'a'", 'a'),
            ("' '", ' '),
            ("'🦀'", '🦀'),
            ("'$'", '$'),
            (r"'\n'", '\n'),
            (r"'\0'", '\0'),
            (r"'\''", '\''),
            (r"'\x{10FFFF}'", '\u{10FFFF}'),
        ] {
            assert_eq!(decode_character_literal(source), Ok(expected), "{source}");
        }
        for source in ["''", "'ab'", "'e\u{301}'", r"'\n\r'", r"'\x{D800}'", "a"] {
            assert!(decode_character_literal(source).is_err(), "{source}");
        }
    }
}
