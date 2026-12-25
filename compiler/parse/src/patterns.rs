use super::basic::Rule;
use super::error::*;
use super::operators::get_pattern_op_info;
use super::parser::*;
use ast::*;
use lex::TokenKind;

// Endpoints may contain projections/applications, but lower-precedence
// propagation, alternatives and guards apply to the completed range.
const RANGE_ENDPOINT_PRECEDENCE: i32 = 41;

/// 模式选项，包含是否记录调用和优先级
#[derive(Debug, Clone, Copy)]
pub struct PatternOption {
    pub no_extended_call: bool,
    pub precedence: i32,
}

impl PatternOption {
    pub fn new() -> Self {
        Self {
            no_extended_call: false,
            precedence: 0,
        }
    }

    pub fn with_no_extended_call(mut self, no_extended_call: bool) -> Self {
        self.no_extended_call = no_extended_call;
        self
    }

    pub fn with_precedence(mut self, precedence: i32) -> Self {
        self.precedence = precedence;
        self
    }
}

impl Default for PatternOption {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser<'_> {
    #[inline]
    pub fn try_pattern(&mut self) -> ParseResult {
        self.try_pattern_with_option(PatternOption::default())
    }

    pub fn try_pattern_with_option(&mut self, option: PatternOption) -> ParseResult {
        self.scoped(|p| p.try_pattern_pratt(0, option))
    }

    /// Parse a pattern while disabling `extended_application_pattern`.
    pub fn try_pattern_without_extended_call(&mut self) -> ParseResult {
        self.scoped(|p| p.try_pattern_pratt(0, PatternOption::new().with_no_extended_call(true)))
    }

    // A member or a record payload after the matching diamond uses a type
    // expression as its constructor. A bare diamond still matches type inputs.
    // Look ahead without building speculative AST nodes or publishing binders.
    fn diamond_qualifies_constructor(&self, option: PatternOption) -> bool {
        let mut depth = 0usize;
        let mut group_depth = 0usize;
        for (index, token) in self.tokens.iter().enumerate().skip(self.cursor + 1) {
            match token.kind {
                TokenKind::LParen | TokenKind::LBrace | TokenKind::LBracket => group_depth += 1,
                TokenKind::RParen | TokenKind::RBrace | TokenKind::RBracket => {
                    let Some(next) = group_depth.checked_sub(1) else {
                        return false;
                    };
                    group_depth = next;
                }
                // Comparisons inside a grouped expression are local to that
                // group and cannot close (or open) the surrounding diamond.
                TokenKind::Lt if group_depth == 0 => depth += 1,
                TokenKind::Gt if group_depth == 0 => {
                    let Some(next) = depth.checked_sub(1) else {
                        return false;
                    };
                    depth = next;
                    if depth == 0 {
                        return self.tokens.get(index + 1).is_some_and(|token| {
                            token.kind == TokenKind::Dot
                                || token.kind == TokenKind::LParen
                                || token.kind == TokenKind::Lt
                                || (token.kind == TokenKind::LBrace && !option.no_extended_call)
                        });
                    }
                }
                TokenKind::Eof => return false,
                _ => {}
            }
        }
        false
    }

    pub fn try_pattern_pratt(&mut self, min_prec: i32, option: PatternOption) -> ParseResult {
        self.scoped(|p| {
            // 尝试解析前缀模式作为左操作数
            let mut current_left = match p.try_prefix_pattern(option)? {
                0 => return Ok(0),
                node => node,
            };

            if p.peek_next_token().kind == TokenKind::Id
                && matches!(
                    p.ast.get_node_kind(current_left),
                    Some(
                        NodeKind::Int
                            | NodeKind::Real
                            | NodeKind::Str
                            | NodeKind::StringConcat
                            | NodeKind::Char
                    )
                )
            {
                current_left = p.try_literal_extension_expr(current_left)?;
            }

            // 循环处理操作符和右操作数
            loop {
                let token = p.peek_next_token();
                if min_prec == 0
                    && let Some(err) = p.check_post_pattern_heuristics(current_left)
                {
                    return Err(err);
                }

                let op_info = get_pattern_op_info(token.kind);

                // 如果操作符无效或优先级太低，则退出循环
                if op_info.node_kind == NodeKind::Invalid || op_info.prec < min_prec {
                    break;
                }

                match p.try_postfix_pattern(token.kind, current_left, op_info.prec + 1, option) {
                    Ok(node) if node != 0 => {
                        let full = p.current_span();
                        if let Some(sp) = p.ast.get_span(node) {
                            p.ast.spans[node as usize] =
                                rustc_span::Span::new(sp.lo().min(full.lo()), sp.hi().max(full.hi()));
                        }
                        current_left = node;
                        p.check_pattern_parenthesization(current_left);
                    }
                    Err(ParseError::MeetPostExtendedCallStart) => {
                        // 如果遇到 MeetPostExtendedCallStart，跳过后缀模式处理
                        break;
                    }
                    Err(e) => return Err(e),

                    _ => {
                        let op_span = p.next_token_span();
                        let op_str = token.kind.lexme().trim();
                        // 消耗操作符标记
                        p.eat_tokens(1);

                        // 解析右操作数（递归调用，使用更高优先级）
                        let right = match p.try_pattern_pratt(op_info.prec + 1, option)? {
                            0 => {
                                let found = p.peek_next_token().kind;
                                return Err(
                                    ParseError::invalid_syntax(
                                        format!(
                                            "expected a right-hand pattern after `{op_str}`, but ran into {}",
                                            describe_token(found)
                                        ),
                                        found,
                                        p.next_token_span(),
                                    )
                                    .with_primary_label(format!(
                                        "expected a pattern here after `{op_str}`"
                                    ))
                                    .with_secondary_label(
                                        op_span,
                                        format!("`{op_str}` needs a right-hand pattern"),
                                    ),
                                );
                            }

                            node => node,
                        };

                        // 创建二元操作符节点
                        current_left = NodeBuilder::new(op_info.node_kind, p.current_span())
                            .add_single_child(current_left)
                            .add_single_child(right)
                            .build(&mut p.ast);
                        p.check_pattern_parenthesization(current_left);
                    }
                }
            }

            // 返回最终构建的模式
            Ok(current_left)
        })
    }

    pub fn try_prefix_pattern(&mut self, option: PatternOption) -> ParseResult {
        self.scoped(|p| {
            // Prefix notation in pattern position denotes BitVec segments,
            // not an ordinary Integer equality pattern.
            match p.peek_next_token().kind {
                TokenKind::IntBin | TokenKind::BitBinPrefix => {
                    return p.try_bit_vec_pattern(NodeKind::BitVecBinPattern);
                }
                TokenKind::IntOct | TokenKind::BitOctPrefix => {
                    return p.try_bit_vec_pattern(NodeKind::BitVecOctPattern);
                }
                TokenKind::IntHex | TokenKind::BitHexPrefix => {
                    return p.try_bit_vec_pattern(NodeKind::BitVecHexPattern);
                }
                _ => {}
            }

            let token = p.peek_next_token();
            let node = match token.kind {
                // 原子模式
                TokenKind::Int
                | TokenKind::Real
                | TokenKind::RealSci
                | TokenKind::Str
                | TokenKind::Char
                | TokenKind::Id
                | TokenKind::False
                | TokenKind::True
                | TokenKind::SelfCap
                | TokenKind::SelfLower
                | TokenKind::Underscore
                | TokenKind::Null => p.try_atomic(),

                TokenKind::Minus | TokenKind::SeparatedMinus(OpPostfix::EMPTY) => {
                    p.eat_tokens(1);
                    if !matches!(
                        p.peek_next_token().kind,
                        TokenKind::Int
                            | TokenKind::IntBin
                            | TokenKind::IntOct
                            | TokenKind::IntHex
                            | TokenKind::Real
                            | TokenKind::RealSci
                    ) {
                        return Err(ParseError::invalid_syntax(
                            "Expected a numeric literal after `-` in a pattern".into(),
                            p.peek_next_token().kind,
                            p.next_token_span(),
                        ));
                    }
                    let mut value = p.try_atomic()?;
                    if p.peek_next_token().kind == TokenKind::Id {
                        value = p.try_literal_extension_expr(value)?;
                    }
                    Ok(NodeBuilder::new(NodeKind::Negative, p.current_span())
                        .add_single_child(value)
                        .build(&mut p.ast))
                }
                TokenKind::Dot => p.try_range_to_or_symbol(option),
                TokenKind::LBracket => p.try_list_pattern(),
                TokenKind::LParen => p.try_tuple_pattern(),
                TokenKind::LBrace => p.try_record_pattern(option),
                TokenKind::Lt | TokenKind::SeparatedLt(OpPostfix::EMPTY) => {
                    p.try_pattern_from_expr()
                }

                TokenKind::Ref => {
                    p.eat_tokens(1);
                    let pattern = match p.try_pattern_with_option(option)? {
                        0 => {
                            return Err(ParseError::invalid_syntax(
                                "Expected a pattern after `ref`".to_string(),
                                p.peek_next_token().kind,
                                p.next_token_span(),
                            ));
                        }
                        node => node,
                    };
                    Ok(NodeBuilder::new(NodeKind::RefPattern, p.current_span())
                        .add_single_child(pattern)
                        .build(&mut p.ast))
                }

                TokenKind::Async => {
                    p.eat_tokens(1);
                    let pattern = match p.try_pattern_with_option(option)? {
                        0 => {
                            return Err(ParseError::invalid_syntax(
                                "Expected a pattern after `async`".to_string(),
                                p.peek_next_token().kind,
                                p.next_token_span(),
                            ));
                        }
                        node => node,
                    };
                    Ok(NodeBuilder::new(NodeKind::AsyncPattern, p.current_span())
                        .add_single_child(pattern)
                        .build(&mut p.ast))
                }

                TokenKind::Not => {
                    p.eat_tokens(1);
                    let pattern = match p.try_pattern_with_option(option)? {
                        0 => {
                            return Err(ParseError::invalid_syntax(
                                "Expected a pattern after `not`".to_string(),
                                p.peek_next_token().kind,
                                p.next_token_span(),
                            ));
                        }
                        node => node,
                    };
                    Ok(NodeBuilder::new(NodeKind::NotPattern, p.current_span())
                        .add_single_child(pattern)
                        .build(&mut p.ast))
                }

                TokenKind::Error => {
                    p.eat_tokens(1);
                    let pattern = match p.try_pattern_with_option(option)? {
                        0 => {
                            return Err(ParseError::invalid_syntax(
                                "Expected a pattern after `error`".to_string(),
                                p.peek_next_token().kind,
                                p.next_token_span(),
                            ));
                        }
                        node => node,
                    };
                    Ok(NodeBuilder::new(NodeKind::ErrorPattern, p.current_span())
                        .add_single_child(pattern)
                        .build(&mut p.ast))
                }

                TokenKind::Quote => {
                    p.eat_tokens(1);
                    let id = match p.try_id()? {
                        0 => {
                            return Err(ParseError::invalid_syntax(
                                "Expected an identifier after `'`".to_string(),
                                p.peek_next_token().kind,
                                p.next_token_span(),
                            ));
                        }
                        node => node,
                    };
                    Ok(
                        NodeBuilder::new(NodeKind::TypeBindPattern, p.current_span())
                            .add_single_child(id)
                            .build(&mut p.ast),
                    )
                }

                TokenKind::Tilde => p.try_pattern_splice(),
                _ => {
                    if let Some(err) = p.check_prefix_pattern_heuristics() {
                        return Err(err);
                    }
                    Ok(0)
                }
            }?;
            if node != 0 {
                p.check_pattern_parenthesization(node);
            }
            Ok(node)
        })
    }

    /// 尝试解析后缀模式
    pub fn try_postfix_pattern(
        &mut self,
        token_kind: TokenKind,
        left: NodeIndex,
        min_prec: i32,
        option: PatternOption,
    ) -> ParseResult {
        let option_ = option.clone();

        let node = self.scoped(|p| {
            match token_kind {
                TokenKind::LParen => {
                    // 模式调用
                    let nodes = p.try_multi_with_bracket(
                        &[Rule::comma("pattern", |p| p.try_pattern())],
                        (TokenKind::LParen, TokenKind::RParen),
                    )?;
                    Ok(
                        NodeBuilder::new(NodeKind::ApplicationPattern, p.current_span())
                            .add_single_child(left)
                            .add_multiple_children(nodes)
                            .build(&mut p.ast),
                    )
                }

                TokenKind::Lt => {
                    if p.diamond_qualifies_constructor(option) {
                        return p.try_diamond_call_expr(left);
                    }
                    // 钻石模式调用
                    let nodes = p.try_multi_with_bracket(
                        &[Rule::comma("type pattern argument", move |p| {
                            let named = p.try_named_type_pattern_arg(option)?;
                            if named != 0 {
                                Ok(named)
                            } else {
                                p.try_pattern()
                            }
                        })],
                        (TokenKind::Lt, TokenKind::Gt),
                    )?;
                    Ok(NodeBuilder::new(
                        NodeKind::NormalFormHeadApplicationPattern,
                        p.current_span(),
                    )
                    .add_single_child(left)
                    .add_multiple_children(nodes)
                    .build(&mut p.ast))
                }

                TokenKind::Dot => {
                    if p.peek(&[TokenKind::Dot, TokenKind::Star]) {
                        p.eat_tokens(2);
                        Ok(
                            NodeBuilder::new(NodeKind::ProjectionAllPath, p.current_span())
                                .add_single_child(left)
                                .build(&mut p.ast),
                        )
                    } else if p.peek(&[TokenKind::Dot, TokenKind::Dot]) {
                        p.eat_tokens(2);
                        if p.eat_token(TokenKind::Eq) {
                            let end =
                                match p.try_pattern_pratt(RANGE_ENDPOINT_PRECEDENCE, option_)? {
                                    0 => {
                                        return Err(ParseError::invalid_syntax(
                                            "Expected a pattern after `..=`".to_string(),
                                            p.peek_next_token().kind,
                                            p.next_token_span(),
                                        ));
                                    }
                                    node => node,
                                };
                            Ok(NodeBuilder::new(
                                NodeKind::RangeFromToInclusivePattern,
                                p.current_span(),
                            )
                            .add_single_child(left)
                            .add_single_child(end)
                            .build(&mut p.ast))
                        } else {
                            match p.try_pattern_pratt(RANGE_ENDPOINT_PRECEDENCE, option_)? {
                                0 => Ok(NodeBuilder::new(
                                    NodeKind::RangeFromPattern,
                                    p.current_span(),
                                )
                                .add_single_child(left)
                                .build(&mut p.ast)),
                                node => Ok(NodeBuilder::new(
                                    NodeKind::RangeFromToPattern,
                                    p.current_span(),
                                )
                                .add_single_child(left)
                                .add_single_child(node)
                                .build(&mut p.ast)),
                            }
                        }
                    } else {
                        p.eat_tokens(1);
                        let id = p.try_id()?;
                        if id == 0 {
                            return Err(ParseError::invalid_syntax(
                                "expected an identifier after `.` in pattern".to_string(),
                                p.peek_next_token().kind,
                                p.next_token_span(),
                            ));
                        }
                        Ok(NodeBuilder::new(NodeKind::Projection, p.current_span())
                            .add_single_child(left)
                            .add_single_child(id)
                            .build(&mut p.ast))
                    }
                }

                TokenKind::LBrace => {
                    // 记录调用模式
                    if option.no_extended_call {
                        return Err(ParseError::MeetPostExtendedCallStart);
                    }

                    let nodes = p.try_struct_pattern_fields(option)?;

                    Ok(
                        NodeBuilder::new(NodeKind::ExtendedApplicationPattern, p.current_span())
                            .add_single_child(left)
                            .add_multiple_children(nodes)
                            .build(&mut p.ast),
                    )
                }

                TokenKind::Handles => {
                    // `pattern handles expr` capability binding annotation
                    p.eat_tokens(1);
                    let mut cap_options = super::expressions::ExprOption::new()
                        .with_no_extended_call(option.no_extended_call);
                    cap_options.stop_at_do = true;
                    let cap_expr = match p.try_expr_with_option(cap_options)? {
                        0 => {
                            return Err(ParseError::invalid_syntax(
                                "Expected a capability expression after `handles`".to_string(),
                                p.peek_next_token().kind,
                                p.next_token_span(),
                            ));
                        }
                        node => node,
                    };
                    Ok(
                        NodeBuilder::new(NodeKind::HandlerBindPattern, p.current_span())
                            .add_single_child(left)
                            .add_single_child(cap_expr)
                            .build(&mut p.ast),
                    )
                }

                TokenKind::As => {
                    // as 绑定
                    p.eat_tokens(1);
                    let id = match p.try_id()? {
                        0 => {
                            return Err(ParseError::invalid_syntax(
                                "Expected an identifier after `as`".to_string(),
                                p.peek_next_token().kind,
                                p.next_token_span(),
                            ));
                        }
                        node => node,
                    };
                    Ok(NodeBuilder::new(NodeKind::AsBindPattern, p.current_span())
                        .add_single_child(left)
                        .add_single_child(id)
                        .build(&mut p.ast))
                }

                TokenKind::If => {
                    // if 守卫
                    p.eat_tokens(1);
                    // Inherit the surrounding brace boundary. Match arms and
                    // bindings may contain ordinary constructors/property
                    // calls in their guards; a condition followed by a body
                    // block still reserves that brace for the caller.
                    let mut guard_options = super::expressions::ExprOption::new()
                        .with_no_extended_call(option.no_extended_call);
                    guard_options.stop_at_do = true;
                    let guard = match p.try_expr_with_option(guard_options)? {
                        0 => {
                            return Err(ParseError::invalid_syntax(
                                "Expected an expression after `if`".to_string(),
                                p.peek_next_token().kind,
                                p.next_token_span(),
                            ));
                        }
                        node => node,
                    };
                    Ok(NodeBuilder::new(NodeKind::IfGuardPattern, p.current_span())
                        .add_single_child(left)
                        .add_single_child(guard)
                        .build(&mut p.ast))
                }

                TokenKind::And => {
                    // and-is 模式
                    p.eat_tokens(1);
                    let expr = match p.try_expr()? {
                        0 => {
                            return Err(ParseError::invalid_syntax(
                                "Expected an expression after `and`".to_string(),
                                p.peek_next_token().kind,
                                p.next_token_span(),
                            ));
                        }
                        node => node,
                    };

                    if !p.eat_token(TokenKind::Is) {
                        return Err(ParseError::invalid_syntax(
                            "Missing 'is' after 'and'".to_string(),
                            p.peek_next_token().kind,
                            p.next_token_span(),
                        ));
                    }

                    let pattern = match p.try_pattern_pratt(min_prec, option)? {
                        0 => {
                            return Err(ParseError::invalid_syntax(
                                "Expected a pattern after `is`".to_string(),
                                p.peek_next_token().kind,
                                p.next_token_span(),
                            ));
                        }
                        node => node,
                    };

                    Ok(NodeBuilder::new(NodeKind::AndIsPattern, p.current_span())
                        .add_single_child(left)
                        .add_single_child(expr)
                        .add_single_child(pattern)
                        .build(&mut p.ast))
                }

                TokenKind::Question => {
                    // optional some 模式
                    p.eat_tokens(1);
                    Ok(
                        NodeBuilder::new(NodeKind::OptionSomePattern, p.current_span())
                            .add_single_child(left)
                            .build(&mut p.ast),
                    )
                }

                TokenKind::Bang => {
                    // 错误 ok 模式
                    p.eat_tokens(1);
                    Ok(NodeBuilder::new(NodeKind::ErrorOkPattern, p.current_span())
                        .add_single_child(left)
                        .build(&mut p.ast))
                }

                _ => Ok(0),
            }
        })?;
        if node != 0 {
            self.include_left_span(left, node);
        }
        Ok(node)
    }

    /// Parse a bit vector pattern.
    /// bit_vec_*_pattern -> 0b/0o/0x (id | integer | (pattern: expr) | <expr>)+
    /// Returns a MultiChildren node whose children are the segments.
    fn try_bit_vec_pattern(&mut self, kind: NodeKind) -> ParseResult {
        self.scoped(|p| {
            let mut segments = Vec::new();

            // First segment is the initial integer literal (e.g., 0b1110)
            if matches!(
                p.peek_next_token().kind,
                TokenKind::BitBinPrefix | TokenKind::BitOctPrefix | TokenKind::BitHexPrefix
            ) {
                p.eat_tokens(1);
            } else {
                let first = NodeBuilder::new(NodeKind::Int, p.next_token_span()).build(&mut p.ast);
                p.eat_tokens(1);
                segments.push(first);
            }

            // Parse additional literal, typed-pattern and computed segments.
            loop {
                let next = p.peek_next_token();
                match next.kind {
                    // Another integer literal segment (e.g., 10 in 0b1110 10)
                    TokenKind::Id => {
                        segments.push(p.try_id()?);
                    }
                    TokenKind::Int => {
                        let seg =
                            NodeBuilder::new(NodeKind::Int, p.next_token_span()).build(&mut p.ast);
                        p.eat_tokens(1);
                        segments.push(seg);
                    }
                    // (pattern: expr) — a typed bit segment
                    TokenKind::LParen => {
                        let seg = p.scoped(|p2| {
                            p2.eat_tokens(1); // eat '('
                            let id = p2.try_pattern()?;
                            if id == 0 {
                                return Err(ParseError::invalid_syntax(
                                    "Expected pattern in bit vector field".to_string(),
                                    p2.peek_next_token().kind,
                                    p2.next_token_span(),
                                ));
                            }
                            if !p2.eat_token(TokenKind::Colon) {
                                return Err(ParseError::unexpected_token(
                                    TokenKind::Colon,
                                    p2.peek_next_token().kind,
                                    p2.next_token_span(),
                                ));
                            }
                            let ty = p2.try_expr()?;
                            if ty == 0 {
                                return Err(ParseError::invalid_syntax(
                                    "Expected type expression in bit vector field".to_string(),
                                    p2.peek_next_token().kind,
                                    p2.next_token_span(),
                                ));
                            }
                            if !p2.eat_token(TokenKind::RParen) {
                                return Err(ParseError::unexpected_token(
                                    TokenKind::RParen,
                                    p2.peek_next_token().kind,
                                    p2.next_token_span(),
                                ));
                            }
                            // Preserve both the complete subpattern and its type expression.
                            Ok(
                                NodeBuilder::new(NodeKind::TypeBoundDeclClause, p2.current_span())
                                    .add_single_child(id)
                                    .add_single_child(ty)
                                    .build(&mut p2.ast),
                            )
                        })?;
                        segments.push(seg);
                    }
                    // <expr> — computed bit field
                    TokenKind::Lt | TokenKind::SeparatedLt(OpPostfix::EMPTY) => {
                        let seg = p.scoped(|p2| {
                            p2.eat_tokens(1); // eat ' < '
                            let mut option = super::expressions::ExprOption::new();
                            option.stop_at_pattern_gt = true;
                            let expr = p2.try_expr_with_option(option)?;
                            if expr == 0 {
                                return Err(ParseError::invalid_syntax(
                                    "Expected expression in bit vector computed field".to_string(),
                                    p2.peek_next_token().kind,
                                    p2.next_token_span(),
                                ));
                            }
                            if !p2.eat_token(TokenKind::SeparatedGt(OpPostfix::EMPTY))
                                && !p2.eat_token(TokenKind::Gt)
                            {
                                return Err(ParseError::unexpected_token(
                                    TokenKind::SeparatedGt(OpPostfix::EMPTY),
                                    p2.peek_next_token().kind,
                                    p2.next_token_span(),
                                ));
                            }
                            // Wrap in ExprAsPattern
                            Ok(NodeBuilder::new(NodeKind::ExprAsPattern, p2.current_span())
                                .add_single_child(expr)
                                .build(&mut p2.ast))
                        })?;
                        segments.push(seg);
                    }
                    _ => break,
                }
            }

            if segments.is_empty() {
                return Err(ParseError::invalid_syntax(
                    "expected at least one bit-vector segment".into(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            Ok(NodeBuilder::new(kind, p.current_span())
                .add_multiple_children(segments)
                .build(&mut p.ast))
        })
    }

    /// 尝试解析从表达式构建的模式 `<expr>` 或 `< expr >`
    fn try_pattern_from_expr(&mut self) -> ParseResult {
        self.scoped(|p| {
            if !p.eat_token(TokenKind::SeparatedLt(OpPostfix::EMPTY)) && !p.eat_token(TokenKind::Lt)
            {
                return Ok(0);
            }

            let mut option = super::expressions::ExprOption::new();
            option.stop_at_pattern_gt = true;
            let expr = match p.try_expr_with_option(option)? {
                0 => {
                    return Err(ParseError::invalid_syntax(
                        "Expected an expression after `<`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                node => node,
            };

            if !p.eat_token(TokenKind::SeparatedGt(OpPostfix::EMPTY)) && !p.eat_token(TokenKind::Gt)
            {
                return Err(ParseError::invalid_syntax(
                    "Expected `>` after expression".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }

            Ok(NodeBuilder::new(NodeKind::ExprAsPattern, p.current_span())
                .add_single_child(expr)
                .build(&mut p.ast))
        })
    }

    /// 尝试解析范围到模式或符号 (..pattern 或 ..=pattern)
    fn try_range_to_or_symbol(&mut self, option: PatternOption) -> ParseResult {
        self.scoped(|p| {
            if p.peek(&[TokenKind::Dot, TokenKind::Dot, TokenKind::Eq]) {
                p.eat_tokens(3); // 消耗 "..="
                let end = match p.try_pattern_pratt(RANGE_ENDPOINT_PRECEDENCE, option)? {
                    0 => {
                        return Err(ParseError::invalid_syntax(
                            "Expected a pattern after `..=`".to_string(),
                            p.peek_next_token().kind,
                            p.next_token_span(),
                        ));
                    }
                    node => node,
                };
                Ok(
                    NodeBuilder::new(NodeKind::RangeToInclusivePattern, p.current_span())
                        .add_single_child(end)
                        .build(&mut p.ast),
                )
            } else if p.peek(&[TokenKind::Dot, TokenKind::Dot]) {
                p.eat_tokens(2); // 消耗 ".."
                let end = match p.try_pattern_pratt(RANGE_ENDPOINT_PRECEDENCE, option)? {
                    0 => {
                        return Ok(NodeBuilder::new(NodeKind::RangeFull, p.current_span())
                            .build(&mut p.ast));
                    }
                    node => node,
                };
                Ok(NodeBuilder::new(NodeKind::RangeToPattern, p.current_span())
                    .add_single_child(end)
                    .build(&mut p.ast))
            } else {
                // 尝试解析符号
                p.try_symbol()
            }
        })
    }

    /// Parses a named type-pattern argument: `.name = pattern` (Flurry named clause syntax)
    /// or `name: pattern` (property pattern syntax).
    fn try_named_type_pattern_arg(&mut self, option: PatternOption) -> ParseResult {
        if self.peek(&[TokenKind::Dot, TokenKind::Id, TokenKind::Eq]) {
            return self.scoped(|p| {
                p.eat_tokens(1); // consume `.`
                let id = match p.try_id()? {
                    0 => {
                        return Err(ParseError::invalid_syntax(
                            "Expected an identifier after `.`".to_string(),
                            p.peek_next_token().kind,
                            p.next_token_span(),
                        ));
                    }
                    node => node,
                };
                p.eat_tokens(1); // consume `=`
                let pattern = match p.try_pattern_with_option(option)? {
                    0 => {
                        return Err(ParseError::invalid_syntax(
                            "Expected a pattern after `=`".to_string(),
                            p.peek_next_token().kind,
                            p.next_token_span(),
                        ));
                    }
                    node => node,
                };
                Ok(
                    NodeBuilder::new(NodeKind::PropertyPattern, p.current_span())
                        .add_single_child(id)
                        .add_single_child(pattern)
                        .build(&mut p.ast),
                )
            });
        }
        self.try_property_pattern(option)
    }

    /// 尝试解析属性模式 (id: pattern)
    fn try_property_pattern(&mut self, option: PatternOption) -> ParseResult {
        self.scoped(|p| {
            if !p.peek(&[TokenKind::Id, TokenKind::Colon]) {
                return Ok(0);
            }

            let id = match p.try_id()? {
                0 => {
                    return Err(ParseError::invalid_syntax(
                        "Expected an identifier".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                node => node,
            };

            p.eat_tokens(1); // 消耗冒号

            let pattern = match p.try_pattern_with_option(option)? {
                0 => {
                    return Err(ParseError::invalid_syntax(
                        "Expected a pattern after `:`".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    ));
                }
                node => node,
            };

            Ok(
                NodeBuilder::new(NodeKind::PropertyPattern, p.current_span())
                    .add_single_child(id)
                    .add_single_child(pattern)
                    .build(&mut p.ast),
            )
        })
    }

    fn try_struct_pattern_fields(
        &mut self,
        option: PatternOption,
    ) -> Result<Vec<NodeIndex>, ParseError> {
        self.scoped_with_expected_prefix(&[TokenKind::LBrace], |p| {
            let open_span = p.next_token_span();
            p.eat_tokens(1);
            let mut nodes = Vec::new();
            let mut saw_rest = false;
            loop {
                if p.eat_token(TokenKind::RBrace) {
                    break;
                }
                if p.peek(&[TokenKind::Dot, TokenKind::Dot, TokenKind::Dot]) {
                    let rest_node = p.scoped(|p2| {
                        let rest_span = p2.next_token_span();
                        p2.eat_tokens(3);
                        if saw_rest {
                            return Err(ParseError::invalid_syntax(
                                "duplicate `...` in struct or record pattern".to_string(),
                                p2.peek_next_token().kind,
                                rest_span,
                            ));
                        }
                        Ok(
                            NodeBuilder::new(NodeKind::StructRestPattern, p2.current_span())
                                .build(&mut p2.ast),
                        )
                    })?;
                    saw_rest = true;
                    nodes.push(rest_node);
                } else if p.peek(&[TokenKind::Dot, TokenKind::Dot]) {
                    return Err(ParseError::invalid_syntax(
                        "use `...` (three dots) instead of `..` to ignore remaining fields in struct or record patterns".to_string(),
                        TokenKind::Dot,
                        p.next_token_span(),
                    ));
                } else {
                    if saw_rest {
                        return Err(ParseError::invalid_syntax(
                            "struct or record rest pattern `...` must be the last entry"
                                .to_string(),
                            p.peek_next_token().kind,
                            p.next_token_span(),
                        ));
                    }
                    let entry = p.try_property_pattern(option)?;
                    let entry = if entry != 0 { entry } else { p.try_id()? };
                    if entry == 0 {
                        let found = p.peek_next_token().kind;
                        return Err(ParseError::invalid_syntax(
                            format!(
                                "expected struct field pattern, `...`, or `}}`, found {}",
                                describe_token(found)
                            ),
                            found,
                            p.next_token_span(),
                        )
                        .with_secondary_label(open_span, "this `{` was opened here"));
                    }
                    nodes.push(entry);
                }
                if p.eat_token(TokenKind::Comma) {
                    continue;
                }
                if p.eat_token(TokenKind::RBrace) {
                    break;
                }
                let found = p.peek_next_token().kind;
                return Err(ParseError::unexpected_token(
                    TokenKind::RBrace,
                    found,
                    p.next_token_span(),
                )
                .with_secondary_label(open_span, "this `{` was opened here"));
            }
            Ok(nodes)
        })
    }

    /// 尝试解析记录模式 {props}
    fn try_record_pattern(&mut self, option: PatternOption) -> ParseResult {
        self.scoped_with_expected_prefix(&[TokenKind::LBrace], |p| {
            let nodes = p.try_struct_pattern_fields(option)?;

            Ok(NodeBuilder::new(NodeKind::StructPattern, p.current_span())
                .add_multiple_children(nodes)
                .build(&mut p.ast))
        })
    }

    /// Try parse list rest pattern: `...id` or `..._`.
    fn try_list_rest_pattern(&mut self) -> ParseResult {
        self.scoped(|p| {
            if !p.peek(&[TokenKind::Dot, TokenKind::Dot, TokenKind::Dot]) {
                return Ok(0);
            }
            p.eat_tokens(3); // consume '...'
            let id = if p.peek(&[TokenKind::Underscore]) {
                let span = p.next_token_span();
                p.eat_tokens(1);
                NodeBuilder::new(NodeKind::Wildcard, span).build(&mut p.ast)
            } else {
                p.try_id()?
            };
            if id == 0 {
                return Err(ParseError::invalid_syntax(
                    "Expected an identifier or `_` after `...` in list rest pattern".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                ));
            }
            Ok(
                NodeBuilder::new(NodeKind::ListRestPattern, p.current_span())
                    .add_single_child(id)
                    .build(&mut p.ast),
            )
        })
    }

    /// Try parse list pattern: `[pattern*]`
    fn try_list_pattern(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(&[TokenKind::LBracket], |p| {
            let nodes = p.try_multi_with_bracket(
                &[
                    Rule::comma("list rest pattern", |p| p.try_list_rest_pattern()),
                    Rule::comma("pattern", |p| p.try_pattern()),
                ],
                (TokenKind::LBracket, TokenKind::RBracket),
            )?;

            Ok(NodeBuilder::new(NodeKind::ListPattern, p.current_span())
                .add_multiple_children(nodes)
                .build(&mut p.ast))
        })
    }

    /// 尝试解析元组模式 (items)
    fn try_tuple_pattern(&mut self) -> ParseResult {
        self.scoped_with_expected_prefix(&[TokenKind::LParen], |p| {
            let open_span = p.next_token_span();
            p.eat_tokens(1);
            if p.eat_token(TokenKind::RParen) {
                return Ok(NodeBuilder::new(NodeKind::Unit, p.current_span()).build(&mut p.ast));
            }
            let first = p.try_pattern()?;
            if first == 0 {
                return Err(ParseError::invalid_syntax(
                    "expected a pattern or `)` inside `(...)`".to_string(),
                    p.peek_next_token().kind,
                    p.next_token_span(),
                )
                .with_secondary_label(open_span, "this `(` was opened here"));
            }
            if p.eat_token(TokenKind::RParen) {
                p.mark_parenthesized(first);
                return Ok(first);
            }
            if p.eat_token(TokenKind::Colon) {
                let ty = p.try_expr()?;
                if ty == 0 {
                    return Err(ParseError::invalid_syntax(
                        "Expected type expression in typed pattern".to_string(),
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    )
                    .with_secondary_label(open_span, "this `(` was opened here"));
                }
                if !p.eat_token(TokenKind::RParen) {
                    return Err(ParseError::unexpected_token(
                        TokenKind::RParen,
                        p.peek_next_token().kind,
                        p.next_token_span(),
                    )
                    .with_secondary_label(open_span, "this `(` was opened here"));
                }
                return Ok(
                    NodeBuilder::new(NodeKind::TypeBoundDeclClause, p.current_span())
                        .add_single_child(first)
                        .add_single_child(ty)
                        .build(&mut p.ast),
                );
            }
            if !p.eat_token(TokenKind::Comma) {
                return Err(ParseError::unexpected_token(
                    TokenKind::Comma,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                )
                .with_secondary_label(open_span, "this `(` was opened here"));
            }
            let mut nodes = vec![first];
            nodes.extend(p.try_multi(&[Rule::comma("pattern", |p| p.try_pattern())])?);
            if !p.eat_token(TokenKind::RParen) {
                return Err(ParseError::unexpected_token(
                    TokenKind::RParen,
                    p.peek_next_token().kind,
                    p.next_token_span(),
                )
                .with_secondary_label(open_span, "this `(` was opened here"));
            }
            Ok(NodeBuilder::new(NodeKind::TuplePattern, p.current_span())
                .add_multiple_children(nodes)
                .build(&mut p.ast))
        })
    }
}
