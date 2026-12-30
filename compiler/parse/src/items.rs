use super::basic::Rule;
use super::error::*;
use super::parser::*;
use ast::*;
use lex::TokenKind;

impl Parser<'_> {
    // These are used by both `try_param`, `try_clause`, and `try_param_type`.

    /// Parse `...id : type` and build a node of `kind` (a, b).
    fn parse_vararg_decl(&mut self, kind: NodeKind) -> ParseResult {
        self.scoped_with_expected_prefix(&[TokenKind::Dot, TokenKind::Dot, TokenKind::Dot], |p| {
            p.eat_tokens(3); // consume '...'
            let id = p.try_id()?;
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected an identifier after `...`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            if !p.eat_token(TokenKind::Colon) {
                return Err(ParseError::unexpected_token(
                    TokenKind::Colon,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let ty = p.try_expr_without_extended_call()?;
            if ty == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a type after `:`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            Ok(NodeBuilder::new(kind, p.current_span())
                .add_single_child(id)
                .add_single_child(ty)
                .build(&mut p.ast))
        })
    }

    /// Parse `.id : type = default` and build a node of `kind` (a, b, c).
    fn parse_optional_decl(&mut self, kind: NodeKind, delimited: bool) -> ParseResult {
        self.scoped_with_expected_prefix(&[TokenKind::Dot, TokenKind::Id, TokenKind::Colon], |p| {
            p.eat_tokens(1); // eat '.'
            let id = p.try_id()?;
            p.eat_tokens(1); // eat ':'
            let ty = p.try_expr_without_extended_call()?;
            if ty == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a type after `:`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            if !p.eat_token(TokenKind::Eq) {
                if let Some(err) =
                    p.check_non_block_extended_call_conflict(ty, "an optional parameter type", None)
                {
                    return Err(err);
                }
                return Err(ParseError::unexpected_token(
                    TokenKind::Eq,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            // Delimited parameter lists own their closing token, so braces
            // here belong to the default expression. A where clause instead
            // leaves the following definition body to its caller.
            let default_value = if delimited {
                p.try_expr()?
            } else {
                let dv = p.try_expr_without_extended_call()?;
                if dv != 0
                    && let Some(err) = p.check_non_block_extended_call_conflict(
                        dv,
                        "a `where` clause default",
                        Some(TokenKind::LBrace),
                    )
                {
                    return Err(err);
                }
                dv
            };
            if default_value == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a default value after `=`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            Ok(NodeBuilder::new(kind, p.current_span())
                .add_single_child(id)
                .add_single_child(ty)
                .add_single_child(default_value)
                .build(&mut p.ast))
        })
    }

    /// Parse `id : type` and build a node of `kind` (a, b).
    fn parse_type_bound_decl(&mut self, kind: NodeKind) -> ParseResult {
        self.scoped_with_expected_prefix(&[TokenKind::Id, TokenKind::Colon], |p| {
            let id = p.try_id()?;
            p.eat_tokens(1); // eat ':'
            let ty = p.try_expr_without_extended_call()?;
            if ty == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a type after `:`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            Ok(NodeBuilder::new(kind, p.current_span())
                .add_single_child(id)
                .add_single_child(ty)
                .build(&mut p.ast))
        })
    }

    /// Parse `id :- trait_bound` and build a node of `kind` (a, b).
    fn parse_trait_bound_decl(&mut self, kind: NodeKind) -> ParseResult {
        self.scoped_with_expected_prefix(&[TokenKind::Id, TokenKind::ColonMinus], |p| {
            let id = p.try_id()?;
            p.eat_tokens(1); // eat ':-'
            let trait_bound = p.try_expr_without_extended_call()?;
            if trait_bound == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a trait bound after `:-`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            Ok(NodeBuilder::new(kind, p.current_span())
                .add_single_child(id)
                .add_single_child(trait_bound)
                .build(&mut p.ast))
        })
    }

    /// Parse a wrapper keyword followed by an inner item, building a unary node.
    fn parse_wrapper_param<F>(&mut self, kind: NodeKind, inner_parser: F) -> ParseResult
    where
        F: FnOnce(&mut Self) -> ParseResult,
    {
        self.scoped(|p| {
            let kw = p.peek_next_token().kind.lexme().trim();
            p.eat_tokens(1); // consume the wrapper keyword
            let inner = inner_parser(p)?;
            if inner == 0 {
                return Err(ParseError::invalid_syntax(
                    format!("expected a parameter after `{kw}`"),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            Ok(NodeBuilder::new(kind, p.current_span())
                .add_single_child(inner)
                .build(&mut p.ast))
        })
    }

    /// parameter -> trivial_param | type_bound_param | optional_param | vararg_param
    ///            | self_param | self_ref_param | comptime_param | error_param
    ///            | catch_param | lambda_param | implicit_param | quote_param | attr_param
    pub fn try_param(&mut self) -> ParseResult {
        self.scoped(|p| {
            if let Some(err) = p.check_param_heuristics() {
                return Err(err);
            }
            // Wrapper parameter prefixes: comptime/error/catch/lambda/implicit/quote
            match p.peek_next_token().kind {
                TokenKind::Comptime => {
                    return p.parse_wrapper_param(NodeKind::ComptimeParam, |p| p.try_param());
                }
                TokenKind::Error => {
                    return p.parse_wrapper_param(NodeKind::ErrorParam, |p| p.try_param());
                }
                TokenKind::Catch => {
                    return p.parse_wrapper_param(NodeKind::CatchParam, |p| p.try_param());
                }
                TokenKind::Lambda => {
                    return p.parse_wrapper_param(NodeKind::LambdaParam, |p| p.try_param());
                }
                TokenKind::Implicit => {
                    return p.parse_wrapper_param(NodeKind::ImplicitParam, |p| p.try_param());
                }
                TokenKind::KwQuote => {
                    return p.parse_wrapper_param(NodeKind::QuoteParam, |p| p.try_param());
                }
                _ => (),
            }

            // ^expr parameter (attribute parameter)
            if p.peek(TokenKind::Caret.as_ref()) {
                let attr_expr = p.try_attribute_prefix_with_option(
                    super::expressions::ExprOption::new().with_no_extended_call(true),
                )?;
                let inner = p.try_param()?;
                if inner == 0 {
                    return Err(ParseError::invalid_syntax(
                        "Expected a parameter after attribute expression".to_string(),
                        p.peek_next_token().kind,
                        p.current_span(),
                    ));
                }
                return Ok(NodeBuilder::new(NodeKind::AttrParam, p.current_span())
                    .add_single_child(attr_expr)
                    .add_single_child(inner)
                    .build(&mut p.ast));
            }

            // ...id : type (vararg parameter)
            let vararg = p.parse_vararg_decl(NodeKind::VarargParam)?;
            if vararg != 0 {
                return Ok(vararg);
            }

            // .id : type = default (optional parameter)
            let optional = p.parse_optional_decl(NodeKind::OptionalParam, true)?;
            if optional != 0 {
                return Ok(optional);
            }

            // id : type (type bound parameter)
            let type_bound = p.parse_type_bound_decl(NodeKind::TypeBoundParam)?;
            if type_bound != 0 {
                return Ok(type_bound);
            }

            // id :- trait_bound (trait bound parameter)
            let trait_bound = p.parse_trait_bound_decl(NodeKind::TraitBoundParam)?;
            if trait_bound != 0 {
                return Ok(trait_bound);
            }

            // *self
            if p.peek(&[TokenKind::Star, TokenKind::SelfLower]) {
                p.eat_tokens(2);
                return Ok(
                    NodeBuilder::new(NodeKind::SelfRefParam, p.current_span()).build(&mut p.ast)
                );
            }

            // *itself
            if p.peek(&[TokenKind::Star, TokenKind::Itself]) {
                p.eat_tokens(2);
                return Ok(
                    NodeBuilder::new(NodeKind::ItselfRefParam, p.current_span()).build(&mut p.ast)
                );
            }

            // self
            if p.peek(TokenKind::SelfLower.as_ref()) {
                p.eat_tokens(1);
                return Ok(
                    NodeBuilder::new(NodeKind::SelfParam, p.current_span()).build(&mut p.ast)
                );
            }

            // itself
            if p.peek(TokenKind::Itself.as_ref()) {
                p.eat_tokens(1);
                return Ok(
                    NodeBuilder::new(NodeKind::ItselfParam, p.current_span()).build(&mut p.ast)
                );
            }

            // case pattern (if expr)? (quote fn match arm parameter)
            if p.eat_token(TokenKind::Case) {
                let mut pattern = p.try_pattern()?;
                if pattern == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected pattern after `case` parameter".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                if p.eat_token(TokenKind::If) {
                    let condition = p.try_expr_without_extended_call()?;
                    if condition == 0 {
                        return Err(ParseError::invalid_syntax(
                            "expected guard condition after `if` in `case` parameter".to_string(),
                            p.peek_next_token().kind,
                            p.next_token_span(),
                        ));
                    }
                    pattern = NodeBuilder::new(NodeKind::IfGuardPattern, p.current_span())
                        .add_single_child(pattern)
                        .add_single_child(condition)
                        .build(&mut p.ast);
                }
                return Ok(NodeBuilder::new(NodeKind::CaseParam, p.current_span())
                    .add_single_child(pattern)
                    .build(&mut p.ast));
            }

            // trivial parameter: just an id
            Ok(p.try_id()?)
        })
    }

    /// Type-level parameter (used by typealias and newtype).
    /// Excludes self/self_ref — only type-parametric forms.
    pub fn try_type_param(&mut self) -> ParseResult {
        self.scoped(|p| {
            if let Some(err) = p.check_param_heuristics() {
                return Err(err);
            }
            // Wrapper parameter prefixes
            match p.peek_next_token().kind {
                TokenKind::Comptime => {
                    return p.parse_wrapper_param(NodeKind::ComptimeParam, |p| p.try_type_param());
                }
                TokenKind::Error => {
                    return p.parse_wrapper_param(NodeKind::ErrorParam, |p| p.try_type_param());
                }
                TokenKind::Catch => {
                    return p.parse_wrapper_param(NodeKind::CatchParam, |p| p.try_type_param());
                }
                TokenKind::Lambda => {
                    return p.parse_wrapper_param(NodeKind::LambdaParam, |p| p.try_type_param());
                }
                TokenKind::Implicit => {
                    return p.parse_wrapper_param(NodeKind::ImplicitParam, |p| p.try_type_param());
                }
                TokenKind::KwQuote => {
                    return p.parse_wrapper_param(NodeKind::QuoteParam, |p| p.try_type_param());
                }
                _ => (),
            }

            // ^expr parameter (attribute parameter)
            if p.peek(TokenKind::Caret.as_ref()) {
                let attr_expr = p.try_attribute_prefix_with_option(
                    super::expressions::ExprOption::new().with_no_extended_call(true),
                )?;
                let inner = p.try_type_param()?;
                if inner == 0 {
                    return Err(ParseError::invalid_syntax(
                        "Expected a parameter after attribute expression".to_string(),
                        p.peek_next_token().kind,
                        p.current_span(),
                    ));
                }
                return Ok(NodeBuilder::new(NodeKind::AttrParam, p.current_span())
                    .add_single_child(attr_expr)
                    .add_single_child(inner)
                    .build(&mut p.ast));
            }

            // ...id : type
            let vararg = p.parse_vararg_decl(NodeKind::VarargParam)?;
            if vararg != 0 {
                return Ok(vararg);
            }

            // .id : type = default
            let optional = p.parse_optional_decl(NodeKind::OptionalParam, true)?;
            if optional != 0 {
                return Ok(optional);
            }

            // id : type
            let type_bound = p.parse_type_bound_decl(NodeKind::TypeBoundParam)?;
            if type_bound != 0 {
                return Ok(type_bound);
            }

            // id :- trait_bound
            let trait_bound = p.parse_trait_bound_decl(NodeKind::TraitBoundParam)?;
            if trait_bound != 0 {
                return Ok(trait_bound);
            }

            // trivial: just an id
            Ok(p.try_id()?)
        })
    }

    /// Parameter type (used in fn_type).
    /// parameter_type -> itself | *itself | comptime/error/catch/lambda/implicit/quote/assoc param_type
    ///                 | ...id:type | .id:type | id:type | id:-trait | expr
    pub fn try_param_type(&mut self) -> ParseResult {
        self.scoped(|p| {
            // Wrapper prefixes (recursive)
            match p.peek_next_token().kind {
                TokenKind::Comptime => {
                    return p.parse_wrapper_param(NodeKind::ComptimeParam, |p| p.try_param_type());
                }
                TokenKind::Error => {
                    return p.parse_wrapper_param(NodeKind::ErrorParam, |p| p.try_param_type());
                }
                TokenKind::Catch => {
                    return p.parse_wrapper_param(NodeKind::CatchParam, |p| p.try_param_type());
                }
                TokenKind::Lambda => {
                    return p.parse_wrapper_param(NodeKind::LambdaParam, |p| p.try_param_type());
                }
                TokenKind::Implicit => {
                    return p.parse_wrapper_param(NodeKind::ImplicitParam, |p| p.try_param_type());
                }
                TokenKind::KwQuote => {
                    return p.parse_wrapper_param(NodeKind::QuoteParam, |p| p.try_param_type());
                }
                TokenKind::Assoc => {
                    return p.parse_wrapper_param(NodeKind::AssocParam, |p| p.try_param_type());
                }
                _ => (),
            }

            // *itself
            if p.peek(&[TokenKind::Star, TokenKind::Itself]) {
                p.eat_tokens(2);
                return Ok(
                    NodeBuilder::new(NodeKind::ItselfRefParam, p.current_span()).build(&mut p.ast)
                );
            }

            // itself
            if p.peek(TokenKind::Itself.as_ref()) {
                p.eat_tokens(1);
                return Ok(
                    NodeBuilder::new(NodeKind::ItselfParam, p.current_span()).build(&mut p.ast)
                );
            }

            // ...id : type (vararg)
            let vararg = p.parse_vararg_decl(NodeKind::VarargDeclClause)?;
            if vararg != 0 {
                return Ok(vararg);
            }

            // .id : type (optional, no default in param_type context)
            // Uses decl_clause rules: .decl_clause = just `.` + a decl_clause form
            if p.peek(&[TokenKind::Dot, TokenKind::Id, TokenKind::Colon]) {
                p.eat_tokens(1); // eat '.'
                let inner = p.try_clause()?;
                if inner == 0 {
                    return Err(ParseError::invalid_syntax(
                        "Expected a declaration clause after `.`".to_string(),
                        p.peek_next_token().kind,
                        p.current_span(),
                    ));
                }
                return Ok(
                    NodeBuilder::new(NodeKind::OptionalTypeParam, p.current_span())
                        .add_single_child(inner)
                        .build(&mut p.ast),
                );
            }

            // id : type (type bound decl clause)
            let type_bound = p.parse_type_bound_decl(NodeKind::TypeBoundDeclClause)?;
            if type_bound != 0 {
                return Ok(type_bound);
            }

            // id :- trait_bound (trait bound decl clause)
            let trait_bound = p.parse_trait_bound_decl(NodeKind::TraitBoundDeclClause)?;
            if trait_bound != 0 {
                return Ok(trait_bound);
            }

            // Fallback: trivial_param_type → just an expression (type)
            p.try_expr_without_extended_call()
        })
    }

    /// fn_type -> pure? comptime? inline? (unsafe | spec | verified)? fn(parameter_type*)
    /// Creates FnType node: flags_u32, N(parameter_types).
    /// The entry point in expressions is the `fn` token (or modifier keywords before `fn`).
    pub fn try_fn_type(&mut self) -> ParseResult {
        self.scoped(|p| {
            let mut flags: u32 = 0;

            // Parse modifier keywords
            loop {
                match p.peek_next_token().kind {
                    TokenKind::Pure => {
                        flags |= ast::FN_MOD_PURE;
                        p.eat_tokens(1);
                    }
                    TokenKind::Comptime => {
                        flags |= ast::FN_MOD_COMPTIME;
                        p.eat_tokens(1);
                    }
                    TokenKind::Inline => {
                        flags |= ast::FN_MOD_INLINE;
                        p.eat_tokens(1);
                    }
                    TokenKind::Unsafe => {
                        flags |= ast::FN_MOD_UNSAFE;
                        p.eat_tokens(1);
                    }
                    TokenKind::Spec => {
                        flags |= ast::FN_MOD_SPEC;
                        p.eat_tokens(1);
                    }
                    TokenKind::Verified => {
                        flags |= ast::FN_MOD_VERIFIED;
                        p.eat_tokens(1);
                    }
                    _ => break,
                }
            }

            // Expect 'fn'
            if !p.eat_token(TokenKind::Fn) {
                return Err(ParseError::invalid_syntax(
                    "Expected `fn` after function type modifiers".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            // Keep the calling form in the AST; a normal-form callable is not
            // an ordinary comptime function with different punctuation.
            let brackets = if p.peek_next_token().kind == TokenKind::Lt {
                if flags != (ast::FN_MOD_PURE | ast::FN_MOD_COMPTIME) {
                    return Err(ParseError::invalid_syntax(
                        "normal-form function types require `pure comptime fn<...>`".into(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                flags |= ast::FN_MOD_NORMAL_FORM;
                (TokenKind::Lt, TokenKind::Gt)
            } else {
                (TokenKind::LParen, TokenKind::RParen)
            };
            let params = p.try_multi_with_bracket(
                &[Rule::comma("parameter type", |p| p.try_param_type())],
                brackets,
            )?;

            Ok(NodeBuilder::new(NodeKind::FnType, p.current_span())
                .add_single_child(flags) // raw u32 modifier bitmask
                .add_multiple_children(params)
                .build(&mut p.ast))
        })
    }

    fn parse_predicate_clause(&mut self, keyword: TokenKind) -> ParseResult {
        self.eat_tokens(1); // eat the keyword
        let label_id = if self.eat_token(TokenKind::Colon) {
            let id = self.try_id()?;
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected an identifier after `:`".to_string(),
                    self.peek_next_token().kind,
                    self.next_token_span(),
                ));
            }
            id
        } else {
            0
        };

        let predicate = self.try_expr_without_extended_call()?;
        if predicate == 0 {
            return Err(ParseError::invalid_syntax(
                format!(
                    "expected a predicate expression after `{}`",
                    keyword.lexme().trim()
                ),
                self.peek_next_token().kind,
                self.next_token_span(),
            ));
        }
        if let Some(err) = self.check_non_block_extended_call_conflict(
            predicate,
            "a verification clause",
            Some(TokenKind::LBrace),
        ) {
            return Err(err);
        }

        Ok(NodeBuilder::new(
            match keyword {
                TokenKind::Requires => NodeKind::Requires,
                TokenKind::Ensures => NodeKind::Ensures,
                TokenKind::Decreases => NodeKind::Decreases,
                _ => unreachable!(),
            },
            self.current_span(),
        )
        .add_single_child(label_id)
        .add_single_child(predicate)
        .build(&mut self.ast))
    }

    /// outcome_clause -> outcomes outcome_expr
    /// outcome_expr -> outcome_case (',' outcome_case)* ','? | expr
    /// outcome_case -> case (':' id)? (expr | else) '=>' expr
    fn parse_outcomes_clause(&mut self) -> ParseResult {
        self.eat_tokens(1); // eat `outcomes`
        if self.peek_next_token().kind == TokenKind::Case {
            let mut cases = Vec::new();
            loop {
                let case_node = self.parse_outcome_case()?;
                cases.push(case_node);
                if self.peek(&[TokenKind::Comma, TokenKind::Case]) {
                    self.eat_tokens(1); // consume `,` between outcome cases
                    continue;
                }
                break;
            }
            return Ok(NodeBuilder::new(NodeKind::Outcomes, self.current_span())
                .add_single_child(0)
                .add_multiple_children(cases)
                .build(&mut self.ast));
        }

        let effect = self.try_expr_without_extended_call()?;
        if effect == 0 {
            return Err(ParseError::invalid_syntax(
                "expected a memory effect expression or `case` arm after `outcomes`".to_string(),
                self.peek_next_token().kind,
                self.next_token_span(),
            ));
        }
        if let Some(err) = self.check_non_block_extended_call_conflict(
            effect,
            "an `outcomes` clause",
            Some(TokenKind::LBrace),
        ) {
            return Err(err);
        }
        Ok(NodeBuilder::new(NodeKind::Outcomes, self.current_span())
            .add_single_child(effect)
            .add_multiple_children(Vec::new())
            .build(&mut self.ast))
    }

    fn parse_outcome_case(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Case.as_ref(), |p| {
            p.eat_tokens(1); // eat `case`
            let label_id = if p.eat_token(TokenKind::Colon) {
                let id = p.try_id()?;
                if id == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected an identifier after `:`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                id
            } else {
                0
            };
            let condition = if p.eat_token(TokenKind::Else) {
                0
            } else {
                let cond = p.try_expr_without_extended_call()?;
                if cond == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected a condition expression or `else` in `outcomes` case".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                cond
            };
            if !p.eat_token(TokenKind::FatArrow) {
                return Err(ParseError::unexpected_token(
                    TokenKind::FatArrow,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let effect = p.try_expr_without_extended_call()?;
            if effect == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a memory effect expression after `=>` in `outcomes` case".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            if let Some(err) = p.check_non_block_extended_call_conflict(
                effect,
                "an `outcomes` case arm",
                Some(TokenKind::LBrace),
            ) {
                return Err(err);
            }
            Ok(NodeBuilder::new(NodeKind::OutcomeCase, p.current_span())
                .add_single_child(label_id)
                .add_single_child(condition)
                .add_single_child(effect)
                .build(&mut p.ast))
        })
    }

    /// Parse a single clause in a `where` block.
    /// clause -> decl_clause | verification_clause | outcome_clause | where_use
    pub fn try_clause(&mut self) -> ParseResult {
        self.try_clause_with_delimiter(false)
    }

    fn try_clause_with_delimiter(&mut self, delimited: bool) -> ParseResult {
        self.try_clause_with_options(delimited, true, true)
    }

    fn try_normal_form_param(&mut self) -> ParseResult {
        self.try_clause_with_options(true, false, false)
    }

    /// Parse a single item inside `template where id { ... }`.
    /// item -> decl_clause | requires_clause | where_use
    fn try_where_template_item(&mut self) -> ParseResult {
        self.scoped(|p| {
            match p.peek_next_token().kind {
                TokenKind::Ensures | TokenKind::Decreases | TokenKind::Outcomes => {
                    let kw = p.peek_next_token().kind;
                    return Err(ParseError::invalid_syntax(
                        format!(
                            "`{}` clauses are not allowed inside `template where`; only declaration clauses, `requires`, and nested `use` are permitted",
                            kw.lexme().trim()
                        ),
                        kw,
                        p.next_token_span(),
                    ));
                }
                _ => {}
            }
            p.try_clause_with_options(true, true, true)
        })
    }

    /// Parse a dotted module path for `where use` without consuming `as` or glob/multi tails.
    fn try_where_use_path(&mut self) -> ParseResult {
        self.scoped(|p| {
            let mut leading_dots = 0usize;
            while p.eat_token(TokenKind::Dot) {
                leading_dots += 1;
            }
            let mut current = p.try_id()?;
            if current == 0 {
                if leading_dots > 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected an identifier in `where use` path after `.`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                return Ok(0);
            }
            for _ in 0..leading_dots {
                current = NodeBuilder::new(NodeKind::SuperPath, p.current_span())
                    .add_single_child(current)
                    .build(&mut p.ast);
            }
            while p.eat_token(TokenKind::Dot) {
                let member = p.try_id()?;
                if member == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected an identifier after `.` in `where use` path".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                current = NodeBuilder::new(NodeKind::ProjectionPath, p.current_span())
                    .add_single_child(current)
                    .add_single_child(member)
                    .build(&mut p.ast);
            }
            Ok(current)
        })
    }

    /// Parse `from = to` inside `where use ... as { ... }`.
    fn try_where_use_rename(&mut self) -> ParseResult {
        self.scoped(|p| {
            let from_id = p.try_id()?;
            if from_id == 0 {
                return Ok(0);
            }
            if !p.eat_token(TokenKind::Eq) {
                return Err(ParseError::unexpected_token(
                    TokenKind::Eq,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let to_id = p.try_id()?;
            if to_id == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a target identifier after `=` in `as { ... }` renaming".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            Ok(NodeBuilder::new(NodeKind::WhereUseRename, p.current_span())
                .add_single_child(from_id)
                .add_single_child(to_id)
                .build(&mut p.ast))
        })
    }

    /// Parse `use path clause_args? renaming?` inside a `where` clause or `template where`.
    fn try_where_use(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Use.as_ref(), |p| {
            p.eat_tokens(1); // consume `use`
            let path = p.try_where_use_path()?;
            if path == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a `template where` path after `use`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            // Preserve the presence of explicit angle brackets (`use p` vs `use p<>`).
            let args_node = if p.peek(TokenKind::Lt.as_ref()) {
                p.scoped(|p| {
                    let args = p.try_multi_with_bracket(
                        &[
                            Rule::comma("optional argument", |p| p.try_optional_arg()),
                            Rule::comma("extend argument", |p| p.try_extend_arg()),
                            Rule::comma("clause argument", |p| p.try_expr()),
                        ],
                        (TokenKind::Lt, TokenKind::Gt),
                    )?;
                    Ok(NodeBuilder::new(NodeKind::WhereUseArgs, p.current_span())
                        .add_multiple_children(args)
                        .build(&mut p.ast))
                })?
            } else {
                0
            };

            let renames = if p.eat_token(TokenKind::As) {
                if !p.peek(TokenKind::LBrace.as_ref()) {
                    return Err(ParseError::unexpected_token(
                        TokenKind::LBrace,
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                let list = p.try_multi_with_bracket(
                    &[Rule::comma("renaming entry", |p| p.try_where_use_rename())],
                    (TokenKind::LBrace, TokenKind::RBrace),
                )?;
                if list.is_empty() {
                    return Err(ParseError::invalid_syntax(
                        "expected at least one `old = new` renaming entry inside `as { ... }`"
                            .to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                list
            } else {
                Vec::new()
            };

            Ok(NodeBuilder::new(NodeKind::WhereUse, p.current_span())
                .add_single_child(path)
                .add_single_child(args_node)
                .add_multiple_children(renames)
                .build(&mut p.ast))
        })
    }

    fn try_clause_with_options(
        &mut self,
        delimited: bool,
        allow_contract_clauses: bool,
        allow_where_use: bool,
    ) -> ParseResult {
        self.scoped(|p| {
            if delimited && let Some(err) = p.check_param_heuristics() {
                return Err(err);
            }
            if allow_where_use && p.peek(TokenKind::Use.as_ref()) {
                return p.try_where_use();
            }
            // Verification and outcome clauses belong in `where` clauses, not `<...>` NF params.
            match p.peek_next_token().kind {
                TokenKind::Requires
                | TokenKind::Ensures
                | TokenKind::Decreases
                | TokenKind::Outcomes
                    if !allow_contract_clauses =>
                {
                    let kw = p.peek_next_token().kind;
                    return Err(ParseError::invalid_syntax(
                        format!(
                            "`{}` contract clauses are not allowed inside `<...>` normal-form parameters; place them in a `where` clause instead",
                            kw.lexme().trim()
                        ),
                        kw,
                        p.next_token_span(),
                    ));
                }
                TokenKind::Requires => return p.parse_predicate_clause(TokenKind::Requires),
                TokenKind::Ensures => return p.parse_predicate_clause(TokenKind::Ensures),
                TokenKind::Decreases => return p.parse_predicate_clause(TokenKind::Decreases),
                TokenKind::Outcomes => return p.parse_outcomes_clause(),
                _ => (),
            }

            // quote decl_clause
            if p.peek(TokenKind::KwQuote.as_ref()) {
                return p.parse_wrapper_param(NodeKind::QuoteDeclClause, |p| {
                    p.try_clause_with_options(delimited, allow_contract_clauses, false)
                });
            }

            // ...id : type (vararg declaration clause)
            let vararg = p.parse_vararg_decl(NodeKind::VarargDeclClause)?;
            if vararg != 0 {
                return Ok(vararg);
            }

            // .id : type = default (optional declaration clause)
            let optional = p.parse_optional_decl(NodeKind::OptionalDeclClause, delimited)?;
            if optional != 0 {
                return Ok(optional);
            }

            // id : type (type bound declaration clause)
            let type_bound = p.parse_type_bound_decl(NodeKind::TypeBoundDeclClause)?;
            if type_bound != 0 {
                return Ok(type_bound);
            }

            // id :- trait_bound (trait bound declaration clause)
            let trait_bound = p.parse_trait_bound_decl(NodeKind::TraitBoundDeclClause)?;
            if trait_bound != 0 {
                return Ok(trait_bound);
            }

            // id (trivial type declaration clause)
            let id = p.try_id()?;
            if id == 0 {
                return Ok(0);
            }
            Ok(NodeBuilder::new(NodeKind::TypeDeclClause, p.current_span())
                .add_single_child(id)
                .build(&mut p.ast))
        })
    }

    // where clauses
    pub fn try_clauses(&mut self) -> Result<Vec<NodeIndex>, ParseError> {
        self.scoped_with_expected_prefix(TokenKind::Where.as_ref(), |p| {
            let where_span = p.next_token_span();
            p.eat_tokens(1); // eat the 'where'
            let clauses = p.try_multi(&[Rule::comma("clause", |p| p.try_clause())])?;
            if clauses.is_empty() {
                return Err(ParseError::invalid_syntax(
                    "expected at least one clause after `where`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                )
                .with_secondary_label(where_span, "`where` starts here"));
            }
            if let Some(&last_clause) = clauses.last()
                && !matches!(
                    p.ast.get_node_kind(last_clause),
                    Some(NodeKind::Outcomes | NodeKind::WhereUse)
                )
                && let Some(last_ty) = p.ast.get_children(last_clause).last().copied()
                && last_ty != 0
                && let Some(err) = p.check_non_block_extended_call_conflict(
                    last_ty,
                    "a `where` clause",
                    Some(TokenKind::LBrace),
                )
            {
                return Err(err);
            }
            Ok(clauses)
        })
    }

    // -> result_id: type_expr
    // -> type_expr
    pub fn try_return_type(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Arrow.as_ref(), |p| {
            let arrow_span = p.next_token_span();
            p.eat_tokens(1); // eat the '->'
            if p.peek(&[TokenKind::Id, TokenKind::Colon]) {
                let id = p.try_id()?;
                p.eat_tokens(1); // eat the colon
                let ty = p.try_expr_without_extended_call()?;
                if ty == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected a return type after `:`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                if let Some(err) = p.check_non_block_extended_call_conflict(
                    ty,
                    "a function return type",
                    Some(TokenKind::LBrace),
                ) {
                    return Err(err);
                }
                return Ok(NodeBuilder::new(NodeKind::ResultWithId, p.current_span())
                    .add_single_child(id)
                    .add_single_child(ty)
                    .build(&mut p.ast));
            }

            let ty = p.try_expr_without_extended_call()?;
            if ty == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a return type after `->`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                )
                .with_secondary_label(arrow_span, "`->` expects a return type here"));
            }
            if let Some(err) = p.check_non_block_extended_call_conflict(
                ty,
                "a function return type",
                Some(TokenKind::LBrace),
            ) {
                return Err(err);
            }
            Ok(ty)
        })
    }

    // struct id? clauses? block
    pub fn try_struct(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Struct.as_ref(), |p| {
            p.eat_tokens(1); // eat the 'struct'
            let id = p.try_id()?;
            let clauses = p.try_clauses()?;

            if !p.peek(TokenKind::LBrace.as_ref()) {
                return Err(ParseError::invalid_syntax(
                    "expected a block after `struct` declaration".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let block = p.try_block_with_rules(&[
                Rule::comma("configuration", |p| p.try_configuration()),
                Rule::comma("struct field", |p| p.try_struct_field()),
                Rule::comma("property", |p| p.try_property()),
                Rule::semicolon("statement or definition", |p| {
                    p.try_statement_or_definition()
                }),
            ])?;

            Ok(NodeBuilder::new(NodeKind::StructDef, p.current_span())
                .add_single_child(id)
                .add_multiple_children(clauses)
                .add_single_child(block)
                .build(&mut p.ast))
        })
    }

    // (pub | private)? id: type_expr (= default_value_expr)?
    fn try_struct_field(&mut self) -> ParseResult {
        let vis_kind = if self.peek(&[TokenKind::Pub, TokenKind::Id, TokenKind::Colon]) {
            Some(NodeKind::Pub)
        } else if self.peek(&[TokenKind::Private, TokenKind::Id, TokenKind::Colon]) {
            Some(NodeKind::Private)
        } else if self.peek(&[TokenKind::Id, TokenKind::Colon]) {
            None
        } else {
            return Ok(0);
        };
        self.scoped(|p| {
            let vis_start = p.next_token_span().lo();
            if vis_kind.is_some() {
                p.eat_tokens(1);
            }
            let field_start = p.next_token_span().lo();
            let id = p.try_id()?;

            if !p.eat_token(TokenKind::Colon) {
                return Err(ParseError::unexpected_token(
                    TokenKind::Colon,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let ty = p.try_expr()?;
            if ty == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a field type after `:`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let default_value = if p.eat_token(TokenKind::Eq) {
                let value = p.try_expr()?;
                if value == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected a default value after `=`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                value
            } else {
                0
            };

            let end_hi = p.current_span().hi();
            let field = NodeBuilder::new(
                NodeKind::StructField,
                rustc_span::Span::new(field_start, end_hi),
            )
            .add_single_child(id)
            .add_single_child(ty)
            .add_single_child(default_value)
            .build(&mut p.ast);
            if let Some(vis) = vis_kind {
                Ok(
                    NodeBuilder::new(vis, rustc_span::Span::new(vis_start, end_hi))
                        .add_single_child(field)
                        .build(&mut p.ast),
                )
            } else {
                Ok(field)
            }
        })
    }

    // enum id? clauses? block
    pub fn try_enum(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Enum.as_ref(), |p| {
            p.eat_tokens(1); // eat the 'enum'
            let id = p.try_id()?;
            let clauses = p.try_clauses()?;

            if !p.peek(TokenKind::LBrace.as_ref()) {
                return Err(ParseError::invalid_syntax(
                    "expected a block after `enum` declaration".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let block = p.try_block_with_rules(&[
                Rule::comma("enum variant", |p| p.try_enum_variant()),
                Rule::comma("configuration", |p| p.try_configuration()),
                Rule::comma("property", |p| p.try_property()),
                Rule::semicolon("statement or definition", |p| {
                    p.try_statement_or_definition()
                }),
            ])?;

            Ok(NodeBuilder::new(NodeKind::EnumDef, p.current_span())
                .add_single_child(id)
                .add_multiple_children(clauses)
                .add_single_child(block)
                .build(&mut p.ast))
        })
    }

    pub fn try_enum_variant(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Id.as_ref(), |p| {
            // id: pattern (pattern enum variant)
            if p.peek(&[TokenKind::Id, TokenKind::Colon]) {
                return p.parse_pattern_enum_variant();
            }
            // id = expr (expr enum variant)
            if p.peek(&[TokenKind::Id, TokenKind::Eq]) {
                return p.parse_expr_enum_variant();
            }
            // id.{ enum_variant* } (sub-enum)
            if p.peek(&[TokenKind::Id, TokenKind::Dot, TokenKind::LBrace]) {
                return p.parse_enum_variant_with_sub_enum();
            }
            // id { struct_field* } (struct variant)
            if p.peek(&[TokenKind::Id, TokenKind::LBrace]) {
                return p.parse_enum_variant_with_struct();
            }
            // id (expr*) (tuple variant)
            if p.peek(&[TokenKind::Id, TokenKind::LParen]) {
                return p.parse_enum_variant_with_tuple();
            }
            // trivial variant: just id
            p.try_id()
        })
    }

    // pattern_enum_variant -> id: pattern
    fn parse_pattern_enum_variant(&mut self) -> ParseResult {
        let id = self.try_id()?;
        self.eat_tokens(1); // eat ':'
        let pattern = self.try_pattern()?;
        if pattern == 0 {
            return Err(ParseError::invalid_syntax(
                "expected a pattern after `:` in enum variant".to_string(),
                self.peek_next_token().kind,
                self.next_token_span(),
            ));
        }

        Ok(
            NodeBuilder::new(NodeKind::PatternEnumVariant, self.current_span())
                .add_single_child(id)
                .add_single_child(pattern)
                .build(&mut self.ast),
        )
    }

    // expr_enum_variant -> id = expr
    fn parse_expr_enum_variant(&mut self) -> ParseResult {
        let id = self.try_id()?;
        self.eat_tokens(1); // eat '='
        let expr = self.try_expr_without_extended_call()?;
        if expr == 0 {
            return Err(ParseError::invalid_syntax(
                "expected an expression after `=` in enum variant".to_string(),
                self.peek_next_token().kind,
                self.next_token_span(),
            ));
        }
        if let Some(err) =
            self.check_non_block_extended_call_conflict(expr, "an enum variant value", None)
        {
            return Err(err);
        }

        Ok(
            NodeBuilder::new(NodeKind::ExprEnumVariant, self.current_span())
                .add_single_child(id)
                .add_single_child(expr)
                .build(&mut self.ast),
        )
    }

    fn parse_enum_variant_with_sub_enum(&mut self) -> ParseResult {
        let id = self.try_id()?;
        self.eat_tokens(1); // eat the dot
        let body = self.try_multi_with_bracket(
            &[Rule::comma("enum variant", |p| p.try_enum_variant())],
            (TokenKind::LBrace, TokenKind::RBrace),
        )?;

        Ok(
            NodeBuilder::new(NodeKind::SubEnumEnumVariant, self.current_span())
                .add_single_child(id)
                .add_multiple_children(body)
                .build(&mut self.ast),
        )
    }

    fn parse_enum_variant_with_struct(&mut self) -> ParseResult {
        let id = self.try_id()?;
        let open_span = self.next_token_span();
        self.eat_tokens(1); // eat the left brace
        let fields = self.try_multi(&[Rule::comma("struct field", |p| p.try_struct_field())])?;

        if !self.eat_token(TokenKind::RBrace) {
            return Err(ParseError::unexpected_token(
                TokenKind::RBrace,
                self.peek_next_token().kind,
                self.next_token_span(),
            )
            .with_secondary_label(open_span, "this `{` was opened here"));
        }

        Ok(
            NodeBuilder::new(NodeKind::StructEnumVariant, self.current_span())
                .add_single_child(id)
                .add_multiple_children(fields)
                .build(&mut self.ast),
        )
    }

    fn parse_enum_variant_with_tuple(&mut self) -> ParseResult {
        let id = self.try_id()?;
        let open_span = self.next_token_span();
        self.eat_tokens(1); // eat the left parenthesis
        let fields = self.try_multi(&[Rule::comma("tuple field", |p| {
            p.try_expr_without_extended_call()
        })])?;

        if !self.eat_token(TokenKind::RParen) {
            return Err(ParseError::unexpected_token(
                TokenKind::RParen,
                self.peek_next_token().kind,
                self.next_token_span(),
            )
            .with_secondary_label(open_span, "this `(` was opened here"));
        }

        Ok(
            NodeBuilder::new(NodeKind::TupleEnumVariant, self.current_span())
                .add_single_child(id)
                .add_multiple_children(fields)
                .build(&mut self.ast),
        )
    }

    // trait id (:- expr)? clauses? { (assoc_decl | definition | statement)* }
    pub fn try_trait(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Trait.as_ref(), |p| {
            p.eat_tokens(1);
            let id = p.try_id()?;

            // Optional super trait bound: `:- expr`
            let super_trait = if p.eat_token(TokenKind::ColonMinus) {
                let st = p.try_expr_without_extended_call()?;
                if st == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected a super trait after `:-`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                if let Some(err) = p.check_non_block_extended_call_conflict(
                    st,
                    "a super-trait bound",
                    Some(TokenKind::LBrace),
                ) {
                    return Err(err);
                }
                st
            } else {
                0
            };

            let clauses = p.try_clauses()?;

            if !p.peek(TokenKind::LBrace.as_ref()) {
                return Err(ParseError::invalid_syntax(
                    "expected a `{ ... }` block after `trait` declaration".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let block = p.try_block_with_rules(&[
                Rule::semicolon("associated declaration", |p| p.try_assoc_decl()),
                Rule::comma("property", |p| p.try_property()),
                Rule::semicolon("statement or definition", |p| {
                    p.try_statement_or_definition()
                }),
            ])?;

            Ok(NodeBuilder::new(NodeKind::TraitDef, p.current_span())
                .add_single_child(id)
                .add_single_child(super_trait)
                .add_multiple_children(clauses)
                .add_single_child(block)
                .build(&mut p.ast))
        })
    }

    // assoc id: expr (= default)? clauses?
    pub fn try_assoc_decl(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Assoc.as_ref(), |p| {
            p.eat_tokens(1); // consume 'assoc'
            let id = p.try_id()?;
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected an identifier after `assoc`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            // : type
            if !p.eat_token(TokenKind::Colon) {
                return Err(ParseError::unexpected_token(
                    TokenKind::Colon,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let type_expr = p.try_expr_without_extended_call()?;
            if type_expr == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a type after `:` in `assoc` declaration".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            // Optional default: = expr
            let default_expr = if p.eat_token(TokenKind::Eq) {
                let d = p.try_expr_without_extended_call()?;
                if d == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected a default expression after `=`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                d
            } else {
                0
            };

            let clauses = p.try_clauses()?;

            Ok(NodeBuilder::new(NodeKind::AssocDecl, p.current_span())
                .add_single_child(id)
                .add_multiple_children(Vec::new())
                .add_single_child(type_expr)
                .add_single_child(default_expr)
                .add_multiple_children(clauses)
                .build(&mut p.ast))
        })
    }

    // fn id? ( params ) (-> return_type)? clauses?  (block | = expr)
    pub(crate) fn try_normal_form_head_definition(&mut self) -> ParseResult {
        self.scoped(|p| {
            p.eat_tokens(3);
            let id = p.try_id()?;
            let parameters = p.try_multi_with_bracket(
                &[Rule::comma("normal-form parameter", |p| {
                    p.try_normal_form_param()
                })],
                (TokenKind::Lt, TokenKind::Gt),
            )?;
            let result = p.try_return_type()?;
            let clauses = p.try_clauses()?;
            let body = if p.eat_token(TokenKind::Eq) {
                p.try_expr()?
            } else {
                p.try_block()?
            };
            if body == 0 {
                return Err(ParseError::invalid_syntax(
                    "normal-form head requires a body".into(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            Ok(
                NodeBuilder::new(NodeKind::NormalFormHeadDef, p.current_span())
                    .add_single_child(id)
                    .add_multiple_children(parameters)
                    .add_single_child(result)
                    .add_multiple_children(clauses)
                    .add_single_child(body)
                    .build(&mut p.ast),
            )
        })
    }

    pub fn try_function(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Fn.as_ref(), |p| {
            p.eat_tokens(1);
            let id = p.try_id()?;
            if p.eat_token(TokenKind::Use) {
                return p.finish_function_template_instance(id, None);
            }
            if !p.peek(TokenKind::LParen.as_ref()) {
                if p.peek(TokenKind::Lt.as_ref()) {
                    let fn_name = p.snippet_or(id, "name");
                    return Err(ParseError::custom(
                        PARSE_FOREIGN_HABIT,
                        "foreign_fn_angle_generics",
                        format!(
                            "runtime function `{fn_name}` cannot take `<...>` type parameters directly after its name"
                        ),
                        p.next_token_span(),
                    )
                    .with_found(TokenKind::Lt)
                    .with_primary_label("unexpected `<...>` on runtime `fn`")
                    .with_note(
                        "Angle-bracket parameters `fn Name<...>` are reserved for `pure comptime fn` normal-form definitions.",
                    )
                    .with_help(format!(
                        "Declare type parameters in a trailing `where` clause instead: `fn {fn_name}(...) -> ... where T`."
                    )));
                }
                return Err(ParseError::invalid_syntax(
                    "expected `(` after function name".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let params = p.try_multi_with_bracket(
                &[Rule::comma("parameter", |p| p.try_param())],
                (TokenKind::LParen, TokenKind::RParen),
            )?;

            if p.eat_token(TokenKind::Use) {
                return p.finish_function_template_instance(id, Some(params));
            }

            let return_type = p.try_return_type()?;

            if return_type == 0 && p.peek(TokenKind::Colon.as_ref()) {
                let colon_span = p.next_token_span();
                let ty_snip = p
                    .token_content(&p.peek_nth_token(2))
                    .unwrap_or_else(|| "ReturnType".to_string());
                return Err(ParseError::custom(
                    PARSE_FOREIGN_HABIT,
                    "foreign_colon_return_type",
                    "function return types in Flurry are introduced with `->` rather than `:`",
                    colon_span,
                )
                .with_found(TokenKind::Colon)
                .with_primary_label("replace `:` with `->`")
                .with_help(format!("Write `-> {ty_snip}` for the function return type.")));
            }

            if p.peek(TokenKind::Handles.as_ref()) {
                return Err(ParseError::invalid_syntax(
                    "function signatures do not have a `handles` clause; capabilities use trait bounds".into(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let clauses = p.try_clauses()?;

            if !p.peek(TokenKind::LBrace.as_ref())
                && !p.peek(TokenKind::Eq.as_ref())
                && !p.peek(TokenKind::Semi.as_ref())
            {
                return Err(ParseError::invalid_syntax(
                    "expected a `{ ... }` block, `= expr`, or `;` after function signature".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            if p.peek(TokenKind::Eq.as_ref()) {
                p.eat_tokens(1);
                let expr = p.try_expr()?;
                if expr == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected an expression after `=`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                Ok(NodeBuilder::new(NodeKind::Function, p.current_span())
                    .add_single_child(id)
                    .add_multiple_children(params)
                    .add_single_child(return_type)
                    .add_multiple_children(clauses)
                    .add_single_child(expr)
                    .build(&mut p.ast))
            } else if p.peek(TokenKind::LBrace.as_ref()) {
                let block = p.try_block_with_rules(&[
                        Rule::comma("property", |p| p.try_property()),
                        Rule::semicolon("statement or definition", |p| {
                            p.try_statement_or_definition()
                        }),
                    ])?;

                Ok(NodeBuilder::new(NodeKind::Function, p.current_span())
                    .add_single_child(id)
                    .add_multiple_children(params)
                    .add_single_child(return_type)
                    .add_multiple_children(clauses)
                    .add_single_child(block)
                    .build(&mut p.ast))
            } else if p.peek(TokenKind::Semi.as_ref()) {
                Ok(NodeBuilder::new(NodeKind::Function, p.current_span())
                    .add_single_child(id)
                    .add_multiple_children(params)
                    .add_single_child(return_type)
                    .add_multiple_children(clauses)
                    .add_single_child(0)
                    .build(&mut p.ast))
            } else {
                Err(ParseError::invalid_syntax(
                    "expected a block or `=` after function declaration".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ))
            }
        })
    }

    fn finish_function_template_instance(
        &mut self,
        id: NodeIndex,
        params: Option<Vec<NodeIndex>>,
    ) -> ParseResult {
        if id == 0 {
            return Err(ParseError::invalid_syntax(
                "function template instance requires a name".into(),
                self.peek_next_token().kind,
                self.next_token_span(),
            ));
        }
        let template = self.try_expr_without_extended_call()?;
        if template == 0 || !self.peek(TokenKind::LBrace.as_ref()) {
            return Err(ParseError::invalid_syntax(
                "expected template expression and function body after `use`".into(),
                self.peek_next_token().kind,
                self.next_token_span(),
            ));
        }
        let body = self.try_block()?;
        Ok(match params {
            None => NodeBuilder::new(NodeKind::FunctionTemplateInstance, self.current_span())
                .add_single_child(id)
                .add_single_child(template)
                .add_single_child(body)
                .build(&mut self.ast),
            Some(params) => NodeBuilder::new(
                NodeKind::FunctionTemplateInstanceWithParams,
                self.current_span(),
            )
            .add_single_child(id)
            .add_multiple_children(params)
            .add_single_child(template)
            .add_multiple_children(Vec::new())
            .add_single_child(body)
            .build(&mut self.ast),
        })
    }

    // mod id { (definition | statement)* }
    pub fn try_module(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Mod.as_ref(), |p| {
            p.eat_tokens(1);
            let id = p.try_id()?;
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    "Expected a module name after `mod`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            if !p.peek(TokenKind::LBrace.as_ref()) {
                return Ok(NodeBuilder::new(NodeKind::ModStatement, p.current_span())
                    .add_single_child(id)
                    .build(&mut p.ast));
            }

            let block = p.try_block_with_rules(&[
                Rule::comma("configuration", |p| p.try_configuration()),
                Rule::comma("property", |p| p.try_property()),
                Rule::semicolon("statement or definition", |p| {
                    p.try_statement_or_definition()
                }),
            ])?;

            Ok(NodeBuilder::new(NodeKind::ModuleDef, p.current_span())
                .add_single_child(id)
                .add_single_child(block)
                .build(&mut p.ast))
        })
    }

    pub fn try_implementation(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Impl.as_ref(), |p| {
            p.eat_tokens(1);
            if p.eat_token(TokenKind::Use) {
                let path = p.try_path()?;
                if path == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected a path after `impl use`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                return Ok(NodeBuilder::new(NodeKind::ImplUse, p.current_span())
                    .add_single_child(path)
                    .build(&mut p.ast));
            }
            let impl_name = if p.eat_token(TokenKind::Colon) {
                let name = p.try_id()?;
                if name == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected an implementation name after `impl:`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                name
            } else {
                0
            };

            let is_negative = p.eat_token(TokenKind::Not);
            if is_negative && impl_name != 0 {
                return Err(ParseError::invalid_syntax(
                    "negative trait implementation cannot be named (`impl:name not ...` is forbidden)".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let expr = p.try_expr_without_extended_call()?;
            if expr == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a type or trait after `impl`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            if let Some(err) = p.check_non_block_extended_call_conflict(
                expr,
                "an `impl` header",
                Some(TokenKind::LBrace),
            ) {
                return Err(err);
            }

            if p.eat_token(TokenKind::For) {
                // impl(:id)? not? expr for expr clauses? { (assoc_decl | definition | statement)* }
                let ty = p.try_expr_without_extended_call()?;
                if ty == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected a target type after `for`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                if let Some(err) = p.check_non_block_extended_call_conflict(
                    ty,
                    "an `impl ... for` target type",
                    Some(TokenKind::LBrace),
                ) {
                    return Err(err);
                }
                let clauses = p.try_clauses()?;

                let block = if is_negative && !p.peek(TokenKind::LBrace.as_ref()) {
                    // Allow `impl not Trait for Type where ...;` as well as `{}`.
                    let _ = p.eat_token(TokenKind::Semi);
                    NodeBuilder::new(NodeKind::Block, p.current_span())
                        .add_multiple_children(Vec::new())
                        .build(&mut p.ast)
                } else {
                    if !p.peek(TokenKind::LBrace.as_ref()) {
                        return Err(ParseError::invalid_syntax(
                            "Expected a block after `impl ... for` declaration".to_string(),
                            p.peek_next_token().kind,
                            p.next_token_span(),
                        ));
                    }

                    p.try_block_with_rules(&[
                        Rule::semicolon("associated declaration", |p| p.try_assoc_decl()),
                        Rule::comma("property", |p| p.try_property()),
                        Rule::semicolon("statement or definition", |p| {
                            p.try_statement_or_definition()
                        }),
                    ])?
                };

                if impl_name != 0 {
                    Ok(
                        NodeBuilder::new(NodeKind::NamedImplTraitDef, p.current_span())
                            .add_single_child(impl_name)
                            .add_single_child(expr)
                            .add_single_child(ty)
                            .add_multiple_children(clauses)
                            .add_single_child(block)
                            .build(&mut p.ast),
                    )
                } else {
                    let node_kind = if is_negative {
                        NodeKind::NegImplTraitDef
                    } else {
                        NodeKind::ImplTraitDef
                    };
                    Ok(NodeBuilder::new(node_kind, p.current_span())
                        .add_single_child(expr)
                        .add_single_child(ty)
                        .add_multiple_children(clauses)
                        .add_single_child(block)
                        .build(&mut p.ast))
                }
            } else {
                if is_negative {
                    return Err(ParseError::invalid_syntax(
                        "negative `impl not` requires a trait and `for <Type>`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                // impl(:id)? expr clauses? { (definition | statement)* }
                let clauses = p.try_clauses()?;
                if !p.peek(TokenKind::LBrace.as_ref()) {
                    return Err(ParseError::invalid_syntax(
                        "Expected a block after `impl` declaration".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }

                let block = p.try_block_with_rules(&[
                    Rule::comma("property", |p| p.try_property()),
                    Rule::semicolon("statement or definition", |p| {
                        p.try_statement_or_definition()
                    }),
                ])?;

                if impl_name != 0 {
                    Ok(NodeBuilder::new(NodeKind::NamedImplDef, p.current_span())
                        .add_single_child(impl_name)
                        .add_single_child(expr)
                        .add_multiple_children(clauses)
                        .add_single_child(block)
                        .build(&mut p.ast))
                } else {
                    Ok(NodeBuilder::new(NodeKind::ImplDef, p.current_span())
                        .add_single_child(expr)
                        .add_multiple_children(clauses)
                        .add_single_child(block)
                        .build(&mut p.ast))
                }
            }
        })
    }

    pub fn try_extension(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Extend.as_ref(), |p| {
            p.eat_tokens(1);

            let expr = p.try_expr_without_extended_call()?;
            if expr == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a type or trait after `extend`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            if let Some(err) = p.check_non_block_extended_call_conflict(
                expr,
                "an `extend` header",
                Some(TokenKind::LBrace),
            ) {
                return Err(err);
            }

            if p.eat_token(TokenKind::For) {
                // extend expr for expr clauses? { (assoc_decl | definition | statement)* }
                let ty = p.try_expr_without_extended_call()?;
                if ty == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected a target type after `for`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                if let Some(err) = p.check_non_block_extended_call_conflict(
                    ty,
                    "an `extend ... for` target type",
                    Some(TokenKind::LBrace),
                ) {
                    return Err(err);
                }
                let clauses = p.try_clauses()?;

                if !p.peek(TokenKind::LBrace.as_ref()) {
                    return Err(ParseError::invalid_syntax(
                        "Expected a block after `extend ... for` declaration".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }

                let block = p.try_block_with_rules(&[
                    Rule::semicolon("associated declaration", |p| p.try_assoc_decl()),
                    Rule::comma("property", |p| p.try_property()),
                    Rule::semicolon("statement or definition", |p| {
                        p.try_statement_or_definition()
                    }),
                ])?;

                Ok(NodeBuilder::new(NodeKind::ExtendTraitDef, p.current_span())
                    .add_single_child(expr)
                    .add_single_child(ty)
                    .add_multiple_children(clauses)
                    .add_single_child(block)
                    .build(&mut p.ast))
            } else {
                // extend expr clauses? { (definition | statement)* }
                let clauses = p.try_clauses()?;
                if !p.peek(TokenKind::LBrace.as_ref()) {
                    return Err(ParseError::invalid_syntax(
                        "Expected a block after `extend` declaration".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }

                let block = p.try_block_with_rules(&[
                    Rule::comma("property", |p| p.try_property()),
                    Rule::semicolon("statement or definition", |p| {
                        p.try_statement_or_definition()
                    }),
                ])?;

                Ok(NodeBuilder::new(NodeKind::ExtendDef, p.current_span())
                    .add_single_child(expr)
                    .add_multiple_children(clauses)
                    .add_single_child(block)
                    .build(&mut p.ast))
            }
        })
    }

    // derive(:id)? expr for expr clauses?
    pub fn try_derivation(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Derive.as_ref(), |p| {
            p.eat_tokens(1); // eat the 'derive'

            let derive_name = if p.eat_token(TokenKind::Colon) {
                let name = p.try_id()?;
                if name == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected a derivation name after `derive:`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                if p.peek(TokenKind::Fn.as_ref()) {
                    return Err(ParseError::invalid_syntax(
                        "`derive fn` strategy definitions cannot use `derive:name`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                name
            } else {
                0
            };

            if derive_name == 0 && p.eat_token(TokenKind::Fn) {
                return p.finish_deriver_definition();
            }

            let first_trait = p.try_expr_without_extended_call()?;
            if first_trait == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a trait expression after `derive`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            if let Some(err) =
                p.check_non_block_extended_call_conflict(first_trait, "a `derive` trait", None)
            {
                return Err(err);
            }

            let mut traits = vec![first_trait];
            while p.eat_token(TokenKind::Comma) {
                if derive_name != 0 {
                    return Err(ParseError::invalid_syntax(
                        "named derive cannot list multiple traits; write separate `derive:name` declarations"
                            .to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                if p.peek(TokenKind::For.as_ref()) {
                    break;
                }
                let next_trait = p.try_expr_without_extended_call()?;
                if next_trait == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected a trait expression after `,` in `derive`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                if let Some(err) =
                    p.check_non_block_extended_call_conflict(next_trait, "a `derive` trait", None)
                {
                    return Err(err);
                }
                traits.push(next_trait);
            }

            if !p.eat_token(TokenKind::For) {
                return Err(ParseError::unexpected_token(
                    TokenKind::For,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let target = p.try_expr_without_extended_call()?;
            if target == 0 {
                return Err(ParseError::invalid_syntax(
                    "Expected a target type after `for` in derive".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let clauses = p.try_clauses()?;

            if derive_name != 0 {
                Ok(NodeBuilder::new(NodeKind::NamedDeriveDef, p.current_span())
                    .add_single_child(derive_name)
                    .add_single_child(traits[0])
                    .add_single_child(target)
                    .add_multiple_children(clauses)
                    .build(&mut p.ast))
            } else {
                Ok(NodeBuilder::new(NodeKind::DeriveDef, p.current_span())
                    .add_multiple_children(traits)
                    .add_single_child(target)
                    .add_multiple_children(clauses)
                    .build(&mut p.ast))
            }
        })
    }

    // The strategy has a trait target, not a function return type. Its input
    // parameters are kept separately from the generated member signatures.
    fn finish_deriver_definition(&mut self) -> ParseResult {
        let id = self.try_id()?;
        if id == 0 {
            return Err(ParseError::invalid_syntax(
                "Expected a strategy name after `derive fn`".into(),
                self.peek_next_token().kind,
                self.next_token_span(),
            ));
        }
        let params = if self.peek(TokenKind::LParen.as_ref()) {
            self.try_multi_with_bracket(
                &[Rule::comma("strategy parameter", |p| p.try_param())],
                (TokenKind::LParen, TokenKind::RParen),
            )?
        } else {
            vec![]
        };
        if !self.eat_token(TokenKind::For) {
            return Err(ParseError::unexpected_token(
                TokenKind::For,
                self.peek_next_token().kind,
                self.next_token_span(),
            ));
        }
        let target = self.try_expr_without_extended_call()?;
        if target == 0 {
            return Err(ParseError::invalid_syntax(
                "Expected a trait expression after `for` in derive strategy".into(),
                self.peek_next_token().kind,
                self.next_token_span(),
            ));
        }
        let clauses = self.try_clauses()?;
        if !self.peek(TokenKind::LBrace.as_ref()) {
            return Err(ParseError::invalid_syntax(
                "Expected a block after derive strategy declaration".into(),
                self.peek_next_token().kind,
                self.next_token_span(),
            ));
        }
        let body = self.try_block_with_rules(&[
            Rule::semicolon("associated declaration", |p| p.try_assoc_decl()),
            Rule::comma("property", |p| p.try_property()),
            Rule::semicolon("statement or definition", |p| {
                p.try_statement_or_definition()
            }),
        ])?;
        Ok(NodeBuilder::new(NodeKind::DeriverDef, self.current_span())
            .add_single_child(id)
            .add_multiple_children(params)
            .add_single_child(target)
            .add_multiple_children(clauses)
            .add_single_child(body)
            .build(&mut self.ast))
    }

    /// Effect groups contain operation signatures, not ordinary enum payloads.
    pub fn try_effect(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Effect.as_ref(), |p| {
            p.eat_tokens(1);
            if p.eat_token(TokenKind::Enum) {
                let id = p.try_id()?;
                if id == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected an effect group name".into(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                let clauses = p.try_clauses()?;
                if !p.peek(TokenKind::LBrace.as_ref()) {
                    return Err(ParseError::invalid_syntax(
                        "expected `{` after effect group signature".into(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                let block = p.try_block_with_rules(&[Rule::comma("effect operation", |p| {
                    p.try_effect_operation(true)
                })])?;
                Ok(NodeBuilder::new(NodeKind::EffectEnumDef, p.current_span())
                    .add_single_child(id)
                    .add_multiple_children(clauses)
                    .add_single_child(block)
                    .build(&mut p.ast))
            } else {
                p.try_effect_operation(false)
            }
        })
    }

    fn try_effect_operation(&mut self, variant: bool) -> ParseResult {
        self.scoped(|p| {
            if variant && p.peek(TokenKind::RBrace.as_ref()) {
                return Ok(0);
            }
            let attributes = if variant {
                p.try_attribute_prefix_chain()?
            } else {
                Vec::new()
            };
            let is_async = variant && p.eat_token(TokenKind::Async);
            let is_inline = variant && p.eat_token(TokenKind::Inline);
            let id = p.try_id()?;
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected an effect operation name".into(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            if !p.peek(TokenKind::LParen.as_ref()) {
                return Err(ParseError::invalid_syntax(
                    "expected `(` after effect operation name".into(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let params = p.try_multi_with_bracket(
                &[Rule::comma("parameter", |p| p.try_param())],
                (TokenKind::LParen, TokenKind::RParen),
            )?;
            let return_type = p.try_return_type()?;
            let clauses = if variant {
                Vec::new()
            } else {
                p.try_clauses()?
            };
            if p.peek(TokenKind::LBrace.as_ref()) || p.peek(TokenKind::Eq.as_ref()) {
                return Err(ParseError::invalid_syntax(
                    "effect operations declare signatures and cannot have bodies".into(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            if !variant && !p.peek(TokenKind::Semi.as_ref()) {
                return Err(ParseError::invalid_syntax(
                    "expected `;` after effect operation signature".into(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let mut node = NodeBuilder::new(NodeKind::AlgebraicEffect, p.current_span())
                .add_single_child(id)
                .add_multiple_children(params)
                .add_single_child(return_type)
                .add_multiple_children(clauses)
                .add_single_child(0)
                .build(&mut p.ast);
            for (enabled, name) in [
                (is_inline, "__flurry_kw_inline"),
                (is_async, "__flurry_kw_async"),
            ] {
                if enabled {
                    let (hi, lo) = lex::Symbol::intern(name).to_raw_parts();
                    let attribute = NodeBuilder::new(NodeKind::Id, p.current_span())
                        .add_single_child(hi)
                        .add_single_child(lo)
                        .build(&mut p.ast);
                    node = NodeBuilder::new(NodeKind::AttributeSetTrue, p.current_span())
                        .add_single_child(attribute)
                        .add_single_child(node)
                        .build(&mut p.ast);
                }
            }
            Ok(p.wrap_with_attributes(node, &attributes))
        })
    }

    // union id clauses? { (property | union_variant | definition | statement)* }
    pub fn try_union(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Union.as_ref(), |p| {
            p.eat_tokens(1); // eat 'union'
            let id = p.try_id()?;
            let clauses = p.try_clauses()?;

            if !p.peek(TokenKind::LBrace.as_ref()) {
                return Err(ParseError::invalid_syntax(
                    "Expected a block after `union` declaration".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let block = p.try_block_with_rules(&[
                Rule::comma("configuration", |p| p.try_configuration()),
                Rule::comma("union variant", |p| p.try_union_variant()),
                Rule::comma("property", |p| p.try_property()),
                Rule::semicolon("statement or definition", |p| {
                    p.try_statement_or_definition()
                }),
            ])?;

            Ok(NodeBuilder::new(NodeKind::UnionDef, p.current_span())
                .add_single_child(id)
                .add_multiple_children(clauses)
                .add_single_child(block)
                .build(&mut p.ast))
        })
    }

    // union_variant -> (pub | private)? id : expr
    fn try_union_variant(&mut self) -> ParseResult {
        let vis_kind = if self.peek(&[TokenKind::Pub, TokenKind::Id, TokenKind::Colon]) {
            Some(NodeKind::Pub)
        } else if self.peek(&[TokenKind::Private, TokenKind::Id, TokenKind::Colon]) {
            Some(NodeKind::Private)
        } else if self.peek(&[TokenKind::Id, TokenKind::Colon]) {
            None
        } else {
            return Ok(0);
        };
        self.scoped(|p| {
            let vis_start = p.next_token_span().lo();
            if vis_kind.is_some() {
                p.eat_tokens(1);
            }
            let field_start = p.next_token_span().lo();
            let id = p.try_id()?;
            p.eat_tokens(1); // eat ':'
            let ty = p.try_expr_without_extended_call()?;
            if ty == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a type after `:` in union variant".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            if let Some(err) = p.check_non_block_extended_call_conflict(ty, "a union variant", None)
            {
                return Err(err);
            }
            let end_hi = p.current_span().hi();
            let variant = NodeBuilder::new(
                NodeKind::UnionVariant,
                rustc_span::Span::new(field_start, end_hi),
            )
            .add_single_child(id)
            .add_single_child(ty)
            .build(&mut p.ast);
            Ok(match vis_kind {
                Some(kind) => NodeBuilder::new(kind, rustc_span::Span::new(vis_start, end_hi))
                    .add_single_child(variant)
                    .build(&mut p.ast),
                None => variant,
            })
        })
    }

    // const id (: expr)? = expr
    pub fn try_const_def(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Const.as_ref(), |p| {
            p.eat_tokens(1); // eat 'const'
            let id = p.try_id()?;
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected an identifier after `const`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let ty = if p.eat_token(TokenKind::Colon) {
                let t = p.try_expr_without_extended_call()?;
                if t == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected a type after `:`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                t
            } else {
                0
            };

            if !p.eat_token(TokenKind::Eq) {
                return Err(ParseError::unexpected_token(
                    TokenKind::Eq,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let init = p.try_expr()?;
            if init == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected an expression after `=` in const definition".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            Ok(NodeBuilder::new(NodeKind::ConstDef, p.current_span())
                .add_single_child(id)
                .add_single_child(ty)
                .add_single_child(init)
                .build(&mut p.ast))
        })
    }

    // static var? id : expr (= expr)?
    pub fn try_static_def(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Static.as_ref(), |p| {
            p.eat_tokens(1); // eat 'static'
            let is_mut = p.eat_token(TokenKind::Var);
            let id = p.try_id()?;
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    if is_mut {
                        "expected an identifier after `static var`"
                    } else {
                        "expected an identifier after `static`"
                    }
                    .to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            if !p.eat_token(TokenKind::Colon) {
                return Err(ParseError::unexpected_token(
                    TokenKind::Colon,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let ty = p.try_expr_without_extended_call()?;
            if ty == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a type after `:` in static definition".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let init = if p.eat_token(TokenKind::Eq) {
                let expr = p.try_expr()?;
                if expr == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected an expression after `=` in static definition".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                expr
            } else {
                0
            };

            let kind = if is_mut {
                NodeKind::StaticVarDef
            } else {
                NodeKind::StaticDef
            };
            Ok(NodeBuilder::new(kind, p.current_span())
                .add_single_child(id)
                .add_single_child(ty)
                .add_single_child(init)
                .build(&mut p.ast))
        })
    }

    // typealias id ( <param*> )? = type_expr
    pub fn try_typealias(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Typealias.as_ref(), |p| {
            p.eat_tokens(1);
            let id = p.try_id()?;
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected an identifier after `typealias`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let mut params = p.try_multi_with_bracket(
                &[Rule::comma("type parameter", |p| p.try_type_param())],
                (TokenKind::Lt, TokenKind::Gt),
            )?;
            let pre_clauses = p.try_clauses()?;
            params.extend(pre_clauses);

            if !p.eat_token(TokenKind::Eq) {
                return Err(ParseError::unexpected_token(
                    TokenKind::Eq,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let type_expr = p.try_expr_without_extended_call()?;
            if type_expr == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a type expression after `=`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            if let Some(err) =
                p.check_non_block_extended_call_conflict(type_expr, "a `typealias` target", None)
            {
                return Err(err);
            }
            let post_clauses = p.try_clauses()?;
            params.extend(post_clauses);

            Ok(NodeBuilder::new(NodeKind::TypealiasDef, p.current_span())
                .add_single_child(id)
                .add_multiple_children(params)
                .add_single_child(type_expr)
                .build(&mut p.ast))
        })
    }

    // newtype id ( <param*> )? clauses? = pub? type_expr clauses?
    pub fn try_newtype(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Newtype.as_ref(), |p| {
            p.eat_tokens(1);
            let id = p.try_id()?;
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected an identifier after `newtype`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let mut params = p.try_multi_with_bracket(
                &[Rule::comma("type parameter", |p| p.try_type_param())],
                (TokenKind::Lt, TokenKind::Gt),
            )?;
            let pre_clauses = p.try_clauses()?;
            params.extend(pre_clauses);

            if !p.eat_token(TokenKind::Eq) {
                return Err(ParseError::unexpected_token(
                    TokenKind::Eq,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let pub_span = if p.peek_next_token().kind == TokenKind::Pub {
                let s = p.next_token_span();
                p.eat_tokens(1);
                Some(s)
            } else {
                None
            };
            let type_expr = p.try_expr_without_extended_call()?;
            if type_expr == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a type expression after `=`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            if let Some(err) =
                p.check_non_block_extended_call_conflict(type_expr, "a `newtype` target", None)
            {
                return Err(err);
            }
            let post_clauses = p.try_clauses()?;
            params.extend(post_clauses);
            let repr_node = if let Some(ps) = pub_span {
                let expr_span = p.ast.get_span(type_expr).unwrap_or(ps);
                NodeBuilder::new(NodeKind::Pub, ps.to(expr_span))
                    .add_single_child(type_expr)
                    .build(&mut p.ast)
            } else {
                type_expr
            };

            Ok(NodeBuilder::new(NodeKind::NewtypeDef, p.current_span())
                .add_single_child(id)
                .add_multiple_children(params)
                .add_single_child(repr_node)
                .build(&mut p.ast))
        })
    }

    // template where id { item, ... }
    // template test id clauses block
    // template fn ...
    pub fn try_test_template(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Template.as_ref(), |p| {
            p.eat_tokens(1);
            if p.eat_token(TokenKind::Where) {
                let id = p.try_id()?;
                if id == 0 {
                    return Err(ParseError::invalid_syntax(
                        "`template where` requires a name".into(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                if !p.peek(TokenKind::LBrace.as_ref()) {
                    return Err(ParseError::unexpected_token(
                        TokenKind::LBrace,
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                let items = p.try_multi_with_bracket(
                    &[Rule::comma("where template clause", |p| {
                        p.try_where_template_item()
                    })],
                    (TokenKind::LBrace, TokenKind::RBrace),
                )?;
                if items.is_empty() {
                    return Err(ParseError::invalid_syntax(
                        "`template where` requires at least one clause item".into(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                return Ok(
                    NodeBuilder::new(NodeKind::WhereTemplateDef, p.current_span())
                        .add_single_child(id)
                        .add_multiple_children(items)
                        .build(&mut p.ast),
                );
            }
            if !p.eat_token(TokenKind::Test) {
                let declaration = p.try_statement_or_definition()?;
                let mut inner = declaration;
                while matches!(
                    p.ast.get_node_kind(inner),
                    Some(NodeKind::Attribute | NodeKind::AttributeSetTrue)
                ) {
                    inner = p.ast.get_children(inner)[1];
                }
                if p.ast.get_node_kind(inner) != Some(NodeKind::Function)
                    || p.ast.get_children(inner)[0] == 0
                {
                    return Err(ParseError::invalid_syntax(
                        "expected a function or test declaration after `template`".into(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                return Ok(
                    NodeBuilder::new(NodeKind::FunctionTemplateDef, p.current_span())
                        .add_single_child(declaration)
                        .build(&mut p.ast),
                );
            }
            let id = p.try_id()?;
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    "test template requires a name".into(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let clauses = p.try_clauses()?;
            if !p.peek(TokenKind::LBrace.as_ref()) {
                return Err(ParseError::invalid_syntax(
                    "expected test template body".into(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let body = p.try_block()?;
            Ok(
                NodeBuilder::new(NodeKind::TestTemplateDef, p.current_span())
                    .add_single_child(id)
                    .add_multiple_children(clauses)
                    .add_single_child(body)
                    .build(&mut p.ast),
            )
        })
    }

    // test id? block
    pub fn try_test(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Test.as_ref(), |p| {
            p.eat_tokens(1); // eat the 'test'
            let id = p.try_id()?;
            if p.eat_token(TokenKind::Use) {
                if id == 0 {
                    return Err(ParseError::invalid_syntax(
                        "test template instance requires a name".into(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                let template = p.try_expr_without_extended_call()?;
                if template == 0 || !p.peek(TokenKind::LBrace.as_ref()) {
                    return Err(ParseError::invalid_syntax(
                        "expected template expression and test body after `use`".into(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                let body = p.try_block()?;
                return Ok(
                    NodeBuilder::new(NodeKind::TestTemplateInstance, p.current_span())
                        .add_single_child(id)
                        .add_single_child(template)
                        .add_single_child(body)
                        .build(&mut p.ast),
                );
            }
            if !p.peek(TokenKind::LBrace.as_ref()) {
                return Err(ParseError::invalid_syntax(
                    "expected a block after `test` declaration".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            let block = p.try_block_with_rules(&[
                Rule::comma("property", |p| p.try_property()),
                Rule::semicolon("statement or definition", |p| {
                    p.try_statement_or_definition()
                }),
            ])?;
            Ok(NodeBuilder::new(NodeKind::TestDef, p.current_span())
                .add_single_child(id)
                .add_single_child(block)
                .build(&mut p.ast))
        })
    }

    // case id ((param*))? -> return_type clauses? ((= expr) | block)
    pub fn try_case(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(TokenKind::Case.as_ref(), |p| {
            p.eat_tokens(1); // eat the 'case'
            let id = p.try_id()?;
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected an identifier after `case`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let params = p.try_multi_with_bracket(
                &[Rule::comma("parameter", |p| p.try_param())],
                (TokenKind::LParen, TokenKind::RParen),
            )?;

            let return_type = p.try_return_type()?;
            if return_type == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a return type `-> ...` in `case` declaration".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            let clauses = p.try_clauses()?;

            if p.eat_token(TokenKind::Eq) {
                let expr = p.try_expr()?;
                if expr == 0 {
                    return Err(ParseError::invalid_syntax(
                        "expected an expression after `=`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                Ok(NodeBuilder::new(NodeKind::CaseDef, p.current_span())
                    .add_single_child(id)
                    .add_multiple_children(params)
                    .add_single_child(return_type)
                    .add_multiple_children(clauses)
                    .add_single_child(expr)
                    .build(&mut p.ast))
            } else if p.peek(TokenKind::LBrace.as_ref()) {
                let block = p.try_block_with_rules(&[
                    Rule::comma("property", |p| p.try_property()),
                    Rule::semicolon("statement or definition", |p| {
                        p.try_statement_or_definition()
                    }),
                ])?;

                Ok(NodeBuilder::new(NodeKind::CaseDef, p.current_span())
                    .add_single_child(id)
                    .add_multiple_children(params)
                    .add_single_child(return_type)
                    .add_multiple_children(clauses)
                    .add_single_child(block)
                    .build(&mut p.ast))
            } else if p.peek(TokenKind::Semi.as_ref()) {
                Ok(NodeBuilder::new(NodeKind::CaseDef, p.current_span())
                    .add_single_child(id)
                    .add_multiple_children(params)
                    .add_single_child(return_type)
                    .add_multiple_children(clauses)
                    .add_single_child(0)
                    .build(&mut p.ast))
            } else {
                Err(ParseError::invalid_syntax(
                    "Expected `=` followed by an expression, a block, or `;` after case declaration"
                        .to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ))
            }
        })
    }
}
