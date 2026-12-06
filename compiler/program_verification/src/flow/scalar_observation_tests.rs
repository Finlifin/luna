//! Program facts observe characters in Unicode scalar order, not storage bits.
use super::*;
use nir::{DeclarationId, Parameter, Primitive, Sort, program::FunctionPhase};

fn expr(kind: K, ty: Primitive) -> Expr {
    Expr {
        source: SourceRange { start: 10, end: 20 },
        ty: Term::Primitive(ty),
        kind,
    }
}

fn local() -> Expr {
    expr(K::Local(LocalId { owner: 1, index: 0 }), Primitive::Char)
}

fn character(value: char, frozen: bool) -> Expr {
    expr(
        if frozen {
            K::ComptimeValue(Term::Char(value))
        } else {
            K::Literal(Literal::Char(value))
        },
        Primitive::Char,
    )
}

fn equality(value: char, frozen: bool) -> Expr {
    expr(
        K::ScalarEqual(Box::new(local()), Box::new(character(value, frozen))),
        Primitive::Bool,
    )
}

fn function(preconditions: Vec<Expr>, postconditions: Vec<Expr>) -> Function {
    Function {
        interface: nir::program::FunctionDeclaration {
            source: nir::program::SourceRange { start: 0, end: 0 },
            declaration: DeclarationId {
                package: 5,
                local: 1,
            },
            name: "character contract".into(),
            phase: FunctionPhase::Comptime,
            inline: false,
            pure: true,
            is_unsafe: false,
            signature: Term::Function {
                parameters: vec![Parameter {
                    sort: Sort::Runtime,
                    ty: local().ty,
                }],
                result: Box::new(Term::Primitive(Primitive::Void)),
            },
            parameters: vec![LocalId { owner: 1, index: 0 }],
            env_parameters: vec![],
            type_parameters: vec![],
            defaults: vec![],
            preconditions,
            postconditions,
            outcomes: None,
            result_reachability: vec![],
            result_binding: None,
            result_type_binder: None,
            result_guarantees: vec![],
            entry_snapshots: vec![],
            requirements: vec![],
            capabilities: vec![],
        },
        body: expr(K::Unit, Primitive::Void),
        runtime_deliveries: Default::default(),
    }
}

#[test]
fn literal_and_frozen_characters_agree_without_discarding_failed_obligations() {
    for value in ['\0', '界', '\u{d7ff}', '\u{e000}', '\u{10ffff}'] {
        for frozen in [false, true] {
            analyze(
                &function(
                    vec![equality(value, frozen)],
                    vec![equality(value, !frozen)],
                ),
                &mut Limits::default(),
            )
            .unwrap();
            let invalid = function(vec![equality(value, frozen)], vec![equality('x', !frozen)]);
            assert_eq!(
                analyze(&invalid, &mut Limits::default())
                    .err()
                    .unwrap()
                    .reason,
                Reason::MissingPostconditionProof
            );
        }
    }
}

#[test]
fn character_order_bounds_are_conservative_and_writes_invalidate_prior_facts() {
    let lower = expr(
        K::ScalarGreaterEqual(Box::new(local()), Box::new(character('\0', false))),
        Primitive::Bool,
    );
    let upper = expr(
        K::ScalarLessEqual(Box::new(local()), Box::new(character('\u{10ffff}', false))),
        Primitive::Bool,
    );
    analyze(
        &function(vec![], vec![lower, upper]),
        &mut Limits::default(),
    )
    .unwrap();
    let mut changed = function(vec![equality('界', false)], vec![equality('界', false)]);
    changed.body = expr(
        K::Assign {
            place: nir::program::Place {
                root: LocalId { owner: 1, index: 0 },
                fields: vec![],
            },
            value: Box::new(character('x', false)),
        },
        Primitive::Void,
    );
    assert_eq!(
        analyze(&changed, &mut Limits::default())
            .err()
            .unwrap()
            .reason,
        Reason::MissingPostconditionProof
    );
}

#[test]
fn primitive_convert_preserves_lossless_bounds() {
    let param = |ty: Primitive| expr(K::Local(LocalId { owner: 1, index: 0 }), ty);
    let u32_lit = |v: u128| expr(K::Literal(Literal::UnsignedInteger(v)), Primitive::U32);
    let u8_lit = |v: u128| expr(K::Literal(Literal::UnsignedInteger(v)), Primitive::U8);

    let make_fn = |param_ty: Primitive, preconditions: Vec<Expr>, postconditions: Vec<Expr>| {
        let mut f = function(preconditions, postconditions);
        f.interface.signature = Term::Function {
            parameters: vec![Parameter {
                sort: Sort::Runtime,
                ty: Term::Primitive(param_ty),
            }],
            result: Box::new(Term::Primitive(Primitive::Void)),
        };
        f
    };

    // u8 -> u32 preserves [0, 255] and tighter preconditions.
    let widened_u8 = expr(
        K::PrimitiveConvert(Box::new(param(Primitive::U8))),
        Primitive::U32,
    );
    let le_255 = expr(
        K::ScalarLessEqual(Box::new(widened_u8.clone()), Box::new(u32_lit(255))),
        Primitive::Bool,
    );
    analyze(
        &make_fn(Primitive::U8, vec![], vec![le_255]),
        &mut Limits::default(),
    )
    .unwrap();

    let le_200 = expr(
        K::ScalarLessEqual(Box::new(widened_u8.clone()), Box::new(u32_lit(200))),
        Primitive::Bool,
    );
    assert_eq!(
        analyze(
            &make_fn(Primitive::U8, vec![], vec![le_200.clone()]),
            &mut Limits::default(),
        )
        .err()
        .unwrap()
        .reason,
        Reason::MissingPostconditionProof
    );
    let pre_le_200 = expr(
        K::ScalarLessEqual(Box::new(param(Primitive::U8)), Box::new(u8_lit(200))),
        Primitive::Bool,
    );
    analyze(
        &make_fn(Primitive::U8, vec![pre_le_200], vec![le_200]),
        &mut Limits::default(),
    )
    .unwrap();

    // bool -> u32 has bounds [0, 1].
    let bool_as_u32 = expr(
        K::PrimitiveConvert(Box::new(param(Primitive::Bool))),
        Primitive::U32,
    );
    let le_1 = expr(
        K::ScalarLessEqual(Box::new(bool_as_u32), Box::new(u32_lit(1))),
        Primitive::Bool,
    );
    analyze(
        &make_fn(Primitive::Bool, vec![], vec![le_1]),
        &mut Limits::default(),
    )
    .unwrap();

    // char -> u32 has bounds [0, 0x10ffff].
    let char_as_u32 = expr(
        K::PrimitiveConvert(Box::new(param(Primitive::Char))),
        Primitive::U32,
    );
    let le_max_char = expr(
        K::ScalarLessEqual(Box::new(char_as_u32), Box::new(u32_lit(0x10ffff))),
        Primitive::Bool,
    );
    analyze(
        &make_fn(Primitive::Char, vec![], vec![le_max_char]),
        &mut Limits::default(),
    )
    .unwrap();

    // u8 -> char has bounds [0, 255].
    let u8_as_char = expr(
        K::PrimitiveConvert(Box::new(param(Primitive::U8))),
        Primitive::Char,
    );
    let le_ff = expr(
        K::ScalarLessEqual(Box::new(u8_as_char), Box::new(character('\u{ff}', false))),
        Primitive::Bool,
    );
    analyze(
        &make_fn(Primitive::U8, vec![], vec![le_ff]),
        &mut Limits::default(),
    )
    .unwrap();

    // u8 -> f32 is accepted without unsupported error.
    let mut float_fn = make_fn(Primitive::U8, vec![], vec![]);
    float_fn.body = expr(
        K::Discard(Box::new(expr(
            K::PrimitiveConvert(Box::new(param(Primitive::U8))),
            Primitive::F32,
        ))),
        Primitive::Void,
    );
    analyze(&float_fn, &mut Limits::default()).unwrap();
}
