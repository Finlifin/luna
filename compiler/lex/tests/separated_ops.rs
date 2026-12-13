use lex::{LexError, OpPostfix, TokenKind};
use rustc_span::BytePos;

fn lex_kinds(src: &str) -> (Vec<TokenKind>, Vec<LexError>) {
    let (tokens, _syms, errors) = lex::lex(src, BytePos(0));
    let kinds = tokens
        .into_iter()
        .map(|t| t.kind)
        .filter(|k| !matches!(k, TokenKind::Sof | TokenKind::Eof))
        .collect();
    (kinds, errors)
}

#[test]
fn separated_ops_accept_zero_to_four_postfix_chars_from_full_charset() {
    let cases = [
        ("a + b", TokenKind::SeparatedPlus(OpPostfix::EMPTY)),
        ("a ++ b", TokenKind::SeparatedPlus(OpPostfix::PLUS)),
        ("a +% b", TokenKind::SeparatedPlus(OpPostfix::PERCENT)),
        ("a +| b", TokenKind::SeparatedPlus(OpPostfix::PIPE)),
        ("a +. b", TokenKind::SeparatedPlus(OpPostfix::DOT)),
        (
            "a +<>-+ b",
            TokenKind::SeparatedPlus(OpPostfix::from_str("<>-+").unwrap()),
        ),
        (
            "a -/*%^ b",
            TokenKind::SeparatedMinus(OpPostfix::from_str("/*%^").unwrap()),
        ),
        (
            "a *&!#. b",
            TokenKind::SeparatedStar(OpPostfix::from_str("&!#.").unwrap()),
        ),
        (
            "a /|<>- b",
            TokenKind::SeparatedSlash(OpPostfix::from_str("|<>-").unwrap()),
        ),
        (
            "a %+*/! b",
            TokenKind::SeparatedPercent(OpPostfix::from_str("+*/!").unwrap()),
        ),
        ("a < b", TokenKind::SeparatedLt(OpPostfix::EMPTY)),
        ("a << b", TokenKind::SeparatedLt(OpPostfix::LT)),
        ("a <<< b", TokenKind::SeparatedLt(OpPostfix::LT_LT)),
        ("a <. b", TokenKind::SeparatedLt(OpPostfix::DOT)),
        ("a > b", TokenKind::SeparatedGt(OpPostfix::EMPTY)),
        ("a >> b", TokenKind::SeparatedGt(OpPostfix::GT)),
        ("a >>> b", TokenKind::SeparatedGt(OpPostfix::GT_GT)),
        ("a >. b", TokenKind::SeparatedGt(OpPostfix::DOT)),
    ];

    for (src, expected_op) in cases {
        let (kinds, errors) = lex_kinds(src);
        assert!(errors.is_empty(), "{src}: unexpected errors {errors:?}");
        assert_eq!(
            kinds,
            vec![TokenKind::Id, expected_op, TokenKind::Id],
            "{src}"
        );
    }
}

#[test]
fn separated_ops_reject_more_than_four_postfix_chars() {
    for src in ["a +%%%%% b", "a <<<<<< b", "a -+*/%& b"] {
        let (_kinds, errors) = lex_kinds(src);
        assert!(
            errors
                .iter()
                .any(|e| matches!(e, LexError::InvalidOperatorPostfix { .. })),
            "{src}: expected InvalidOperatorPostfix, got {errors:?}"
        );
    }
}

#[test]
fn line_comments_and_exact_arrow_take_precedence_over_separated_ops() {
    let (kinds, errors) = lex_kinds("a -- trailing comment\nb");
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(kinds, vec![TokenKind::Id, TokenKind::Id]);

    let (kinds, errors) = lex_kinds("a --> trailing comment\nb");
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(kinds, vec![TokenKind::Id, TokenKind::Id]);

    let (kinds, errors) = lex_kinds("fn f() -> i32");
    assert!(errors.is_empty(), "{errors:?}");
    assert!(kinds.contains(&TokenKind::Arrow));
    assert!(!kinds.iter().any(|k| k.is_separated_op()));

    // Non-exact `->>` with whitespace on both sides IS a separated op.
    let (kinds, errors) = lex_kinds("a ->> b");
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        kinds,
        vec![
            TokenKind::Id,
            TokenKind::SeparatedMinus(OpPostfix::GT_GT),
            TokenKind::Id,
        ]
    );
}

#[test]
fn unspaced_operators_and_generics_do_not_lex_as_separated_ops() {
    let (kinds, errors) = lex_kinds("Vec<Vec<i32>>");
    assert!(errors.is_empty(), "{errors:?}");
    assert!(!kinds.iter().any(|k| k.is_separated_op()));

    for src in ["a+b", "a+%b", "x<<2", "x>>2", "a++b"] {
        let (kinds, errors) = lex_kinds(src);
        assert!(errors.is_empty(), "{src}: {errors:?}");
        assert!(
            !kinds.iter().any(|k| k.is_separated_op()),
            "{src}: expected non-separated tokens, got {kinds:?}"
        );
    }
}

#[test]
fn cmtt_delimiters_lex_with_expected_postfix_payloads() {
    let (kinds, errors) = lex_kinds("< S -| x: T >");
    assert!(errors.is_empty(), "{errors:?}");
    assert!(kinds.contains(&TokenKind::SeparatedMinus(OpPostfix::PIPE)));

    let (kinds, errors) = lex_kinds("-> <|- T>");
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(kinds[1], TokenKind::SeparatedLt(OpPostfix::PIPE_MINUS));
}
