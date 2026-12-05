//! Comprehensive acceptance tests for PTC atoms A03, A04, A05, A07, A08, A09, A14, A15, and A19
//! per `docs/type/propositional-constraints/atoms.md`.
//!
//! Every atom covers positive, negative, unknown/open, ill-formed, EUF propagation,
//! scope fork/isolation, CDCL backtracking, S-expression Display, and `TypePredicate` lowering.
use comptime_runtime::{Budget as RuntimeBudget, Integer, bitvec::BitVec};
use nir::{
    CompatibilityDomain, DeclarationId, DeclarationParameter, MatchDomain, MatchPattern,
    NominalKind, Parameter, Primitive, SlotSelector, Sort, Term, TypeQualifier, Universe,
    effects::Operation, normal_forms::Role, program::TypePredicate,
};
use ptc::{
    Budget, Context, DeclarationTheory, Formula, HasFieldQuery, IntegerTerm, Outcome, ProofError,
};
use std::sync::Arc;

fn id(local: u32) -> DeclarationId {
    DeclarationId {
        package: 500,
        local,
    }
}

fn rigid_type(local: u32) -> Term {
    Term::Rigid {
        declaration: id(local),
        sort: Sort::Type,
    }
}

fn rigid_val(local: u32) -> Term {
    Term::Rigid {
        declaration: id(local),
        sort: Sort::ComptimeValue,
    }
}

fn bv(width: usize, words: &[u32]) -> Term {
    let mut b = RuntimeBudget::default();
    Term::BitVec(BitVec::from_words(width, words, &mut b).unwrap())
}

fn int_term(value: i128) -> Term {
    Term::Integer(Integer::from_i128(value))
}

fn assert_entailed(ctx: &Context, goal: Formula) {
    let outcome = ctx.prove(goal.clone(), Budget::default());
    let Outcome::Entailed(proof) = outcome else {
        panic!("expected Entailed for {goal}, got {outcome}");
    };
    ctx.verify_proof(&proof, Budget::default())
        .expect("proof must replay cleanly");
}

fn assert_not_entailed(ctx: &Context, goal: Formula) {
    let outcome = ctx.prove(goal.clone(), Budget::default());
    let Outcome::NotEntailed(witness) = outcome else {
        panic!("expected NotEntailed for {goal}, got {outcome}");
    };
    ctx.verify_witness(&witness, Budget::default())
        .expect("witness must verify cleanly");
}

fn assert_not_proved(ctx: &Context, goal: Formula) {
    let outcome = ctx.prove(goal.clone(), Budget::default());
    assert!(
        !matches!(outcome, Outcome::Entailed(_)),
        "must not entail {goal}, got {outcome}"
    );
}

#[test]
fn a03_in_universe_positive_negative_unknown_ill_formed_euf_scope_and_backtracking() {
    let ctx = Context::default();
    let type_ty = Term::Primitive(Primitive::Type);
    let int_ty = Term::Primitive(Primitive::Integer);
    let float_ty = Term::Primitive(Primitive::Float);
    let u32_ty = Term::Primitive(Primitive::U32);
    let bool_ty = Term::Primitive(Primitive::Bool);
    let ptr_u32 = Term::Pointer(Box::new(u32_ty.clone()));
    let rt_tuple = Term::Tuple(vec![u32_ty.clone(), bool_ty.clone()]);
    let ct_tuple = Term::Tuple(vec![u32_ty.clone(), int_ty.clone()]);

    // Type: TypeLevel = true, Comptime = true, Runtime = false.
    assert_entailed(
        &ctx,
        Formula::in_universe(type_ty.clone(), Universe::TypeLevel),
    );
    assert_entailed(
        &ctx,
        Formula::in_universe(type_ty.clone(), Universe::Comptime),
    );
    assert_entailed(
        &ctx,
        Formula::in_universe(type_ty.clone(), Universe::Runtime).negate(),
    );
    assert_not_entailed(
        &ctx,
        Formula::in_universe(type_ty.clone(), Universe::Runtime),
    );

    // Integer, Float, Any, ClosureContextType: Comptime = true, Runtime = false, TypeLevel = false.
    for ct_only in [
        int_ty.clone(),
        float_ty,
        Term::AnyType,
        Term::ClosureContextType,
    ] {
        assert_entailed(
            &ctx,
            Formula::in_universe(ct_only.clone(), Universe::Comptime),
        );
        assert_entailed(
            &ctx,
            Formula::in_universe(ct_only.clone(), Universe::Runtime).negate(),
        );
        assert_entailed(
            &ctx,
            Formula::in_universe(ct_only.clone(), Universe::TypeLevel).negate(),
        );
        assert_not_entailed(&ctx, Formula::in_universe(ct_only, Universe::Runtime));
    }

    // Machine scalars, pointers, runtime tuples: Runtime = true, Comptime = true, TypeLevel = false.
    for rt in [
        u32_ty.clone(),
        bool_ty.clone(),
        Term::Primitive(Primitive::Char),
        Term::Primitive(Primitive::Symbol),
        Term::Primitive(Primitive::Str),
        Term::Primitive(Primitive::Void),
        Term::Primitive(Primitive::Never),
        Term::Primitive(Primitive::Usize),
        Term::Primitive(Primitive::Isize),
        Term::Primitive(Primitive::F64),
        Term::Primitive(Primitive::BitVec(8)),
        ptr_u32,
        rt_tuple,
    ] {
        assert_entailed(&ctx, Formula::in_universe(rt.clone(), Universe::Runtime));
        assert_entailed(&ctx, Formula::in_universe(rt.clone(), Universe::Comptime));
        assert_entailed(
            &ctx,
            Formula::in_universe(rt.clone(), Universe::TypeLevel).negate(),
        );
    }

    // Mixed tuple containing comptime-only Integer is NOT Runtime, IS Comptime.
    assert_entailed(
        &ctx,
        Formula::in_universe(ct_tuple.clone(), Universe::Comptime),
    );
    assert_entailed(
        &ctx,
        Formula::in_universe(ct_tuple, Universe::Runtime).negate(),
    );

    // Cross-universe non-exclusivity and sound implications on open rigid T.
    let t = rigid_type(1);
    let u = rigid_type(2);
    // Open rigid is neither entailed nor refuted.
    assert_not_entailed(&ctx, Formula::in_universe(t.clone(), Universe::Runtime));
    assert_not_entailed(
        &ctx,
        Formula::in_universe(t.clone(), Universe::Runtime).negate(),
    );

    // Comptime does NOT imply Runtime, nor !Runtime.
    let mut ct_ctx = ctx.fork();
    ct_ctx.assume(Formula::in_universe(t.clone(), Universe::Comptime));
    assert_not_entailed(&ct_ctx, Formula::in_universe(t.clone(), Universe::Runtime));
    assert_not_entailed(
        &ct_ctx,
        Formula::in_universe(t.clone(), Universe::Runtime).negate(),
    );

    // Runtime DOES imply Comptime and !TypeLevel; propagates across EUF Eq.
    let mut rt_ctx = ctx.fork();
    rt_ctx.assume(Formula::in_universe(t.clone(), Universe::Runtime));
    rt_ctx.assume(Formula::equal(t.clone(), u.clone()));
    assert_entailed(&rt_ctx, Formula::in_universe(u.clone(), Universe::Comptime));
    assert_entailed(
        &rt_ctx,
        Formula::in_universe(u.clone(), Universe::TypeLevel).negate(),
    );

    // Scope isolation: parent context cannot verify proof from forked child.
    let Outcome::Entailed(fork_proof) = rt_ctx.prove(
        Formula::in_universe(u.clone(), Universe::Runtime),
        Budget::default(),
    ) else {
        panic!("expected entailed in fork");
    };
    assert_eq!(
        ctx.verify_proof(&fork_proof, Budget::default()),
        Err(ProofError::Invalid)
    );

    // CDCL backtracking: (T == Type \/ T == u32) /\ InUniverse(T, Runtime) => T == u32.
    let mut bt_ctx = ctx.fork();
    bt_ctx.assume(Formula::Or(vec![
        Formula::equal(t.clone(), type_ty.clone()),
        Formula::equal(t.clone(), u32_ty.clone()),
    ]));
    bt_ctx.assume(Formula::in_universe(t.clone(), Universe::Runtime));
    assert_entailed(&bt_ctx, Formula::equal(t.clone(), u32_ty.clone()));

    // Ill-formed: non-Type sort and out-of-scope bound variable.
    assert!(matches!(
        ctx.prove(
            Formula::in_universe(int_term(1), Universe::Comptime),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));
    assert!(matches!(
        ctx.prove(
            Formula::in_universe(
                Term::Bound {
                    depth: 0,
                    index: 0,
                    sort: Sort::Type,
                },
                Universe::Runtime,
            ),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));

    // TypePredicate round-trip and Lisp S-expression Display.
    let pred = TypePredicate::InUniverse(u32_ty.clone(), Universe::Runtime);
    let lowered = Formula::from_predicate(&pred);
    assert_eq!(lowered.to_string(), "(in-universe (primitive u32) runtime)");
    assert_entailed(&ctx, lowered);
}

#[test]
fn a04_qualified_positive_negative_unknown_ill_formed_euf_and_backtracking() {
    let ctx = Context::default();
    let u32_ty = Term::Primitive(Primitive::U32);
    let err_ty = Term::Nominal {
        declaration: id(10),
        arguments: vec![],
    };
    let opt = Term::Optional(Box::new(u32_ty.clone()));
    let err = Term::error_result(vec![err_ty.clone()], u32_ty.clone());
    let deferred_err = Term::DeferredErrorResult {
        errors: Box::new(rigid_val(11)),
        result: Box::new(u32_ty.clone()),
    };
    let comp = Term::Computation {
        effects: vec![Operation {
            declaration: id(12),
            arguments: vec![],
        }],
        result: Box::new(u32_ty.clone()),
    };
    let ctx_closure = Term::ContextualClosure {
        context: Box::new(rigid_val(13)),
        signature: Box::new(Term::Function {
            parameters: vec![],
            result: Box::new(u32_ty.clone()),
        }),
    };
    let lifted = Term::Lift(Box::new(u32_ty.clone()));
    let nf = Term::NormalForm {
        head: id(14),
        sort: Sort::Type,
        arguments: vec![u32_ty.clone()],
    };

    let cases: [(&Term, Option<TypeQualifier>); 11] = [
        (&opt, Some(TypeQualifier::Optional)),
        (&err, Some(TypeQualifier::ErrorResult)),
        (&deferred_err, Some(TypeQualifier::ErrorResult)),
        (&comp, Some(TypeQualifier::Effectful)),
        (&ctx_closure, Some(TypeQualifier::Closure)),
        (&Term::ClosureContextType, Some(TypeQualifier::Closure)),
        (&lifted, Some(TypeQualifier::Lifted)),
        (&u32_ty, None),
        (&err_ty, None),
        (&nf, None),
        (&Term::Pointer(Box::new(u32_ty.clone())), None),
    ];
    let all_qualifiers = [
        TypeQualifier::Optional,
        TypeQualifier::ErrorResult,
        TypeQualifier::Effectful,
        TypeQualifier::Closure,
        TypeQualifier::Lifted,
    ];
    for (ty, expected) in cases {
        for q in all_qualifiers {
            if expected == Some(q) {
                assert_entailed(&ctx, Formula::qualified(ty.clone(), q));
                assert_not_entailed(&ctx, Formula::qualified(ty.clone(), q).negate());
            } else {
                assert_entailed(&ctx, Formula::qualified(ty.clone(), q).negate());
                assert_not_entailed(&ctx, Formula::qualified(ty.clone(), q));
            }
        }
    }

    // EUF propagation + mutual exclusion on open rigids.
    let t = rigid_type(20);
    let u = rigid_type(21);
    assert_not_entailed(&ctx, Formula::qualified(t.clone(), TypeQualifier::Optional));

    let mut q_ctx = ctx.fork();
    q_ctx.assume(Formula::qualified(t.clone(), TypeQualifier::Optional));
    q_ctx.assume(Formula::equal(t.clone(), u.clone()));
    assert_entailed(
        &q_ctx,
        Formula::qualified(u.clone(), TypeQualifier::Optional),
    );
    assert_entailed(
        &q_ctx,
        Formula::qualified(u.clone(), TypeQualifier::ErrorResult).negate(),
    );

    // CDCL backtracking.
    let mut bt_ctx = ctx.fork();
    bt_ctx.assume(Formula::Or(vec![
        Formula::equal(t.clone(), u32_ty.clone()),
        Formula::equal(t.clone(), opt.clone()),
    ]));
    bt_ctx.assume(Formula::qualified(t.clone(), TypeQualifier::Optional));
    assert_entailed(&bt_ctx, Formula::equal(t.clone(), opt.clone()));

    // Ill-formed: non-Type term.
    assert!(matches!(
        ctx.prove(
            Formula::qualified(Term::Bool(true), TypeQualifier::Optional),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));

    // TypePredicate lowering & S-expr Display.
    let pred = TypePredicate::Qualified(opt.clone(), TypeQualifier::Optional);
    let lowered = Formula::from_predicate(&pred);
    assert_eq!(
        lowered.to_string(),
        "(qualified (optional (primitive u32)) optional)"
    );
    assert_entailed(&ctx, lowered);
}

#[test]
fn a05_has_slot_fields_indices_variants_has_field_bridge_and_backtracking() {
    let struct_id = id(30);
    let enum_id = id(31);
    let opaque_nom_id = id(32);
    let tuple_head = id(33);
    let list_head = id(34);

    let mut ctx = Context::default();
    ctx.admit_struct_fields(
        struct_id,
        vec![],
        vec![
            ("x".into(), Term::Primitive(Primitive::U32)),
            ("y".into(), Term::Primitive(Primitive::Bool)),
        ],
    );
    ctx.admit_enum_variants(enum_id, vec![], vec!["red".into(), "green".into()]);
    ctx.admit_normal_form_head(tuple_head, Role::Tuple);
    ctx.admit_normal_form_head(list_head, Role::TypeList);

    let point = Term::Nominal {
        declaration: struct_id,
        arguments: vec![],
    };
    let color = Term::Nominal {
        declaration: enum_id,
        arguments: vec![],
    };
    let opaque_nom = Term::Nominal {
        declaration: opaque_nom_id,
        arguments: vec![],
    };
    let record = Term::Record(vec![("len".into(), Term::Primitive(Primitive::Usize))]);
    let tup = Term::Tuple(vec![
        Term::Primitive(Primitive::U32),
        Term::Primitive(Primitive::Bool),
    ]);
    let list_ty = Term::NormalForm {
        head: list_head,
        sort: Sort::Type,
        arguments: vec![Term::Primitive(Primitive::Type)],
    };
    let nf_tup = Term::NormalForm {
        head: tuple_head,
        sort: Sort::Type,
        arguments: vec![Term::NominalValue {
            ty: Box::new(list_ty),
            variant: None,
            fields: vec![
                Term::Primitive(Primitive::U8),
                Term::Primitive(Primitive::U16),
            ],
        }],
    };
    let u32_ty = Term::Primitive(Primitive::U32);

    // Field slots on struct and record.
    assert_entailed(
        &ctx,
        Formula::has_slot(point.clone(), SlotSelector::Field(Arc::from("x"))),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(point.clone(), SlotSelector::Field(Arc::from("z"))).negate(),
    );
    assert_not_entailed(
        &ctx,
        Formula::has_slot(point.clone(), SlotSelector::Field(Arc::from("z"))),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(record.clone(), SlotSelector::Field(Arc::from("len"))),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(record, SlotSelector::Field(Arc::from("missing"))).negate(),
    );

    // Index slots on Tuple and NormalForm tuple head.
    assert_entailed(&ctx, Formula::has_slot(tup.clone(), SlotSelector::Index(0)));
    assert_entailed(&ctx, Formula::has_slot(tup.clone(), SlotSelector::Index(1)));
    assert_entailed(
        &ctx,
        Formula::has_slot(tup.clone(), SlotSelector::Index(2)).negate(),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(nf_tup.clone(), SlotSelector::Index(1)),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(nf_tup, SlotSelector::Index(2)).negate(),
    );

    // Variant slots on enum.
    assert_entailed(
        &ctx,
        Formula::has_slot(color.clone(), SlotSelector::Variant(Arc::from("red"))),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(color.clone(), SlotSelector::Variant(Arc::from("blue"))).negate(),
    );

    // Non-applicable closed heads refute all wrong slot kinds.
    assert_entailed(
        &ctx,
        Formula::has_slot(u32_ty.clone(), SlotSelector::Field(Arc::from("x"))).negate(),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(u32_ty.clone(), SlotSelector::Index(0)).negate(),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(u32_ty.clone(), SlotSelector::Variant(Arc::from("red"))).negate(),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(point.clone(), SlotSelector::Variant(Arc::from("x"))).negate(),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(color.clone(), SlotSelector::Field(Arc::from("red"))).negate(),
    );

    // Open rigid and opaque unregistered nominal stay Unknown (never falsely refuted!).
    let t = rigid_type(35);
    let u = rigid_type(36);
    assert_not_proved(
        &ctx,
        Formula::has_slot(t.clone(), SlotSelector::Field(Arc::from("x"))),
    );
    assert_not_proved(
        &ctx,
        Formula::has_slot(t.clone(), SlotSelector::Field(Arc::from("x"))).negate(),
    );
    assert_not_proved(
        &ctx,
        Formula::has_slot(opaque_nom.clone(), SlotSelector::Variant(Arc::from("a"))),
    );
    assert_not_proved(
        &ctx,
        Formula::has_slot(opaque_nom, SlotSelector::Variant(Arc::from("a"))).negate(),
    );

    // Bridge between `HasSlot(Field)` and `HasField`, plus EUF propagation.
    let mut bridge_ctx = ctx.fork();
    bridge_ctx.assume(Formula::HasField(HasFieldQuery {
        ty: t.clone(),
        field: Term::Symbol(Arc::from("x")),
    }));
    bridge_ctx.assume(Formula::equal(t.clone(), u.clone()));
    assert_entailed(
        &bridge_ctx,
        Formula::has_slot(u.clone(), SlotSelector::Field(Arc::from("x"))),
    );

    let mut reverse_bridge = ctx.fork();
    reverse_bridge.assume(Formula::has_slot(
        t.clone(),
        SlotSelector::Field(Arc::from("y")),
    ));
    assert_entailed(
        &reverse_bridge,
        Formula::HasField(HasFieldQuery {
            ty: t.clone(),
            field: Term::Symbol(Arc::from("y")),
        }),
    );

    // Backtracking over disjunction.
    let mut bt = ctx.fork();
    bt.assume(Formula::Or(vec![
        Formula::equal(t.clone(), u32_ty),
        Formula::equal(t.clone(), point.clone()),
    ]));
    bt.assume(Formula::has_slot(
        t.clone(),
        SlotSelector::Field(Arc::from("x")),
    ));
    assert_entailed(&bt, Formula::equal(t, point));

    // Ill-formed: non-Type subject.
    assert!(matches!(
        ctx.prove(
            Formula::has_slot(Term::Symbol(Arc::from("x")), SlotSelector::Index(0)),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));

    // TypePredicate lowering & Display.
    let pred = TypePredicate::HasSlot {
        subject: tup,
        slot: SlotSelector::Index(0),
    };
    let lowered = Formula::from_predicate(&pred);
    assert_eq!(
        lowered.to_string(),
        "(has-slot (tuple ((primitive u32) (primitive bool))) (index 0))"
    );
    assert_entailed(&ctx, lowered);
}

#[test]
fn a07_matches_wild_exact_head_tuple_or_non_propagation_and_backtracking() {
    let head_a = id(40);
    let head_b = id(41);
    let u32_ty = Term::Primitive(Primitive::U32);
    let u8_ty = Term::Primitive(Primitive::U8);
    let bool_ty = Term::Primitive(Primitive::Bool);
    let t = rigid_type(42);
    let u = rigid_type(43);

    let mut ctx = Context::default();
    ctx.admit_congruence(head_a);
    ctx.admit_nominal_kind(head_b, NominalKind::Struct);

    // Wild always matches.
    assert_entailed(
        &ctx,
        Formula::matches(MatchDomain::Type, t.clone(), MatchPattern::Wild),
    );
    assert_entailed(
        &ctx,
        Formula::matches(MatchDomain::Value, int_term(42), MatchPattern::Wild),
    );

    // Exact: EUF equality & concrete disjointness.
    let mut eq_ctx = ctx.fork();
    eq_ctx.assume(Formula::equal(t.clone(), u32_ty.clone()));
    assert_entailed(
        &eq_ctx,
        Formula::matches(
            MatchDomain::Type,
            t.clone(),
            MatchPattern::Exact(u32_ty.clone()),
        ),
    );
    assert_entailed(
        &eq_ctx,
        Formula::matches(
            MatchDomain::Type,
            t.clone(),
            MatchPattern::Exact(bool_ty.clone()),
        )
        .negate(),
    );
    assert_not_entailed(
        &eq_ctx,
        Formula::matches(
            MatchDomain::Type,
            t.clone(),
            MatchPattern::Exact(bool_ty.clone()),
        ),
    );

    // Value domain exact matching.
    assert_entailed(
        &ctx,
        Formula::matches(
            MatchDomain::Value,
            int_term(7),
            MatchPattern::Exact(int_term(7)),
        ),
    );
    assert_entailed(
        &ctx,
        Formula::matches(
            MatchDomain::Value,
            int_term(7),
            MatchPattern::Exact(int_term(8)),
        )
        .negate(),
    );

    // Head: delegates to HasHeadShape and does NOT blindly propagate across `NF == u8`.
    let nf = Term::NormalForm {
        head: head_a,
        sort: Sort::Type,
        arguments: vec![u8_ty.clone()],
    };
    let mut nf_ctx = ctx.fork();
    nf_ctx.assume(Formula::equal(nf.clone(), u8_ty.clone()));
    assert_entailed(
        &nf_ctx,
        Formula::matches(MatchDomain::Type, nf.clone(), MatchPattern::Head(head_a)),
    );
    assert_entailed(
        &nf_ctx,
        Formula::matches(MatchDomain::Type, u8_ty.clone(), MatchPattern::Head(head_a)).negate(),
    );

    // Tuple: elementwise matching, wrong length, and non-tuple refutation.
    let pair = Term::Tuple(vec![u32_ty.clone(), bool_ty.clone()]);
    assert_entailed(
        &ctx,
        Formula::matches(
            MatchDomain::Type,
            pair.clone(),
            MatchPattern::Tuple(vec![
                MatchPattern::Exact(u32_ty.clone()),
                MatchPattern::Wild,
            ]),
        ),
    );
    assert_entailed(
        &ctx,
        Formula::matches(
            MatchDomain::Type,
            pair.clone(),
            MatchPattern::Tuple(vec![MatchPattern::Wild]),
        )
        .negate(),
    );
    assert_entailed(
        &ctx,
        Formula::matches(
            MatchDomain::Type,
            u32_ty.clone(),
            MatchPattern::Tuple(vec![MatchPattern::Wild]),
        )
        .negate(),
    );

    // Or: true if any matches, false if all refute, Unknown if mixed false + unknown.
    assert_entailed(
        &ctx,
        Formula::matches(
            MatchDomain::Type,
            u32_ty.clone(),
            MatchPattern::Or(vec![
                MatchPattern::Exact(bool_ty.clone()),
                MatchPattern::Exact(u32_ty.clone()),
            ]),
        ),
    );
    assert_entailed(
        &ctx,
        Formula::matches(
            MatchDomain::Type,
            u8_ty.clone(),
            MatchPattern::Or(vec![
                MatchPattern::Exact(bool_ty.clone()),
                MatchPattern::Exact(u32_ty.clone()),
            ]),
        )
        .negate(),
    );
    assert_not_proved(
        &ctx,
        Formula::matches(
            MatchDomain::Type,
            t.clone(),
            MatchPattern::Or(vec![
                MatchPattern::Exact(bool_ty.clone()),
                MatchPattern::Exact(u.clone()),
            ]),
        ),
    );

    // Backtracking: (T == u32 \/ T == bool) /\ Matches(Type, T, Exact(bool)) => T == bool.
    let mut bt = ctx.fork();
    bt.assume(Formula::Or(vec![
        Formula::equal(t.clone(), u32_ty.clone()),
        Formula::equal(t.clone(), bool_ty.clone()),
    ]));
    bt.assume(Formula::matches(
        MatchDomain::Type,
        t.clone(),
        MatchPattern::Exact(bool_ty.clone()),
    ));
    assert_entailed(&bt, Formula::equal(t, bool_ty));

    // Ill-formed: domain/sort mismatch.
    assert!(matches!(
        ctx.prove(
            Formula::matches(MatchDomain::Type, int_term(1), MatchPattern::Wild),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));
    assert!(matches!(
        ctx.prove(
            Formula::matches(MatchDomain::Value, u32_ty.clone(), MatchPattern::Wild),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));

    // TypePredicate lowering & Display.
    let pred = TypePredicate::Matches {
        domain: MatchDomain::Type,
        subject: u32_ty.clone(),
        pattern: MatchPattern::Exact(u32_ty),
    };
    let lowered = Formula::from_predicate(&pred);
    assert_eq!(
        lowered.to_string(),
        "(matches type (primitive u32) (exact (primitive u32)))"
    );
    assert_entailed(&ctx, lowered);
}

#[test]
fn a08_compatible_reflexive_symmetric_congruent_non_transitive_and_refutable() {
    let ctx = Context::default();
    let a = rigid_type(50);
    let b = rigid_type(51);
    let c = rigid_type(52);
    let a2 = rigid_type(53);
    let u32_ty = Term::Primitive(Primitive::U32);
    let bool_ty = Term::Primitive(Primitive::Bool);

    // Reflexive.
    assert_entailed(
        &ctx,
        Formula::compatible(CompatibilityDomain::Type, a.clone(), a.clone()),
    );
    assert_entailed(
        &ctx,
        Formula::compatible(CompatibilityDomain::Value, int_term(5), int_term(5)),
    );

    // Symmetric.
    let mut sym = ctx.fork();
    sym.assume(Formula::compatible(
        CompatibilityDomain::Type,
        a.clone(),
        b.clone(),
    ));
    assert_entailed(
        &sym,
        Formula::compatible(CompatibilityDomain::Type, b.clone(), a.clone()),
    );

    // EUF congruence: Eq(a, b) => Compatible(a, b), and Eq(a, a2) => (Compatible(a, b) <=> Compatible(a2, b)).
    let mut eq_ctx = ctx.fork();
    eq_ctx.assume(Formula::equal(a.clone(), a2.clone()));
    assert_entailed(
        &eq_ctx,
        Formula::compatible(CompatibilityDomain::Type, a.clone(), a2.clone()),
    );
    eq_ctx.assume(Formula::compatible(
        CompatibilityDomain::Type,
        a.clone(),
        b.clone(),
    ));
    assert_entailed(
        &eq_ctx,
        Formula::compatible(CompatibilityDomain::Type, a2.clone(), b.clone()),
    );

    // CRITICAL: Explicitly NOT transitive!
    // Compatible(a, b) /\ Compatible(b, c) must NOT entail Compatible(a, c),
    // and must be consistent with !Compatible(a, c).
    let mut non_trans = ctx.fork();
    non_trans.assume(Formula::compatible(
        CompatibilityDomain::Type,
        a.clone(),
        b.clone(),
    ));
    non_trans.assume(Formula::compatible(
        CompatibilityDomain::Type,
        b.clone(),
        c.clone(),
    ));
    assert_not_proved(
        &non_trans,
        Formula::compatible(CompatibilityDomain::Type, a.clone(), c.clone()),
    );
    let mut non_trans_neg = non_trans.fork();
    non_trans_neg
        .assume(Formula::compatible(CompatibilityDomain::Type, a.clone(), c.clone()).negate());
    assert_not_proved(&non_trans_neg, Formula::False);

    // Concrete incompatible heads refute.
    assert_entailed(
        &ctx,
        Formula::compatible(CompatibilityDomain::Type, u32_ty.clone(), bool_ty.clone()).negate(),
    );
    assert_not_entailed(
        &ctx,
        Formula::compatible(CompatibilityDomain::Type, u32_ty.clone(), bool_ty.clone()),
    );
    assert_entailed(
        &ctx,
        Formula::compatible(CompatibilityDomain::Value, int_term(1), int_term(2)).negate(),
    );

    // Open rigids stay undetermined.
    assert_not_entailed(
        &ctx,
        Formula::compatible(CompatibilityDomain::Type, a.clone(), b.clone()),
    );

    // Backtracking: (a == u32 \/ a == bool) /\ Compatible(a, bool) => a == bool.
    let mut bt = ctx.fork();
    bt.assume(Formula::Or(vec![
        Formula::equal(a.clone(), u32_ty.clone()),
        Formula::equal(a.clone(), bool_ty.clone()),
    ]));
    bt.assume(Formula::compatible(
        CompatibilityDomain::Type,
        a.clone(),
        bool_ty.clone(),
    ));
    assert_entailed(&bt, Formula::equal(a, bool_ty.clone()));

    // Ill-formed: domain/sort mismatch.
    assert!(matches!(
        ctx.prove(
            Formula::compatible(CompatibilityDomain::Type, u32_ty.clone(), int_term(1)),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));

    // TypePredicate lowering & Display.
    let pred = TypePredicate::Compatible {
        domain: CompatibilityDomain::Type,
        left: u32_ty.clone(),
        right: u32_ty,
    };
    let lowered = Formula::from_predicate(&pred);
    assert_eq!(
        lowered.to_string(),
        "(compatible type (primitive u32) (primitive u32))"
    );
    assert_entailed(&ctx, lowered);
}

#[test]
fn a09_subtype_structural_transitivity_no_conversions_no_unsound_covariance() {
    let mut ctx = Context::default();
    let e1_id = id(60);
    let e2_id = id(61);
    ctx.admit_nominal_kind(e1_id, NominalKind::Enum);
    ctx.admit_nominal_kind(e2_id, NominalKind::Enum);
    let err1 = Term::Nominal {
        declaration: e1_id,
        arguments: vec![],
    };
    let err2 = Term::Nominal {
        declaration: e2_id,
        arguments: vec![],
    };

    let never = Term::Primitive(Primitive::Never);
    let u8_ty = Term::Primitive(Primitive::U8);
    let u32_ty = Term::Primitive(Primitive::U32);
    let bool_ty = Term::Primitive(Primitive::Bool);
    let a = rigid_type(62);
    let b = rigid_type(63);
    let c = rigid_type(64);
    let fn_ty = Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: u32_ty.clone(),
        }],
        result: Box::new(bool_ty.clone()),
    };
    let pure_fn_ty = Term::PureFunction(Box::new(fn_ty.clone()));

    // Reflexive & Eq => Subtype.
    assert_entailed(&ctx, Formula::subtype(a.clone(), a.clone()));
    let mut eq_ctx = ctx.fork();
    eq_ctx.assume(Formula::equal(a.clone(), b.clone()));
    assert_entailed(&eq_ctx, Formula::subtype(a.clone(), b.clone()));

    // Never <: T.
    assert_entailed(&ctx, Formula::subtype(never.clone(), u32_ty.clone()));
    assert_entailed(&ctx, Formula::subtype(never.clone(), a.clone()));

    // T <: ?T and T <: ??T, but NOT ?T <: T.
    let opt_u32 = Term::Optional(Box::new(u32_ty.clone()));
    let opt_opt_u32 = Term::Optional(Box::new(opt_u32.clone()));
    assert_entailed(&ctx, Formula::subtype(u32_ty.clone(), opt_u32.clone()));
    assert_entailed(&ctx, Formula::subtype(u32_ty.clone(), opt_opt_u32));
    assert_entailed(
        &ctx,
        Formula::subtype(a.clone(), Term::Optional(Box::new(a.clone()))),
    );
    assert_entailed(
        &ctx,
        Formula::subtype(opt_u32.clone(), u32_ty.clone()).negate(),
    );

    // T <: !E T and !R1 T <: !R2 T when R1 <= R2.
    let err_r1 = Term::error_result(vec![err1.clone()], u32_ty.clone());
    let err_r12 = Term::error_result(vec![err1.clone(), err2.clone()], u32_ty.clone());
    let err_r1_bool = Term::error_result(vec![err1.clone()], bool_ty.clone());
    assert_entailed(&ctx, Formula::subtype(u32_ty.clone(), err_r1.clone()));
    assert_entailed(&ctx, Formula::subtype(err_r1.clone(), err_r12.clone()));
    assert_entailed(
        &ctx,
        Formula::subtype(err_r12.clone(), err_r1.clone()).negate(),
    );
    assert_entailed(&ctx, Formula::subtype(err_r1.clone(), err_r1_bool).negate());

    // PureFunction(f) <: f, and NOT f <: PureFunction(f).
    assert_entailed(&ctx, Formula::subtype(pure_fn_ty.clone(), fn_ty.clone()));
    assert_entailed(
        &ctx,
        Formula::subtype(fn_ty.clone(), pure_fn_ty.clone()).negate(),
    );

    // CRITICAL: Conversions are NOT subtyping!
    assert_entailed(
        &ctx,
        Formula::subtype(u8_ty.clone(), u32_ty.clone()).negate(),
    );
    assert_not_entailed(&ctx, Formula::subtype(u8_ty.clone(), u32_ty.clone()));
    assert_entailed(
        &ctx,
        Formula::subtype(u32_ty.clone(), bool_ty.clone()).negate(),
    );

    // CRITICAL: No unsound covariance!
    assert_entailed(
        &ctx,
        Formula::subtype(Term::Optional(Box::new(never.clone())), opt_u32.clone()).negate(),
    );
    assert_entailed(
        &ctx,
        Formula::subtype(Term::Optional(Box::new(u8_ty.clone())), opt_u32.clone()).negate(),
    );
    assert_entailed(
        &ctx,
        Formula::subtype(
            Term::Pointer(Box::new(never.clone())),
            Term::Pointer(Box::new(u32_ty.clone())),
        )
        .negate(),
    );
    assert_entailed(
        &ctx,
        Formula::subtype(
            Term::Tuple(vec![never.clone()]),
            Term::Tuple(vec![u32_ty.clone()]),
        )
        .negate(),
    );

    // Transitivity over assumed edges + structural edges + concrete refutation of impossible chains.
    let mut trans = ctx.fork();
    trans.assume(Formula::subtype(a.clone(), b.clone()));
    trans.assume(Formula::subtype(b.clone(), c.clone()));
    assert_entailed(&trans, Formula::subtype(a.clone(), c.clone()));

    let mut trans_struct = ctx.fork();
    trans_struct.assume(Formula::subtype(a.clone(), u32_ty.clone()));
    assert_entailed(&trans_struct, Formula::subtype(a.clone(), opt_u32.clone()));

    let mut impossible_chain = ctx.fork();
    impossible_chain.assume(Formula::subtype(u8_ty.clone(), a.clone()));
    impossible_chain.assume(Formula::subtype(a.clone(), u32_ty.clone()));
    assert_entailed(&impossible_chain, Formula::False);

    // Backtracking: (a == u8 \/ a == Never) /\ Subtype(a, u32) => a == Never.
    let mut bt = ctx.fork();
    bt.assume(Formula::Or(vec![
        Formula::equal(a.clone(), u8_ty),
        Formula::equal(a.clone(), never.clone()),
    ]));
    bt.assume(Formula::subtype(a.clone(), u32_ty.clone()));
    assert_entailed(&bt, Formula::equal(a, never));

    // Ill-formed: non-Type operand.
    assert!(matches!(
        ctx.prove(
            Formula::subtype(int_term(0), u32_ty.clone()),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));

    // TypePredicate lowering & Display.
    let pred = TypePredicate::Subtype {
        sub: u32_ty.clone(),
        sup: opt_u32,
    };
    let lowered = Formula::from_predicate(&pred);
    assert_eq!(
        lowered.to_string(),
        "(subtype (primitive u32) (optional (primitive u32)))"
    );
    assert_entailed(&ctx, lowered);
}

#[test]
fn a14_a15_bitvec_unsigned_and_signed_order_isolation_bounds_and_validation() {
    let ctx = Context::default();
    let x = rigid_val(70);
    let y = rigid_val(71);
    let z = rigid_val(72);

    // Concrete 8-bit BitVec constants: 0x01 (u=1, s=+1) vs 0xFF (u=255, s=-1).
    let bv_0 = bv(8, &[0x00]);
    let bv_1 = bv(8, &[0x01]);
    let bv_127 = bv(8, &[0x7F]);
    let bv_128 = bv(8, &[0x80]); // u=128, s=-128
    let bv_255 = bv(8, &[0xFF]); // u=255, s=-1

    // Unsigned order: 0 <=_u 1 <=_u 127 <=_u 128 <=_u 255.
    assert_entailed(
        &ctx,
        Formula::bv_unsigned_le(bv_1.clone(), bv_255.clone(), 8),
    );
    assert_entailed(
        &ctx,
        Formula::bv_unsigned_le(bv_255.clone(), bv_1.clone(), 8).negate(),
    );
    assert_not_entailed(
        &ctx,
        Formula::bv_unsigned_le(bv_255.clone(), bv_1.clone(), 8),
    );
    assert_entailed(
        &ctx,
        Formula::bv_unsigned_le(int_term(10), bv_255.clone(), 8),
    );

    // Signed order: -128 (0x80) <=_s -1 (0xFF) <=_s 0 <=_s 1 <=_s 127 (0x7F).
    assert_entailed(&ctx, Formula::bv_signed_le(bv_255.clone(), bv_1.clone(), 8));
    assert_entailed(
        &ctx,
        Formula::bv_signed_le(bv_128.clone(), bv_255.clone(), 8),
    );
    assert_entailed(
        &ctx,
        Formula::bv_signed_le(bv_1.clone(), bv_255.clone(), 8).negate(),
    );
    assert_not_entailed(&ctx, Formula::bv_signed_le(bv_1.clone(), bv_255.clone(), 8));
    assert_entailed(
        &ctx,
        Formula::bv_signed_le(int_term(-128), bv_128.clone(), 8),
    );
    assert_entailed(&ctx, Formula::bv_signed_le(int_term(-1), int_term(0), 8));

    // Extremal bounds for symbolic x:
    // Unsigned: 0 <=_u x and x <=_u 255.
    assert_entailed(&ctx, Formula::bv_unsigned_le(bv_0.clone(), x.clone(), 8));
    assert_entailed(&ctx, Formula::bv_unsigned_le(x.clone(), bv_255.clone(), 8));
    // Signed: -128 <=_s x and x <=_s 127.
    assert_entailed(&ctx, Formula::bv_signed_le(bv_128.clone(), x.clone(), 8));
    assert_entailed(&ctx, Formula::bv_signed_le(x.clone(), bv_127.clone(), 8));

    // Reflexivity and Transitivity.
    assert_entailed(&ctx, Formula::bv_unsigned_le(x.clone(), x.clone(), 8));
    assert_entailed(&ctx, Formula::bv_signed_le(x.clone(), x.clone(), 8));

    let mut trans_u = ctx.fork();
    trans_u.assume(Formula::bv_unsigned_le(x.clone(), y.clone(), 8));
    trans_u.assume(Formula::bv_unsigned_le(y.clone(), z.clone(), 8));
    assert_entailed(&trans_u, Formula::bv_unsigned_le(x.clone(), z.clone(), 8));

    let mut trans_s = ctx.fork();
    trans_s.assume(Formula::bv_signed_le(x.clone(), y.clone(), 8));
    trans_s.assume(Formula::bv_signed_le(y.clone(), z.clone(), 8));
    assert_entailed(&trans_s, Formula::bv_signed_le(x.clone(), z.clone(), 8));

    // Tight squeeze: 0 <_u x <_u 1 has no 8-bit solution -> UNSAT!
    let mut squeeze = ctx.fork();
    squeeze.assume(Formula::bv_unsigned_le(x.clone(), bv_0.clone(), 8).negate()); // 0 < x
    squeeze.assume(Formula::bv_unsigned_le(bv_1.clone(), x.clone(), 8).negate()); // x < 1
    assert_entailed(&squeeze, Formula::False);

    // CRITICAL: Signed and Unsigned domains NEVER mix!
    let mut no_mix_sign = ctx.fork();
    no_mix_sign.assume(Formula::bv_unsigned_le(x.clone(), y.clone(), 8));
    assert_not_proved(&no_mix_sign, Formula::bv_signed_le(x.clone(), y.clone(), 8));

    let mut no_mix_sign2 = ctx.fork();
    no_mix_sign2.assume(Formula::bv_signed_le(x.clone(), y.clone(), 8));
    assert_not_proved(
        &no_mix_sign2,
        Formula::bv_unsigned_le(x.clone(), y.clone(), 8),
    );

    // CRITICAL: Different widths NEVER mix!
    let mut no_mix_width = ctx.fork();
    no_mix_width.assume(Formula::bv_unsigned_le(x.clone(), y.clone(), 8));
    assert_not_proved(
        &no_mix_width,
        Formula::bv_unsigned_le(x.clone(), y.clone(), 16),
    );

    // Open symbolic relation stays Unknown.
    assert_not_proved(&ctx, Formula::bv_unsigned_le(x.clone(), y.clone(), 8));
    assert_not_proved(
        &ctx,
        Formula::bv_unsigned_le(x.clone(), y.clone(), 8).negate(),
    );

    // CDCL backtracking over BV disjunction.
    let mut bt = ctx.fork();
    bt.assume(Formula::Or(vec![
        Formula::bv_unsigned_le(bv_255.clone(), bv_0.clone(), 8),
        Formula::bv_unsigned_le(x.clone(), y.clone(), 8),
    ]));
    assert_entailed(&bt, Formula::bv_unsigned_le(x.clone(), y.clone(), 8));

    // Ill-formed cases: width == 0, mismatched BitVec width, out-of-range integer, Type operand.
    assert!(matches!(
        ctx.prove(
            Formula::bv_unsigned_le(x.clone(), y.clone(), 0),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));
    assert!(matches!(
        ctx.prove(
            Formula::bv_signed_le(x.clone(), y.clone(), 0),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));
    assert!(matches!(
        ctx.prove(
            Formula::bv_unsigned_le(bv(16, &[1]), bv_1.clone(), 8),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));
    assert!(matches!(
        ctx.prove(
            Formula::bv_unsigned_le(int_term(-1), int_term(0), 8),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));
    assert!(matches!(
        ctx.prove(
            Formula::bv_signed_le(int_term(128), int_term(0), 8),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));
    assert!(matches!(
        ctx.prove(
            Formula::bv_unsigned_le(Term::Primitive(Primitive::U8), bv_1.clone(), 8),
            Budget::default()
        ),
        Outcome::IllFormed(_)
    ));

    // TypePredicate lowering & Display.
    let pred_u = TypePredicate::BvUnsignedLe {
        left: bv_0.clone(),
        right: bv_1.clone(),
        width: 8,
    };
    let pred_s = TypePredicate::BvSignedLe {
        left: bv_255,
        right: bv_1,
        width: 8,
    };
    let lowered_u = Formula::from_predicate(&pred_u);
    let lowered_s = Formula::from_predicate(&pred_s);
    assert!(lowered_u.to_string().starts_with("(bv-unsigned-le 8 "));
    assert!(lowered_s.to_string().starts_with("(bv-signed-le 8 "));
    assert_entailed(&ctx, lowered_u);
    assert_entailed(&ctx, lowered_s);
}

#[test]
fn a19_predicate_call_congruence_opaque_unknown_unfolding_and_bounded_recursion() {
    let opaque_pred = id(80);
    let valid_slot_pred = id(81);
    let is_runtime_opt_pred = id(82);
    let recursive_pred = id(83);
    let param_idx = id(84);
    let param_len = id(85);
    let param_t = id(86);

    let t = rigid_type(87);
    let u = rigid_type(88);
    let u32_ty = Term::Primitive(Primitive::U32);

    // 1. Unregistered / opaque predicate stays Unknown (NEVER False!).
    let base_ctx = Context::default();
    assert!(matches!(
        base_ctx.prove(
            Formula::predicate_call(opaque_pred, vec![u32_ty.clone()], vec![]),
            Budget::default(),
        ),
        Outcome::Unknown { .. }
    ));
    assert!(matches!(
        base_ctx.prove(
            Formula::predicate_call(opaque_pred, vec![u32_ty.clone()], vec![]).negate(),
            Budget::default(),
        ),
        Outcome::Unknown { .. }
    ));

    // 2. EUF congruence on opaque predicate calls.
    let mut cong_ctx = base_ctx.fork();
    cong_ctx.assume(Formula::predicate_call(
        opaque_pred,
        vec![t.clone()],
        vec![],
    ));
    cong_ctx.assume(Formula::equal(t.clone(), u.clone()));
    assert_entailed(
        &cong_ctx,
        Formula::predicate_call(opaque_pred, vec![u.clone()], vec![]),
    );
    // Scope isolation: parent cannot replay proof from child.
    let Outcome::Entailed(cong_proof) = cong_ctx.prove(
        Formula::predicate_call(opaque_pred, vec![u.clone()], vec![]),
        Budget::default(),
    ) else {
        panic!("expected congruence entailment");
    };
    assert_eq!(
        base_ctx.verify_proof(&cong_proof, Budget::default()),
        Err(ProofError::Invalid)
    );

    // 3. Registered predicate rule: `valid_slot(index, length) := 0 <= index /\ index < length`
    //    (directly from `docs/type/propositional-constraints/atoms.md`!).
    let mut theory = DeclarationTheory::default();
    theory.register_predicate_rule(
        valid_slot_pred,
        vec![
            DeclarationParameter {
                declaration: param_idx,
                sort: Sort::ComptimeValue,
            },
            DeclarationParameter {
                declaration: param_len,
                sort: Sort::ComptimeValue,
            },
        ],
        Formula::And(vec![
            Formula::int_le(
                IntegerTerm::constant(0),
                IntegerTerm::variable(param_idx, 0),
            ),
            Formula::int_le(
                IntegerTerm::variable(param_idx, 1),
                IntegerTerm::variable(param_len, 0),
            ),
        ]),
    );
    // Registered type predicate rule: `is_runtime_opt(T) := InUniverse(T, Runtime) /\ Qualified(T, Optional)`.
    theory.register_predicate_rule(
        is_runtime_opt_pred,
        vec![DeclarationParameter {
            declaration: param_t,
            sort: Sort::Type,
        }],
        Formula::And(vec![
            Formula::in_universe(
                Term::Rigid {
                    declaration: param_t,
                    sort: Sort::Type,
                },
                Universe::Runtime,
            ),
            Formula::qualified(
                Term::Rigid {
                    declaration: param_t,
                    sort: Sort::Type,
                },
                TypeQualifier::Optional,
            ),
        ]),
    );
    // Recursive predicate rule: must terminate cleanly at bounded depth and remain Unknown.
    theory.register_predicate_rule(
        recursive_pred,
        vec![DeclarationParameter {
            declaration: param_t,
            sort: Sort::Type,
        }],
        Formula::predicate_call(
            recursive_pred,
            vec![Term::Rigid {
                declaration: param_t,
                sort: Sort::Type,
            }],
            vec![recursive_pred],
        ),
    );

    let reg_ctx = theory.into_context();

    // `valid_slot(2, 4)` is entailed; `not valid_slot(4, 4)` is entailed; `valid_slot(4, 4)` is refuted with witness.
    assert_entailed(
        &reg_ctx,
        Formula::predicate_call(valid_slot_pred, vec![int_term(2), int_term(4)], vec![]),
    );
    assert_entailed(
        &reg_ctx,
        Formula::predicate_call(valid_slot_pred, vec![int_term(4), int_term(4)], vec![]).negate(),
    );
    assert_not_entailed(
        &reg_ctx,
        Formula::predicate_call(valid_slot_pred, vec![int_term(4), int_term(4)], vec![]),
    );

    // `is_runtime_opt(?u32)` entailed; `is_runtime_opt(?Integer)` refuted; `is_runtime_opt(u32)` refuted.
    let opt_u32 = Term::Optional(Box::new(u32_ty.clone()));
    let opt_int = Term::Optional(Box::new(Term::Primitive(Primitive::Integer)));
    assert_entailed(
        &reg_ctx,
        Formula::predicate_call(is_runtime_opt_pred, vec![opt_u32.clone()], vec![]),
    );
    assert_entailed(
        &reg_ctx,
        Formula::predicate_call(is_runtime_opt_pred, vec![opt_int], vec![]).negate(),
    );
    assert_entailed(
        &reg_ctx,
        Formula::predicate_call(is_runtime_opt_pred, vec![u32_ty.clone()], vec![]).negate(),
    );

    // Bounded recursion terminates cleanly as Unknown (never loops, never falsely refutes).
    assert!(matches!(
        reg_ctx.prove(
            Formula::predicate_call(recursive_pred, vec![u32_ty.clone()], vec![recursive_pred]),
            Budget::default(),
        ),
        Outcome::Unknown { .. }
    ));

    // CDCL backtracking with unfolded registered predicate.
    let mut bt = reg_ctx.fork();
    bt.assume(Formula::Or(vec![
        Formula::equal(t.clone(), u32_ty.clone()),
        Formula::equal(t.clone(), opt_u32.clone()),
    ]));
    bt.assume(Formula::predicate_call(
        is_runtime_opt_pred,
        vec![t.clone()],
        vec![],
    ));
    assert_entailed(&bt, Formula::equal(t, opt_u32));

    // Ill-formed: arity mismatch against registered rule, and out-of-scope bound argument.
    assert!(matches!(
        reg_ctx.prove(
            Formula::predicate_call(valid_slot_pred, vec![int_term(2)], vec![]),
            Budget::default(),
        ),
        Outcome::IllFormed(_)
    ));
    assert!(matches!(
        reg_ctx.prove(
            Formula::predicate_call(
                is_runtime_opt_pred,
                vec![Term::Bound {
                    depth: 0,
                    index: 0,
                    sort: Sort::Type,
                }],
                vec![],
            ),
            Budget::default(),
        ),
        Outcome::IllFormed(_)
    ));

    // TypePredicate lowering & Display (with and without dependencies).
    let pred = TypePredicate::PredicateCall {
        definition: valid_slot_pred,
        arguments: vec![int_term(2), int_term(4)],
    };
    let lowered = Formula::from_predicate(&pred);
    assert!(
        lowered
            .to_string()
            .starts_with("(predicate-call (declaration (package 500) (local 81)) ")
    );
    assert_entailed(&reg_ctx, lowered);

    let with_deps = Formula::predicate_call(opaque_pred, vec![u32_ty], vec![id(99)]);
    assert!(
        with_deps
            .to_string()
            .contains("(dependencies (declaration (package 500) (local 99)))")
    );
}
