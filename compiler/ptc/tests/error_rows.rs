use nir::{DeclarationId, Primitive, Sort, Term};
use ptc::{Budget, Context, Formula, Outcome, ProofError};

fn variable(index: u32) -> Term {
    Term::Rigid {
        declaration: DeclarationId {
            package: 1,
            local: index,
        },
        sort: Sort::Type,
    }
}

fn row(errors: Vec<Term>) -> Term {
    Term::error_result(errors, Term::Primitive(Primitive::Bool))
}

fn proved(context: &Context, left: Term, right: Term) {
    let Outcome::Entailed(proof) = context.prove(Formula::equal(left, right), Budget::default())
    else {
        panic!("not proved")
    };
    context.verify_proof(&proof, Budget::default()).unwrap();
}

#[test]
fn error_labels_commute_without_assuming_distinctness() {
    let a = variable(1);
    let b = variable(2);
    proved(
        &Context::default(),
        row(vec![a.clone(), b.clone(), a.clone()]),
        row(vec![b, a]),
    );
}

#[test]
fn label_coalescing_requires_branch_evidence_and_proof_replays() {
    let a = variable(1);
    let b = variable(2);
    let goal = Formula::equal(row(vec![a.clone(), b.clone()]), row(vec![a.clone()]));
    let empty = Context::default();
    assert!(!matches!(
        empty.prove(goal.clone(), Budget::default()),
        Outcome::Entailed(_)
    ));
    let mut context = Context::default();
    context.assume(Formula::equal(a, b));
    let Outcome::Entailed(proof) = context.prove(goal, Budget::default()) else {
        panic!("not proved")
    };
    context.verify_proof(&proof, Budget::default()).unwrap();
    assert_eq!(
        empty.verify_proof(&proof, Budget::default()),
        Err(ProofError::Invalid)
    );
}

#[test]
fn empty_and_nested_raw_error_qualifiers_have_no_extra_layer() {
    let boolean = Term::Primitive(Primitive::Bool);
    let empty = Term::ErrorResult {
        errors: vec![],
        result: Box::new(boolean.clone()),
    };
    proved(&Context::default(), empty, boolean);
    let nested = Term::ErrorResult {
        errors: vec![variable(1)],
        result: Box::new(row(vec![variable(2), variable(1)])),
    };
    proved(
        &Context::default(),
        nested,
        row(vec![variable(2), variable(1)]),
    );
}

#[test]
fn unmatched_labels_and_different_success_types_are_not_equal_by_default() {
    let context = Context::default();
    for (left, right) in [
        (row(vec![variable(1)]), row(vec![variable(2)])),
        (row(vec![variable(1)]), row(vec![variable(1), variable(2)])),
        (
            row(vec![variable(1)]),
            Term::error_result(vec![variable(1)], Term::Primitive(Primitive::Char)),
        ),
    ] {
        assert!(!matches!(
            context.prove(Formula::equal(left, right), Budget::default()),
            Outcome::Entailed(_)
        ));
    }
}

fn disproved(context: &Context, left: Term, right: Term) {
    let goal = Formula::equal(left, right).negate();
    let Outcome::Entailed(proof) = context.prove(goal, Budget::default()) else {
        panic!("disequality not proved")
    };
    context.verify_proof(&proof, Budget::default()).unwrap();
}

#[test]
fn closed_rows_use_proved_absence_and_success_disjointness() {
    let boolean = Term::Primitive(Primitive::Bool);
    let character = Term::Primitive(Primitive::Char);
    disproved(
        &Context::default(),
        row(vec![boolean.clone()]),
        row(vec![character.clone()]),
    );
    disproved(
        &Context::default(),
        row(vec![boolean.clone()]),
        row(vec![boolean.clone(), character]),
    );
    disproved(&Context::default(), row(vec![variable(1)]), boolean);
    disproved(
        &Context::default(),
        row(vec![variable(1)]),
        Term::error_result(vec![variable(1)], Term::Primitive(Primitive::Char)),
    );
}

#[test]
fn unknown_labels_do_not_prove_absence_but_branch_disequality_does() {
    let a = variable(1);
    let b = variable(2);
    let goal = Formula::equal(row(vec![a.clone()]), row(vec![b.clone()])).negate();
    let empty = Context::default();
    assert!(!matches!(
        empty.prove(goal.clone(), Budget::default()),
        Outcome::Entailed(_)
    ));
    let mut context = Context::default();
    context.assume(Formula::equal(a, b).negate());
    let Outcome::Entailed(proof) = context.prove(goal, Budget::default()) else {
        panic!("not proved")
    };
    context.verify_proof(&proof, Budget::default()).unwrap();
    assert_eq!(
        empty.verify_proof(&proof, Budget::default()),
        Err(ProofError::Invalid)
    );
}

#[test]
fn opaque_success_may_hide_more_errors_until_ordinary_type_is_proven() {
    let a = variable(1);
    let b = variable(2);
    let success = variable(3);
    let left = Term::error_result(vec![a.clone()], success.clone());
    let right = Term::error_result(vec![b.clone()], success.clone());
    let mut context = Context::default();
    context.assume(Formula::equal(a, b).negate());
    assert!(!matches!(
        context.prove(
            Formula::equal(left.clone(), right.clone()).negate(),
            Budget::default()
        ),
        Outcome::Entailed(_)
    ));
    context.assume(Formula::equal(success, Term::Primitive(Primitive::Bool)));
    disproved(&context, left, right);
}

#[test]
fn closed_error_equality_agrees_with_finite_set_oracle() {
    let labels = [Primitive::Bool, Primitive::Char, Primitive::U8];
    let build = |mask: u8, success: Primitive, reverse: bool| {
        let mut errors: Vec<_> = labels
            .iter()
            .enumerate()
            .filter(|(index, _)| mask & (1 << index) != 0)
            .map(|(_, label)| Term::Primitive(*label))
            .collect();
        if reverse {
            errors.reverse();
        }
        Term::error_result(errors, Term::Primitive(success))
    };
    let context = Context::default();
    for left in 0u8..8 {
        for right in 0u8..8 {
            for ls in [Primitive::Bool, Primitive::Char] {
                for rs in [Primitive::Bool, Primitive::Char] {
                    let a = build(left, ls, false);
                    let b = build(right, rs, true);
                    if left == right && ls == rs {
                        proved(&context, a, b);
                    } else {
                        disproved(&context, a, b);
                    }
                }
            }
        }
    }
}

#[test]
fn frozen_error_indices_lift_type_equalities_without_value_propositions() {
    let a = variable(1);
    let b = variable(2);
    let head = DeclarationId {
        package: 1,
        local: 99,
    };
    let key = |ty, label| Term::NormalForm {
        head,
        sort: Sort::Type,
        arguments: vec![Term::ErrorValue {
            ty: Box::new(ty),
            label: Some(Box::new(label)),
            value: Box::new(Term::Bool(true)),
        }],
    };
    let mut context = Context::default();
    context.admit_congruence(head);
    proved(
        &context,
        key(row(vec![a.clone(), b.clone()]), a.clone()),
        key(row(vec![b.clone(), a.clone()]), a.clone()),
    );
    context.assume(Formula::equal(a.clone(), b.clone()));
    proved(
        &context,
        key(row(vec![a.clone()]), a),
        key(row(vec![b.clone()]), b),
    );
}

#[test]
fn explicit_error_label_cannot_disappear_into_a_closed_destination() {
    let label = variable(101);
    let success = variable(102);
    let open = Term::error_result(vec![label.clone()], success.clone());
    let ordinary = Term::Primitive(Primitive::Bool);
    let context = Context::default();
    disproved(&context, open.clone(), ordinary.clone());
    disproved(&context, ordinary, open.clone());
    // An unknown destination can itself acquire the known source label.
    assert!(!matches!(
        context.prove(
            Formula::equal(open.clone(), variable(103)).negate(),
            Budget::default()
        ),
        Outcome::Entailed(_)
    ));
    let other = variable(104);
    let mut distinct = context.fork();
    distinct.assume(Formula::equal(label.clone(), other.clone()).negate());
    disproved(&distinct, open.clone(), row(vec![other.clone()]));
    assert!(!matches!(
        context.prove(
            Formula::equal(open.clone(), row(vec![other])).negate(),
            Budget::default()
        ),
        Outcome::Entailed(_)
    ));
    // The opaque success may contribute exactly the destination's extra labels.
    assert!(!matches!(
        context.prove(
            Formula::equal(open, row(vec![label, variable(105)])).negate(),
            Budget::default()
        ),
        Outcome::Entailed(_)
    ));
}

#[test]
fn error_tail_aliases_flatten_under_branch_evidence() {
    let tail = variable(200);
    let a = Term::Primitive(Primitive::Bool);
    let b = Term::Primitive(Primitive::Char);
    let left = Term::error_result(vec![a.clone()], tail.clone());
    let right = row(vec![a, b.clone()]);
    let mut context = Context::default();
    assert!(!matches!(
        context.prove(
            Formula::equal(left.clone(), right.clone()),
            Budget::default()
        ),
        Outcome::Entailed(_)
    ));
    context.assume(Formula::equal(tail, row(vec![b])));
    proved(&context, left.clone(), right);
    disproved(&context, left, row(vec![Term::Primitive(Primitive::Bool)]));
}

#[test]
fn cyclic_error_tail_aliases_do_not_prove_closedness() {
    let tail = variable(201);
    let a = Term::Primitive(Primitive::Bool);
    let b = Term::Primitive(Primitive::Char);
    let mut context = Context::default();
    context.assume(Formula::equal(
        tail.clone(),
        Term::error_result(vec![a.clone()], tail.clone()),
    ));
    // Idempotent labels can occur in the tail already. This equation neither
    // closes the tail nor establishes the absence of a different label.
    for goal in [
        Formula::equal(tail.clone(), row(vec![a.clone()])),
        Formula::equal(tail.clone(), row(vec![a, b])).negate(),
    ] {
        assert!(!matches!(
            context.prove(goal, Budget::default()),
            Outcome::Entailed(_)
        ));
    }
}

#[test]
fn nested_scoped_tail_aliases_preserve_proof_scope_and_budget_recovery() {
    let outer = Term::Bound {
        depth: 1,
        index: 0,
        sort: Sort::Type,
    };
    let inner = Term::Bound {
        depth: 0,
        index: 0,
        sort: Sort::Type,
    };
    let a = Term::Primitive(Primitive::Bool);
    let b = Term::Primitive(Primitive::Char);
    let left = Term::error_result(vec![a.clone()], outer.clone());
    let right = row(vec![a.clone(), b.clone()]);
    let facts = [
        Formula::equal(outer, Term::error_result(vec![a], inner.clone())),
        Formula::equal(inner, row(vec![b])),
    ];
    for reverse in [false, true] {
        let empty = Context::with_scope(vec![vec![Sort::Type], vec![Sort::Type]]);
        let mut context = empty.fork();
        for index in if reverse { [1, 0] } else { [0, 1] } {
            context.assume(facts[index].clone());
        }
        let goal = Formula::equal(left.clone(), right.clone());
        for steps in [0, 1, 10, 100] {
            let _ = context.prove(
                goal.clone(),
                Budget {
                    steps,
                    ..Budget::default()
                },
            );
        }
        let Outcome::Entailed(proof) = context.prove(goal.clone(), Budget::default()) else {
            panic!("alias chain must flatten");
        };
        context.verify_proof(&proof, Budget::default()).unwrap();
        assert_eq!(
            empty.verify_proof(&proof, Budget::default()),
            Err(ProofError::Invalid)
        );
        assert!(!matches!(
            empty.prove(goal, Budget::default()),
            Outcome::Entailed(_)
        ));
    }
}

#[test]
fn disjunctive_tail_evidence_is_rechecked_in_each_search_branch() {
    let tail = variable(202);
    let a = Term::Primitive(Primitive::Bool);
    let b = Term::Primitive(Primitive::Char);
    let c = Term::Primitive(Primitive::U8);
    let mut context = Context::default();
    context.assume(Formula::Or(vec![
        Formula::equal(tail.clone(), row(vec![b.clone()])),
        Formula::equal(tail.clone(), row(vec![c.clone()])),
    ]));
    let left = Term::error_result(vec![a.clone()], tail);
    let goal = Formula::Or(vec![
        Formula::equal(left.clone(), row(vec![a.clone(), b])),
        Formula::equal(left, row(vec![a, c])),
    ]);
    let Outcome::Entailed(proof) = context.prove(goal, Budget::default()) else {
        panic!("each alternative carries its own row evidence");
    };
    context.verify_proof(&proof, Budget::default()).unwrap();
}

#[test]
fn closed_row_pigeonhole_and_non_error_qualifier_refute_smaller_error_arity() {
    let e = variable(300);
    let t = variable(301);
    let a = Term::Primitive(Primitive::U8);
    let b = Term::Primitive(Primitive::U16);
    let c = Term::Primitive(Primitive::U32);
    let single_closed = Term::error_result(vec![e.clone()], Term::Primitive(Primitive::Bool));
    let multi_closed =
        Term::error_result(vec![a.clone(), b.clone()], Term::Primitive(Primitive::Bool));

    // Concrete closed success tail: one unknown label `e` cannot cover two distinct labels `{u8, u16}`.
    disproved(&Context::default(), single_closed, multi_closed.clone());

    // Open success tail `t`: WITHOUT `not Qualified(t, ErrorResult)`, `t` may absorb one label.
    let single_open = Term::error_result(vec![e.clone()], t.clone());
    assert!(!matches!(
        Context::default().prove(
            Formula::equal(single_open.clone(), multi_closed.clone()).negate(),
            Budget::default(),
        ),
        Outcome::Entailed(_)
    ));

    // WITH `not Qualified(t, ErrorResult)`, `t` is closed and `{e}` cannot cover `{u8, u16}`.
    let mut non_error = Context::default();
    non_error.assume(Formula::qualified(t.clone(), ptc::TypeQualifier::ErrorResult).negate());
    disproved(&non_error, single_open.clone(), multi_closed.clone());

    // Bipartite matching refutation: `{u32, e}` cannot cover `{u8, u16}` even though sizes match
    // because `u32` is distinct from both `u8` and `u16`, leaving only `e` for two distinct labels.
    let partially_disjoint = Term::error_result(vec![c, e.clone()], t.clone());
    disproved(&non_error, partially_disjoint, multi_closed);

    // Two symbolic labels without distinctness evidence may coalesce, so refutation must stay open.
    let sym_a = variable(302);
    let sym_b = variable(303);
    let sym_multi = Term::error_result(
        vec![sym_a.clone(), sym_b.clone()],
        Term::Primitive(Primitive::Bool),
    );
    assert!(!matches!(
        non_error.prove(
            Formula::equal(single_open.clone(), sym_multi.clone()).negate(),
            Budget::default(),
        ),
        Outcome::Entailed(_)
    ));
    let mut sym_distinct = non_error.fork();
    sym_distinct.assume(Formula::equal(sym_a, sym_b).negate());
    disproved(&sym_distinct, single_open, sym_multi);
}
