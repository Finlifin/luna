use diagnostic::DiagnosticContext;
use lex::TokenKind;
use macro_expander::peg::{
    ParsedPegNode, ParsedPegTree, PegArgValue, PegExpr, PegParamShape, PegRule,
    parse_and_validate_peg_grammar_str,
};
use macro_expander::provenance::{MacroToken, TokenSpacing};
use macro_expander::registry::{
    AstNodeKind, ExpansionContext, MacroDescriptor, MacroExecutor, MacroId, MacroInputMode,
    MacroRegistry, MacroVisibility,
};
use macro_expander::{
    AstArgValue, ExpandedFile, MacroBudget, MacroError, MacroErrorKind, expand_source_file,
    expand_source_file_with_context, scan_referenced_macro_roots,
};
use parse::parser::Parser;
use rustc_span::source_map::FilePathMapping;
use rustc_span::{DUMMY_SP, FileName, SourceMap, Span};
use std::collections::BTreeMap;

fn expand_builtins(src: &str) -> Result<ExpandedFile, MacroError> {
    let sm = SourceMap::new(FilePathMapping::empty());
    let sf = sm.new_source_file(FileName::Custom("peg_macro_def.fl".into()), src.to_string());
    let mut budget = MacroBudget::default();
    let (expanded, lex_errors) = expand_source_file(&sm, &sf, &mut budget)?;
    assert!(
        lex_errors.is_empty(),
        "unexpected lex errors: {lex_errors:?}"
    );
    Ok(expanded)
}

fn expand_with_ctx(
    src: &str,
    ctx: &mut ExpansionContext<'_>,
    budget: &mut MacroBudget,
) -> Result<ExpandedFile, MacroError> {
    let sm = SourceMap::new(FilePathMapping::empty());
    let sf = sm.new_source_file(
        FileName::Custom("peg_macro_call.fl".into()),
        src.to_string(),
    );
    let (expanded, lex_errors) = expand_source_file_with_context(&sm, &sf, ctx, budget)?;
    assert!(
        lex_errors.is_empty(),
        "unexpected lex errors: {lex_errors:?}"
    );
    Ok(expanded)
}

#[derive(Default)]
struct RecordingPegExecutor {
    calls: Vec<(String, PegArgValue)>,
    return_map: BTreeMap<String, Vec<MacroToken>>,
}

impl MacroExecutor for RecordingPegExecutor {
    fn execute_raw_source(
        &mut self,
        descriptor: &MacroDescriptor,
        _raw_source: &str,
        call_site: Span,
        _budget: &mut MacroBudget,
    ) -> Result<Vec<MacroToken>, MacroError> {
        Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("unexpected raw macro `{}`", descriptor.full_path()),
            call_site,
        ))
    }

    fn execute_tokens(
        &mut self,
        descriptor: &MacroDescriptor,
        _input_tokens: &[MacroToken],
        call_site: Span,
        _budget: &mut MacroBudget,
    ) -> Result<Vec<MacroToken>, MacroError> {
        Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("unexpected token macro `{}`", descriptor.full_path()),
            call_site,
        ))
    }

    fn execute_ast(
        &mut self,
        descriptor: &MacroDescriptor,
        _args: &[AstArgValue],
        call_site: Span,
        _budget: &mut MacroBudget,
    ) -> Result<Vec<MacroToken>, MacroError> {
        Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("unexpected AST macro `{}`", descriptor.full_path()),
            call_site,
        ))
    }

    fn execute_peg(
        &mut self,
        descriptor: &MacroDescriptor,
        arg: &PegArgValue,
        call_site: Span,
        _budget: &mut MacroBudget,
    ) -> Result<Vec<MacroToken>, MacroError> {
        let name = descriptor
            .canonical_path
            .last()
            .cloned()
            .unwrap_or_default();
        self.calls.push((name.clone(), arg.clone()));

        if name == "infinite" {
            return Ok(vec![
                MacroToken::new(TokenKind::At, "@", call_site, TokenSpacing::Joint, None),
                MacroToken::new(
                    TokenKind::Id,
                    "scripts",
                    call_site,
                    TokenSpacing::Joint,
                    None,
                ),
                MacroToken::new(TokenKind::Dot, ".", call_site, TokenSpacing::Joint, None),
                MacroToken::new(
                    TokenKind::Id,
                    "infinite",
                    call_site,
                    TokenSpacing::Alone,
                    None,
                ),
                MacroToken::new(TokenKind::LBrace, "{", call_site, TokenSpacing::Alone, None),
                MacroToken::new(TokenKind::Id, "x", call_site, TokenSpacing::Alone, None),
                MacroToken::new(TokenKind::RBrace, "}", call_site, TokenSpacing::Alone, None),
            ]);
        }

        if let Some(tokens) = self.return_map.get(&name) {
            return Ok(tokens.clone());
        }

        Ok(vec![MacroToken::new(
            TokenKind::Int,
            "0",
            call_site,
            TokenSpacing::Alone,
            None,
        )])
    }
}

fn register_peg_macro(
    reg: &mut MacroRegistry,
    local: u32,
    name: &str,
    grammar_src: &str,
    param_shape: PegParamShape,
) {
    let grammar = parse_and_validate_peg_grammar_str(grammar_src).expect("valid test grammar");
    assert!(
        grammar.supports_param_shape(param_shape),
        "grammar `{grammar_src}` does not support {param_shape}"
    );
    reg.register(MacroDescriptor {
        id: MacroId { package: 10, local },
        canonical_path: vec!["scripts".into(), name.into()],
        package: 10,
        module_path: vec!["scripts".into()],
        vis: MacroVisibility::Public,
        def_site: None,
        mode: MacroInputMode::Peg {
            grammar,
            param_shape,
        },
    });
}

#[test]
fn define_macro2_is_not_a_compiler_hardcoded_builtin_and_peg_grammar_roundtrips() {
    // GAP-01-27: `@define_macro2` is no longer a compiler-hardcoded built-in special-case;
    // Mode 2 macros are declared with the general `^attrs.macros.peg(...)` attribute.
    let refs = scan_referenced_macro_roots(
        r#"
        @use meta.macros.*;
        const statements = @define_macro2 {
            Entry -> FlurryExtendedStatement*;
            fn(body: Repetition<FlurryExtendedStatement>) -> TokenBuffer { {{ $body }} }
        };
        "#,
    );
    assert!(refs.has_non_builtin_macros);

    let refs_qual = scan_referenced_macro_roots(
        r#"
        const s = @meta.macros.define_macro2 {
            Entry -> FlurryExpr;
            fn(e: FlurryExpr) -> TokenBuffer { {{ $e }} }
        }
        "#,
    );
    assert!(refs_qual.has_non_builtin_macros);

    let reg = MacroRegistry::with_builtins();
    assert!(
        reg.lookup_path(&["meta".into(), "macros".into(), "define_macro2".into()])
            .is_none(),
        "compiler registry must not hardcode meta.macros.define_macro2"
    );

    let err_import = expand_builtins(
        r#"@use meta.macros.*; const m = @define_macro2 { Entry -> "x"; fn(n: PegNode) -> TokenBuffer { {{ 1 }} } };"#,
    )
    .unwrap_err();
    assert_eq!(err_import.kind, MacroErrorKind::InvalidMacroImport);

    let err_qual = expand_builtins(
        r#"const m = @meta.macros.define_macro2 { Entry -> "x"; fn(n: PegNode) -> TokenBuffer { {{ 1 }} } };"#,
    )
    .unwrap_err();
    assert_eq!(err_qual.kind, MacroErrorKind::UndefinedMacro);
    assert_eq!(err_qual.kind.error_code(), 3008);

    // General attribute-based Mode 2 declaration passes through macro expansion untouched and parses cleanly.
    let attr_src = r#"
^attrs.macros.peg("Entry -> FlurryExtendedStatement*;")
pub comptime fn statements(body: meta.ast.Repetition<meta.ast.FlurryExtendedStatement>) -> meta.ast.TokenBuffer {
    {{ $body }}
}
"#;
    let expanded = expand_builtins(attr_src).expect("attribute-based Mode 2 macro expands cleanly");
    assert!(!expanded.expanded);
    let sm = SourceMap::new(FilePathMapping::empty());
    let _sf = sm.new_source_file(FileName::Custom("mode2_attr.fl".into()), attr_src.into());
    let diag = DiagnosticContext::new_silent(&sm);
    let mut parser = Parser::new(&sm, expanded.tokens, expanded.symbols, expanded.start_pos);
    assert!(parser.parse(&diag) && !diag.has_errors());
    parser.finalize().validate_structure().expect("valid AST");

    // Canonical grammar round-trips cleanly through `to_source`.
    let g = parse_and_validate_peg_grammar_str(
        r#"
        Entry -> "(" ~ Entry ~ ")" | Step*;
        Step -> ("inc" ~ FlurryIdent ~ .semi) | (!"end" ~ .id ~ FlurryExpr);
        "#,
    )
    .unwrap();
    let canonical = g.to_source();
    let reparsed = parse_and_validate_peg_grammar_str(&canonical).unwrap();
    assert_eq!(g.rules.len(), reparsed.rules.len());
    for (a, b) in g.rules.iter().zip(reparsed.rules.iter()) {
        assert_eq!(a.name, b.name);
        assert_eq!(a.expr, b.expr);
    }
}

#[test]
fn peg_static_validator_rejects_invalid_and_left_recursive_grammars_and_enforces_depth_limit() {
    let bad_grammars = [
        // Missing Entry
        r#"Step -> FlurryIdent;"#,
        // Duplicate rule
        r#"Entry -> "a"; Entry -> "b";"#,
        // Collides with built-in Flurry AST nonterminal
        r#"Entry -> FlurryExpr; FlurryExpr -> "x";"#,
        // Undefined rule ref
        r#"Entry -> Missing;"#,
        // Direct left recursion
        r#"Entry -> Entry | "x";"#,
        // Indirect left recursion
        r#"Entry -> A; A -> B; B -> Entry | "z";"#,
        // Nullable-prefixed left recursion (`Opt` is optional)
        r#"Entry -> Opt ~ Entry | "z"; Opt -> "a"?;"#,
        // ZeroOrMore-prefixed left recursion
        r#"Entry -> "a"* ~ Entry | "z";"#,
        // Empty string literal matcher
        r#"Entry -> "";"#,
        // Unknown token kind symbol
        r#"Entry -> .nonexistent_tok;"#,
    ];
    for (idx, grammar_src) in bad_grammars.iter().enumerate() {
        let err = parse_and_validate_peg_grammar_str(grammar_src).unwrap_err();
        assert_eq!(
            err.kind,
            MacroErrorKind::PegGrammarError,
            "case #{idx} wrong kind: {err}"
        );
        assert_eq!(err.kind.error_code(), 3013);
    }

    // Guarded recursion (`"(" ~ Entry ~ ")"` and `"+"+ ~ Entry`) MUST be allowed!
    assert!(
        parse_and_validate_peg_grammar_str(
            r#"
            Entry -> "(" ~ Entry ~ ")" | "a"+ ~ Entry | "x";
            "#,
        )
        .is_ok()
    );

    // ROB-01-02: Deep non-left-recursive nesting triggers DepthExceeded instead of stack overflow.
    let mut reg = MacroRegistry::with_builtins();
    register_peg_macro(
        &mut reg,
        99,
        "nest",
        r#"Entry -> "(" ~ Entry ~ ")" | "x";"#,
        PegParamShape::PegNode,
    );
    let nesting = macro_expander::peg::MAX_PEG_DEPTH + 10;
    let deep_input = format!(
        "@scripts.nest {{ {}x{} }}",
        "(".repeat(nesting),
        ")".repeat(nesting)
    );
    let mut exec = RecordingPegExecutor::default();
    let mut ctx = ExpansionContext {
        current_package: 0,
        current_module_path: vec![],
        registry: &reg,
        executor: Some(&mut exec),
    };
    let mut budget = MacroBudget::default();
    let err = expand_with_ctx(&deep_input, &mut ctx, &mut budget).unwrap_err();
    assert_eq!(err.kind, MacroErrorKind::DepthExceeded);
}

#[test]
fn mode2_packrat_evaluates_choice_lookahead_nullable_repetition_and_projections() {
    let mut reg = MacroRegistry::with_builtins();
    register_peg_macro(
        &mut reg,
        1,
        "statements",
        "Entry -> FlurryExtendedStatement*;",
        PegParamShape::Repetition(AstNodeKind::FlurryExtendedStatement),
    );
    register_peg_macro(
        &mut reg,
        2,
        "dsl",
        r#"
        Entry -> Step*;
        Step -> ("inc" ~ FlurryIdent ~ ";") | ("set" ~ FlurryIdent ~ "=" ~ FlurryExpr ~ ";");
        "#,
        PegParamShape::PegNode,
    );
    register_peg_macro(
        &mut reg,
        3,
        "ordered",
        r#"
        Entry -> (&"special" ~ "special" ~ .id) | ("special" ~ FlurryLiteral) | (!"special" ~ FlurryIdent ~ FlurryLiteral);
        "#,
        PegParamShape::PegNode,
    );
    register_peg_macro(
        &mut reg,
        4,
        "opt_expr",
        "Entry -> FlurryExpr?;",
        PegParamShape::Optional(AstNodeKind::FlurryExpr),
    );
    register_peg_macro(
        &mut reg,
        5,
        "one_expr",
        "Entry -> FlurryExpr;",
        PegParamShape::Single(AstNodeKind::FlurryExpr),
    );
    register_peg_macro(
        &mut reg,
        6,
        "nullable_star",
        r#"
        Entry -> ("opt"?)* ~ FlurryIdent;
        "#,
        PegParamShape::PegNode,
    );
    // Exponential backtracking without packrat memoization: A -> "a" ~ A ~ "b" | "a" ~ A ~ "c" | "x"
    register_peg_macro(
        &mut reg,
        7,
        "packrat",
        r#"
        Entry -> ("a" ~ Entry ~ "b") | ("a" ~ Entry ~ "c") | "x";
        "#,
        PegParamShape::PegNode,
    );

    let mut exec = RecordingPegExecutor::default();
    let mut ctx = ExpansionContext {
        current_package: 0,
        current_module_path: vec![],
        registry: &reg,
        executor: Some(&mut exec),
    };
    let mut budget = MacroBudget::default();

    let src = r#"
@use scripts.*;
const S0 = @statements {};
const S2 = @statements { let a = 1; fn f() -> i32 { 2 } };
const D = @dsl { inc x; set y = 1 + 2; };
const P1 = @ordered { special alpha };
const P2 = @ordered { special 42 };
const P3 = @ordered { normal 99 };
const O0 = @opt_expr {};
const O1 = @opt_expr { 10 + 20 };
const ONE = @one_expr { 1 + 2 };
const N = @nullable_star { opt foo };
const PK = @packrat { a a a a a a a a a a a a x c c c c c c c c c c c c };
"#;
    let expanded = expand_with_ctx(src, &mut ctx, &mut budget).expect("all Mode 2 calls pass");
    assert!(expanded.expanded);
    assert_eq!(exec.calls.len(), 11);

    // 1. Repetition<FlurryExtendedStatement> empty vs 2 statements
    assert!(matches!(&exec.calls[0].1, PegArgValue::Repetition(v) if v.is_empty()));
    let PegArgValue::Repetition(s2) = &exec.calls[1].1 else {
        panic!("expected Repetition");
    };
    assert_eq!(s2.len(), 2);
    assert_eq!(s2[0].nodes[s2[0].root].kind, "let_decl");
    assert_eq!(s2[1].nodes[s2[1].root].kind, "function");

    // 2. PegNode tree for `@dsl { inc x; set y = 1 + 2; }`
    let PegArgValue::PegNode(dsl_tree) = &exec.calls[2].1 else {
        panic!("expected PegNode");
    };
    let root = &dsl_tree.nodes[dsl_tree.root];
    assert_eq!(root.rule, "Entry");
    assert_eq!(root.children.len(), 2);
    let step0 = &dsl_tree.nodes[root.children[0]];
    assert_eq!(step0.rule, "Step");
    assert_eq!(step0.text, "inc x;");
    assert_eq!(step0.tokens.len(), 3);
    assert_eq!(step0.children.len(), 3);
    assert_eq!(dsl_tree.nodes[step0.children[1]].rule, "FlurryIdent");
    assert_eq!(dsl_tree.nodes[step0.children[1]].text, "x");
    let step1 = &dsl_tree.nodes[root.children[1]];
    assert_eq!(step1.rule, "Step");
    assert_eq!(dsl_tree.nodes[step1.children[1]].text, "y");
    assert_eq!(dsl_tree.nodes[step1.children[3]].rule, "FlurryExpr");
    assert_eq!(dsl_tree.nodes[step1.children[3]].text, "1 + 2");

    // 3. Ordered choice + lookahead predicates (& / !)
    assert!(matches!(&exec.calls[3].1, PegArgValue::PegNode(_)));
    assert!(matches!(&exec.calls[4].1, PegArgValue::PegNode(_)));
    assert!(matches!(&exec.calls[5].1, PegArgValue::PegNode(_)));

    // 4. Optional & Single projections
    assert!(matches!(&exec.calls[6].1, PegArgValue::Optional(None)));
    assert!(matches!(&exec.calls[7].1, PegArgValue::Optional(Some(_))));
    assert!(matches!(&exec.calls[8].1, PegArgValue::Single(_)));

    // 5. Nullable repetition terminated cleanly
    assert!(matches!(&exec.calls[9].1, PegArgValue::PegNode(_)));

    // 6. Deep packrat memoization succeeded quickly
    assert!(matches!(&exec.calls[10].1, PegArgValue::PegNode(_)));

    // 7. S-expression Display checks
    let grammar_sexp = parse_and_validate_peg_grammar_str("Entry -> \"inc\" ~ .id?;")
        .unwrap()
        .to_string();
    assert!(
        grammar_sexp.contains("(peg-rule (name \"Entry\") (seq (lit \"inc\") (opt (token .id))))"),
        "{grammar_sexp}"
    );
    let peg_node_sexp = ParsedPegNode {
        rule: "Entry".into(),
        span: DUMMY_SP,
        text: "x".into(),
        tokens: Vec::new(),
        children: vec![1],
    }
    .to_string();
    assert_eq!(
        peg_node_sexp,
        "(peg-node (rule \"Entry\") (span 0 0) (tokens 0) (children 1) (text \"x\"))"
    );
    let peg_tree_sexp = ParsedPegTree {
        nodes: vec![],
        root: 0,
    }
    .to_string();
    assert_eq!(peg_tree_sexp, "(peg-tree (root 0) (nodes))");
    let shape_sexp = PegParamShape::Optional(AstNodeKind::FlurryExpr).to_string();
    assert_eq!(shape_sexp, "(optional FlurryExpr)");
    let _expr_ref = PegExpr::OneOrMore(Box::new(PegExpr::RuleRef("Step".into()))).to_string();
    let _rule_ref = PegRule {
        name: "Step".into(),
        expr: PegExpr::FlurryNode(AstNodeKind::FlurryIdent),
        span: DUMMY_SP,
    }
    .to_string();
}

#[test]
fn mode2_enforces_delimiters_trailing_tokens_depth_steps_and_memo_budgets() {
    let mut reg = MacroRegistry::with_builtins();
    register_peg_macro(
        &mut reg,
        1,
        "dsl",
        r#"
        Entry -> "set" ~ FlurryIdent ~ "=" ~ FlurryExpr ~ ";";
        "#,
        PegParamShape::PegNode,
    );
    register_peg_macro(
        &mut reg,
        2,
        "infinite",
        "Entry -> FlurryIdent;",
        PegParamShape::PegNode,
    );

    let mut exec = RecordingPegExecutor::default();
    let mut ctx = ExpansionContext {
        current_package: 0,
        current_module_path: vec![],
        registry: &reg,
        executor: Some(&mut exec),
    };

    let mut b = MacroBudget::default();
    let err_delim = expand_with_ctx("@scripts.dsl(set x = 1;)", &mut ctx, &mut b).unwrap_err();
    assert_eq!(err_delim.kind, MacroErrorKind::DelimiterMismatch);
    assert_eq!(err_delim.kind.error_code(), 3011);

    let err_unterm = expand_with_ctx("@scripts.dsl { set x = 1;", &mut ctx, &mut b).unwrap_err();
    assert_eq!(err_unterm.kind, MacroErrorKind::UnterminatedMacroInput);

    let err_nomatch = expand_with_ctx("@scripts.dsl { inc x; }", &mut ctx, &mut b).unwrap_err();
    assert_eq!(err_nomatch.kind, MacroErrorKind::PegInputParseError);
    assert_eq!(err_nomatch.kind.error_code(), 3014);

    let err_trailing =
        expand_with_ctx("@scripts.dsl { set x = 1; extra }", &mut ctx, &mut b).unwrap_err();
    assert_eq!(err_trailing.kind, MacroErrorKind::PegInputParseError);
    assert_eq!(err_trailing.kind.error_code(), 3014);

    let mut memo_budget = MacroBudget {
        max_memo_entries: 1,
        ..Default::default()
    };
    let err_memo =
        expand_with_ctx("@scripts.dsl { set x = 1; }", &mut ctx, &mut memo_budget).unwrap_err();
    assert_eq!(err_memo.kind, MacroErrorKind::BudgetExhausted);
    assert_eq!(err_memo.kind.error_code(), 3006);

    let mut step_budget = MacroBudget {
        max_steps: 2,
        ..Default::default()
    };
    let err_steps =
        expand_with_ctx("@scripts.dsl { set x = 1; }", &mut ctx, &mut step_budget).unwrap_err();
    assert_eq!(err_steps.kind, MacroErrorKind::BudgetExhausted);

    let mut depth_budget = MacroBudget {
        max_depth: 3,
        ..Default::default()
    };
    let err_depth =
        expand_with_ctx("@scripts.infinite { foo }", &mut ctx, &mut depth_budget).unwrap_err();
    assert_eq!(err_depth.kind, MacroErrorKind::DepthExceeded);
    assert!(!err_depth.expansion_chain.is_empty());
}
