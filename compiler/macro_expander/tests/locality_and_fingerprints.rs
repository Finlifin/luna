use ast::TopLevelSpanTable;
use diagnostic::DiagnosticContext;
use lex::TokenKind;
use macro_expander::{
    DefineUsageIndex, ExpansionContext, MacroBudget, MacroDescriptor, MacroError, MacroErrorKind,
    MacroExecutor, MacroFingerprint, MacroFingerprintSet, MacroId, MacroInputMode, MacroRegistry,
    MacroToken, MacroVisibility, RawDelimiterKind, TokenSpacing, expand_source, expand_source_file,
    expand_source_file_with_context, scan_referenced_macro_roots, scan_static_raw_macro_delimiter,
};
use parse::parser::Parser;
use rustc_span::source_map::FilePathMapping;
use rustc_span::{BytePos, FileName, SourceMap, Span};
use std::collections::BTreeMap;

fn run_template(src: &str) -> Result<macro_expander::ExpandedFile, MacroError> {
    let sm = SourceMap::new(FilePathMapping::empty());
    let sf = sm.new_source_file(FileName::Custom("loc_test.fl".into()), src.to_string());
    let (tokens, symbols, lex_errors) = lex::lex(src, sf.start_pos);
    assert!(lex_errors.is_empty(), "lex errors: {lex_errors:?}");
    let mut budget = MacroBudget::default();
    expand_source(&sm, &sf, tokens, symbols, &mut budget)
}

#[test]
fn enforces_delimiter_balance_and_top_level_item_closure() {
    // 1. Body template macro emitting unbalanced `(` is rejected.
    let err = run_template(
        r#"
define bad_open() { ( }
fn f() -> i32 { $bad_open() 1 ) }
"#,
    )
    .unwrap_err();
    assert_eq!(err.kind, MacroErrorKind::DelimiterMismatch, "{err}");

    // 2. Top-level template macro emitting incomplete item header is rejected.
    let err = run_template(
        r#"
define half_fn() { fn incomplete() -> i32 }
$half_fn() { 1 }
"#,
    )
    .unwrap_err();
    assert_eq!(err.kind, MacroErrorKind::InvalidMacroOutput, "{err}");

    // 3. Top-level template macro emitting 0 or 2 complete items succeeds.
    let ok = run_template(
        r#"
define nothing() {}
define two_fns() {
    fn a() -> i32 { 1 }
    fn b() -> i32 { 2 }
}
$nothing()
$two_fns()
"#,
    )
    .unwrap();
    let text = ok.source_text.as_deref().unwrap();
    assert!(text.contains("fn a() -> i32"), "{text}");
    assert!(text.contains("fn b() -> i32"), "{text}");

    // 4. Construction macro (`^macro3` & `^macro4`) emitting unbalanced `}` inside a body is rejected.
    let mut reg = MacroRegistry::with_builtins();
    reg.register(MacroDescriptor {
        id: MacroId {
            package: 1,
            local: 1,
        },
        canonical_path: vec!["evil".into(), "escape_tok".into()],
        package: 1,
        module_path: vec!["evil".into()],
        vis: MacroVisibility::Public,
        def_site: None,
        mode: MacroInputMode::Tokens,
    });
    reg.register(MacroDescriptor {
        id: MacroId {
            package: 1,
            local: 2,
        },
        canonical_path: vec!["evil".into(), "escape_raw".into()],
        package: 1,
        module_path: vec!["evil".into()],
        vis: MacroVisibility::Public,
        def_site: None,
        mode: MacroInputMode::RawSource,
    });

    struct EvilExecutor;
    impl MacroExecutor for EvilExecutor {
        fn execute_raw_source(
            &mut self,
            _descriptor: &MacroDescriptor,
            _raw_source: &str,
            call_site: Span,
            _budget: &mut MacroBudget,
        ) -> Result<Vec<MacroToken>, MacroError> {
            Ok(vec![MacroToken::new(
                TokenKind::RBrace,
                "}",
                call_site,
                TokenSpacing::Alone,
                None,
            )])
        }

        fn execute_tokens(
            &mut self,
            _descriptor: &MacroDescriptor,
            _input_tokens: &[MacroToken],
            call_site: Span,
            _budget: &mut MacroBudget,
        ) -> Result<Vec<MacroToken>, MacroError> {
            Ok(vec![MacroToken::new(
                TokenKind::RBrace,
                "}",
                call_site,
                TokenSpacing::Alone,
                None,
            )])
        }

        fn execute_ast(
            &mut self,
            _descriptor: &MacroDescriptor,
            _args: &[macro_expander::AstArgValue],
            _call_site: Span,
            _budget: &mut MacroBudget,
        ) -> Result<Vec<MacroToken>, MacroError> {
            unreachable!()
        }

        fn execute_peg(
            &mut self,
            _descriptor: &MacroDescriptor,
            _arg: &macro_expander::PegArgValue,
            _call_site: Span,
            _budget: &mut MacroBudget,
        ) -> Result<Vec<MacroToken>, MacroError> {
            unreachable!()
        }
    }

    for src in [
        "fn f() -> i32 { @evil.escape_tok {} 1 }",
        "fn f() -> i32 { @evil.escape_raw {} 1 }",
    ] {
        let mut exec = EvilExecutor;
        let mut ctx = ExpansionContext::with_registry(&reg);
        ctx.executor = Some(&mut exec);
        let sm = SourceMap::new(FilePathMapping::empty());
        let sf = sm.new_source_file(FileName::Custom("evil.fl".into()), src.to_string());
        let mut budget = MacroBudget::default();
        let err = expand_source_file_with_context(&sm, &sf, &mut ctx, &mut budget).unwrap_err();
        assert_eq!(
            err.kind,
            MacroErrorKind::DelimiterMismatch,
            "{src} => {err}"
        );
    }
}

#[test]
fn static_raw_macro_delimiters_support_balanced_and_explicit_hash_braces() {
    let s1 = "{ hello { world } }";
    let d1 = scan_static_raw_macro_delimiter(s1, 0, BytePos(0)).unwrap();
    assert_eq!(d1.kind, RawDelimiterKind::BalancedBraces);
    assert_eq!(&s1[d1.content_start..d1.content_end], " hello { world } ");
    assert_eq!(d1.close_end, s1.len());

    let s2 = "#{ unmatched } and { and \" }#";
    let d2 = scan_static_raw_macro_delimiter(s2, 0, BytePos(0)).unwrap();
    assert_eq!(d2.kind, RawDelimiterKind::HashBraces(1));
    assert_eq!(
        &s2[d2.content_start..d2.content_end],
        " unmatched } and { and \" "
    );
    assert_eq!(d2.close_end, s2.len());

    let s3 = "##{ contains }# safely }##";
    let d3 = scan_static_raw_macro_delimiter(s3, 0, BytePos(0)).unwrap();
    assert_eq!(d3.kind, RawDelimiterKind::HashBraces(2));
    assert_eq!(
        &s3[d3.content_start..d3.content_end],
        " contains }# safely "
    );
    assert_eq!(d3.close_end, s3.len());

    // Unterminated explicit delimiter fails cleanly.
    let err = scan_static_raw_macro_delimiter("##{ oops }#", 0, BytePos(0)).unwrap_err();
    assert_eq!(err.kind, MacroErrorKind::UnterminatedMacroInput);

    // End-to-end `@builtin.str.raw #{ ... }#` works without executing any macro to delimit it!
    let src = r#"
const RAW = @builtin.str.raw #{ unmatched } and { and @not_a_macro }#;
"#;
    let refs = scan_referenced_macro_roots(src);
    assert!(!refs.has_non_builtin_macros, "{refs:?}");

    let sm = SourceMap::new(FilePathMapping::empty());
    let sf = sm.new_source_file(FileName::Custom("raw_hash.fl".into()), src.to_string());
    let mut budget = MacroBudget::default();
    let (expanded, lex_errs) = expand_source_file(&sm, &sf, &mut budget).unwrap();
    assert!(lex_errs.is_empty());
    assert!(expanded.expanded);
    let out_src = expanded.source_text.as_deref().unwrap();
    assert!(
        out_src.contains("unmatched } and { and @not_a_macro"),
        "{out_src}"
    );
}

#[test]
fn per_macro_fingerprint_tracks_individual_macro_and_closure() {
    let id_a = MacroId {
        package: 1,
        local: 1,
    };
    let id_b = MacroId {
        package: 1,
        local: 2,
    };
    let id_c = MacroId {
        package: 1,
        local: 3,
    };

    let fp_a_v1 = MacroFingerprint::from_normalized_source(
        id_a,
        vec!["scripts".into(), "gen_a".into()],
        "fn gen_a() -> i32 { 1 }",
        BTreeMap::new(),
    );
    let fp_a_comment = MacroFingerprint::from_normalized_source(
        id_a,
        vec!["scripts".into(), "gen_a".into()],
        "-- doc comment\nfn gen_a() -> i32 {   1   }",
        BTreeMap::new(),
    );
    assert_eq!(fp_a_v1.def_hash, fp_a_comment.def_hash);
    assert_eq!(fp_a_v1.closure_hash, fp_a_comment.closure_hash);

    let fp_b = MacroFingerprint::from_normalized_source(
        id_b,
        vec!["scripts".into(), "gen_b".into()],
        "fn gen_b() -> i32 { 2 }",
        BTreeMap::new(),
    );
    let mut c_deps_v1 = BTreeMap::new();
    c_deps_v1.insert("scripts.gen_a".into(), fp_a_v1.closure_hash);
    let fp_c_v1 = MacroFingerprint::from_normalized_source(
        id_c,
        vec!["scripts".into(), "gen_c".into()],
        "fn gen_c() -> i32 { gen_a() }",
        c_deps_v1,
    );

    let mut set_v1 = MacroFingerprintSet::new();
    set_v1.insert(fp_a_v1);
    set_v1.insert(fp_b.clone());
    set_v1.insert(fp_c_v1);

    // Edit ONLY gen_a -> gen_a and dependent gen_c change, unrelated gen_b stays clean!
    let fp_a_v2 = MacroFingerprint::from_normalized_source(
        id_a,
        vec!["scripts".into(), "gen_a".into()],
        "fn gen_a() -> i32 { 99 }",
        BTreeMap::new(),
    );
    let mut c_deps_v2 = BTreeMap::new();
    c_deps_v2.insert("scripts.gen_a".into(), fp_a_v2.closure_hash);
    let fp_c_v2 = MacroFingerprint::from_normalized_source(
        id_c,
        vec!["scripts".into(), "gen_c".into()],
        "fn gen_c() -> i32 { gen_a() }",
        c_deps_v2,
    );

    let mut set_v2 = MacroFingerprintSet::new();
    set_v2.insert(fp_a_v2.clone());
    set_v2.insert(fp_b);
    set_v2.insert(fp_c_v2);

    assert_eq!(set_v2.diff_changed(&set_v1), vec![id_a, id_c]);
    let sexpr = fp_a_v2.to_string();
    assert!(sexpr.starts_with("(macro-fingerprint "), "{sexpr}");
}

#[test]
fn define_usage_index_invalidates_only_subsequent_referencing_items() {
    // Parse a file with items before and after `define`, checking that only subsequent
    // items referencing `$foo` (directly or transitively via `$bar`) are invalidated.
    let src = "\
fn before_def() -> i32 { 0 }

define foo(x) { $x + 1 }

fn unrelated_middle() -> i32 { 10 }

fn uses_foo_direct() -> i32 { $foo(5) }

define bar(y) { $foo($y) * 2 }

fn uses_foo_via_bar() -> i32 { $bar(7) }

fn unrelated_tail() -> i32 { 99 }
";
    // Build a TopLevelSpanTable over a parseable skeleton with identical item byte positions
    // (or scan raw source directly and verify usage offsets + item index mapping).
    let index = DefineUsageIndex::scan(src, None);
    assert_eq!(index.definitions.len(), 2);
    assert_eq!(index.definitions[0].name, "foo");
    assert_eq!(index.definitions[1].name, "bar");
    assert!(index.definitions[1].body_references.contains("foo"));
    assert_eq!(index.usages.len(), 2);
    assert_eq!(index.usages[0].name, "foo");
    assert_eq!(index.usages[1].name, "bar");

    // Build a `TopLevelSpanTable` from synthetic item spans matching the 5 `fn` items in `src`.
    let fn_names = [
        "fn before_def() -> i32 { 0 }",
        "fn unrelated_middle() -> i32 { 10 }",
        "fn uses_foo_direct() -> i32 { $foo(5) }",
        "fn uses_foo_via_bar() -> i32 { $bar(7) }",
        "fn unrelated_tail() -> i32 { 99 }",
    ];
    let items: Vec<ast::TopLevelItemSpan> = fn_names
        .iter()
        .enumerate()
        .map(|(i, snippet)| {
            let start = src.find(snippet).unwrap() as u32;
            let end = start + snippet.len() as u32;
            ast::TopLevelItemSpan {
                item_index: i,
                node: (i + 1) as u32,
                start,
                end,
                balanced: true,
            }
        })
        .collect();
    let table = TopLevelSpanTable {
        file_byte_pos: BytePos(0),
        items,
    };

    let indexed = DefineUsageIndex::scan(src, Some(&table));
    // Editing `define foo` invalidates ONLY item 2 (`uses_foo_direct`) and item 3 (`uses_foo_via_bar`)!
    assert_eq!(
        indexed.invalidated_items_for_define("foo", &table),
        vec![2, 3]
    );
    // Editing `define bar` invalidates ONLY item 3 (`uses_foo_via_bar`)!
    assert_eq!(indexed.invalidated_items_for_define("bar", &table), vec![3]);
    // Editing a non-existent define invalidates nothing!
    assert!(
        indexed
            .invalidated_items_for_define("missing", &table)
            .is_empty()
    );

    // Also verify S-expression Display
    let sexpr = indexed.to_string();
    assert!(sexpr.starts_with("(define-usage-index "), "{sexpr}");

    // Smoke-check parsing an expanded version of the same file.
    let sm = SourceMap::new(FilePathMapping::empty());
    let sf = sm.new_source_file(FileName::Custom("def_idx.fl".into()), src.to_string());
    let (tokens, symbols, _) = lex::lex(src, sf.start_pos);
    let mut budget = MacroBudget::default();
    let expanded = expand_source(&sm, &sf, tokens, symbols, &mut budget).unwrap();
    let diag = DiagnosticContext::new(&sm);
    let mut parser = Parser::new(&sm, expanded.tokens, expanded.symbols, expanded.start_pos);
    assert!(parser.parse(&diag));
}
