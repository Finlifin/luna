//! Wishlist 05 (`WL-05-05..10`) complete PTC A01–A19 acceptance matrix.
//!
//! Covers every core PTC atom (A01–A19), cross-theory interactions (`ROW`, `BV`, `INT`,
//! `TYPE`, `LAYOUT`, `REL`, `MATCH`, `TRAIT`, `PRED`), anonymous `Term::Record` support,
//! `Term::AnyType` non-transitive compatibility, parameterized `NotSized` comptime-only
//! rejection, and strict scoped-effect vs unordered-error row separation.
use comptime_runtime::{Budget as RuntimeBudget, Integer, bitvec::BitVec};
use nir::{
    CompatibilityDomain, DeclarationId, DeclarationParameter, MatchDomain, MatchPattern,
    NominalKind, Primitive, SlotSelector, Sort, Term, TypeQualifier, Universe, effects::Operation,
    normal_forms::Role,
};
use ptc::{
    Budget, Context, DeclarationTheory, Formula, HasFieldQuery, IntegerTerm, Outcome, ProofError,
    RowKind, RowLabel, TraitQuery, TypeKind,
};
use std::sync::Arc;

fn id(local: u32) -> DeclarationId {
    DeclarationId {
        package: 705,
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

fn assert_entailed(ctx: &Context, goal: Formula) {
    let outcome = ctx.prove(goal.clone(), Budget::default());
    let Outcome::Entailed(proof) = outcome else {
        panic!("expected Entailed for {goal}, got {outcome}");
    };
    ctx.verify_proof(&proof, Budget::default())
        .expect("proof replay must succeed");
}

fn assert_not_entailed(ctx: &Context, goal: Formula) {
    let outcome = ctx.prove(goal.clone(), Budget::default());
    let Outcome::NotEntailed(witness) = outcome else {
        panic!("expected NotEntailed for {goal}, got {outcome}");
    };
    ctx.verify_witness(&witness, Budget::default())
        .expect("witness verification must succeed");
}

fn assert_not_proved(ctx: &Context, goal: Formula) {
    let outcome = ctx.prove(goal.clone(), Budget::default());
    assert!(
        !matches!(outcome, Outcome::Entailed(_)),
        "expected non-entailment for {goal}, got {outcome}"
    );
}

fn assert_ill_formed(ctx: &Context, goal: Formula) {
    let outcome = ctx.prove(goal.clone(), Budget::default());
    assert!(
        matches!(outcome, Outcome::IllFormed(_)),
        "expected IllFormed for {goal}, got {outcome}"
    );
}

#[test]
fn a01_a02_a03_a04_eq_kind_universe_and_qualified_matrix() {
    let mut ctx = Context::default();
    let nf_head = id(1);
    let newtype_id = id(2);
    let struct_id = id(3);
    ctx.admit_nominal_kind(newtype_id, NominalKind::Newtype);
    ctx.admit_nominal_kind(struct_id, NominalKind::Struct);

    let u32_ty = Term::Primitive(Primitive::U32);
    let i32_ty = Term::Primitive(Primitive::I32);
    let char_ty = Term::Primitive(Primitive::Char);
    let rec_ty = Term::Record(vec![
        ("id".into(), Term::Primitive(Primitive::U64)),
        ("ok".into(), Term::Primitive(Primitive::Bool)),
    ]);
    let ct_rec_ty = Term::Record(vec![("n".into(), Term::Primitive(Primitive::Integer))]);
    let nt_ty = Term::Nominal {
        declaration: newtype_id,
        arguments: vec![],
    };
    let opaque_nf = Term::NormalForm {
        head: nf_head,
        sort: Sort::Type,
        arguments: vec![u32_ty.clone()],
    };

    // A01: opaque normal-form heads do not unfold to their arguments.
    assert_not_proved(&ctx, Formula::equal(opaque_nf.clone(), u32_ty.clone()));

    // A02: Kind on scalars, records, and newtype isolation.
    assert_entailed(&ctx, Formula::kind(char_ty.clone(), TypeKind::Char));
    assert_entailed(
        &ctx,
        Formula::kind(u32_ty.clone(), TypeKind::UnsignedInteger),
    );
    assert_entailed(&ctx, Formula::kind(u32_ty.clone(), TypeKind::Integer));
    assert_entailed(&ctx, Formula::kind(i32_ty.clone(), TypeKind::SignedInteger));
    assert_entailed(&ctx, Formula::kind(rec_ty.clone(), TypeKind::Record));
    assert_entailed(
        &ctx,
        Formula::kind(rec_ty.clone(), TypeKind::Nominal(NominalKind::Struct)).negate(),
    );
    assert_entailed(
        &ctx,
        Formula::kind(nt_ty.clone(), TypeKind::Nominal(NominalKind::Newtype)),
    );
    // Newtype never inherits underlying scalar classification.
    assert_entailed(&ctx, Formula::kind(nt_ty, TypeKind::Integer).negate());

    // A03: InUniverse distinguishes runtime records from comptime-only records.
    assert_entailed(
        &ctx,
        Formula::in_universe(rec_ty.clone(), Universe::Runtime),
    );
    assert_entailed(
        &ctx,
        Formula::in_universe(ct_rec_ty.clone(), Universe::Comptime),
    );
    assert_entailed(
        &ctx,
        Formula::in_universe(ct_rec_ty, Universe::Runtime).negate(),
    );
    assert_entailed(
        &ctx,
        Formula::in_universe(Term::ReachabilityType, Universe::Comptime),
    );
    assert_entailed(
        &ctx,
        Formula::in_universe(Term::ReachabilityType, Universe::Runtime).negate(),
    );

    // A04: Qualified preserves nested `?` layers (`??u32 != ?u32`) and distinguishes axes.
    let opt = Term::Optional(Box::new(u32_ty.clone()));
    let opt2 = Term::Optional(Box::new(opt.clone()));
    assert_entailed(
        &ctx,
        Formula::qualified(opt.clone(), TypeQualifier::Optional),
    );
    assert_entailed(
        &ctx,
        Formula::qualified(opt2.clone(), TypeQualifier::Optional),
    );
    assert_entailed(&ctx, Formula::equal(opt, opt2).negate());
}

#[test]
fn a05_a06_a07_slots_fields_head_shape_and_matches_on_records_and_nf() {
    let mut ctx = Context::default();
    let struct_id = id(10);
    let enum_id = id(11);
    let array_head = id(12);
    let list_head = id(13);
    let tuple_head = id(14);
    ctx.admit_struct_fields(
        struct_id,
        vec![],
        vec![("x".into(), Term::Primitive(Primitive::U32))],
    );
    ctx.admit_enum_variants(enum_id, vec![], vec!["ok".into(), "err".into()]);
    ctx.admit_normal_form_head(array_head, Role::Array);
    ctx.admit_normal_form_head(list_head, Role::TypeList);
    ctx.admit_normal_form_head(tuple_head, Role::Tuple);

    let record = Term::Record(vec![
        ("id".into(), Term::Primitive(Primitive::U64)),
        ("name".into(), Term::Primitive(Primitive::Str)),
    ]);
    let array_ty = Term::NormalForm {
        head: array_head,
        sort: Sort::Type,
        arguments: vec![
            Term::Primitive(Primitive::U8),
            Term::Integer(Integer::from_i128(4)),
        ],
    };

    // A05: Record fields & refutation of fields on closed builtin Array NF head.
    assert_entailed(
        &ctx,
        Formula::HasField(HasFieldQuery {
            ty: record.clone(),
            field: Term::Symbol(Arc::from("id")),
        }),
    );
    assert_entailed(
        &ctx,
        Formula::HasField(HasFieldQuery {
            ty: record.clone(),
            field: Term::Symbol(Arc::from("missing")),
        })
        .negate(),
    );
    assert_entailed(
        &ctx,
        Formula::HasField(HasFieldQuery {
            ty: array_ty.clone(),
            field: Term::Symbol(Arc::from("len")),
        })
        .negate(),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(record, SlotSelector::Field(Arc::from("name"))),
    );
    assert_entailed(
        &ctx,
        Formula::has_slot(
            Term::Nominal {
                declaration: enum_id,
                arguments: vec![],
            },
            SlotSelector::Variant(Arc::from("ok")),
        ),
    );

    // A06: HasHeadShape does not propagate across semantic Eq.
    let mut head_ctx = ctx.fork();
    let nf_ty = Term::NormalForm {
        head: id(15),
        sort: Sort::Type,
        arguments: vec![Term::Primitive(Primitive::U32)],
    };
    head_ctx.assume(Formula::equal(
        nf_ty.clone(),
        Term::Primitive(Primitive::U32),
    ));
    assert_entailed(&head_ctx, Formula::has_head_shape(nf_ty, id(15)));
    assert_entailed(
        &head_ctx,
        Formula::has_head_shape(Term::Primitive(Primitive::U32), id(15)).negate(),
    );

    // A07: Matches supports Or, Tuple, Exact, Wild without generating bindings.
    assert_entailed(
        &ctx,
        Formula::matches(
            MatchDomain::Type,
            Term::Tuple(vec![
                Term::Primitive(Primitive::U32),
                Term::Primitive(Primitive::Bool),
            ]),
            MatchPattern::Tuple(vec![
                MatchPattern::Exact(Term::Primitive(Primitive::U32)),
                MatchPattern::Wild,
            ]),
        ),
    );
}

#[test]
fn a08_a09_a10_compatible_any_non_transitive_subtype_and_trait() {
    let ctx = Context::default();
    let u32_ty = Term::Primitive(Primitive::U32);
    let bool_ty = Term::Primitive(Primitive::Bool);
    let a = rigid_type(20);
    let b = rigid_type(21);

    // A08: `Any` is compatible with every Type, WITHOUT inducing transitivity!
    assert_entailed(
        &ctx,
        Formula::compatible(CompatibilityDomain::Type, u32_ty.clone(), Term::AnyType),
    );
    assert_entailed(
        &ctx,
        Formula::compatible(CompatibilityDomain::Type, Term::AnyType, bool_ty.clone()),
    );
    assert_entailed(
        &ctx,
        Formula::compatible(CompatibilityDomain::Type, a.clone(), Term::AnyType),
    );
    assert_entailed(
        &ctx,
        Formula::compatible(CompatibilityDomain::Type, u32_ty.clone(), bool_ty.clone()).negate(),
    );
    let mut non_trans = ctx.fork();
    non_trans.assume(Formula::compatible(
        CompatibilityDomain::Type,
        a.clone(),
        Term::AnyType,
    ));
    non_trans.assume(Formula::compatible(
        CompatibilityDomain::Type,
        Term::AnyType,
        b.clone(),
    ));
    assert_not_proved(
        &non_trans,
        Formula::compatible(CompatibilityDomain::Type, a.clone(), b.clone()),
    );

    // A09: Subtype directionality & no conversions.
    assert_entailed(
        &ctx,
        Formula::subtype(Term::Primitive(Primitive::Never), a.clone()),
    );
    assert_entailed(
        &ctx,
        Formula::subtype(u32_ty.clone(), Term::Optional(Box::new(u32_ty.clone()))),
    );
    assert_entailed(
        &ctx,
        Formula::subtype(Term::Primitive(Primitive::U8), u32_ty.clone()).negate(),
    );

    // A10: Trait propagation via EUF + scope isolation.
    let copy_trait = id(25);
    let mut tr_ctx = ctx.fork();
    tr_ctx.assume(Formula::Trait(TraitQuery {
        interface: copy_trait,
        subject: a.clone(),
        arguments: vec![],
    }));
    tr_ctx.assume(Formula::equal(a.clone(), b.clone()));
    let goal = Formula::Trait(TraitQuery {
        interface: copy_trait,
        subject: b,
        arguments: vec![],
    });
    let Outcome::Entailed(proof) = tr_ctx.prove(goal.clone(), Budget::default()) else {
        panic!("expected trait EUF entailment");
    };
    assert_eq!(
        ctx.verify_proof(&proof, Budget::default()),
        Err(ProofError::Invalid)
    );
}

#[test]
fn a11_not_sized_rejects_comptime_only_including_parameterized_structs() {
    let mut ctx = Context::default();
    let boxed_id = id(30);
    let param_t = id(31);
    ctx.admit_struct_fields(
        boxed_id,
        vec![DeclarationParameter {
            declaration: param_t,
            sort: Sort::Type,
        }],
        vec![(
            "inner".into(),
            Term::Rigid {
                declaration: param_t,
                sort: Sort::Type,
            },
        )],
    );

    let boxed_u32 = Term::Nominal {
        declaration: boxed_id,
        arguments: vec![Term::Primitive(Primitive::U32)],
    };
    let boxed_int = Term::Nominal {
        declaration: boxed_id,
        arguments: vec![Term::Primitive(Primitive::Integer)],
    };
    let boxed_open = Term::Nominal {
        declaration: boxed_id,
        arguments: vec![rigid_type(32)],
    };

    // Concrete runtime instantiation is sized (`not NotSized`).
    assert_entailed(&ctx, Formula::not_sized(boxed_u32).negate());
    // Comptime-only instantiation MUST be IllFormed (even negated!).
    assert_ill_formed(&ctx, Formula::not_sized(boxed_int.clone()));
    assert_ill_formed(&ctx, Formula::not_sized(boxed_int).negate());
    assert_ill_formed(
        &ctx,
        Formula::not_sized(Term::Primitive(Primitive::Integer)),
    );
    assert_ill_formed(&ctx, Formula::not_sized(Term::ReachabilityType));
    // Open generic instantiation stays Unknown (neither entailed nor refuted).
    assert_not_proved(&ctx, Formula::not_sized(boxed_open.clone()));
    assert_not_proved(&ctx, Formula::not_sized(boxed_open).negate());
}

#[test]
fn a12_a13_a14_a15_integer_congruence_and_bitvec_domain_isolation() {
    let ctx = Context::default();
    let x = id(40);
    let y = id(41);

    // A12 + A13: Alignment congruence `x == 0 (mod 8)` and `1 <= x <= 7` is UNSAT.
    let mut align_ctx = ctx.fork();
    align_ctx.assume(Formula::int_le(
        IntegerTerm::constant(1),
        IntegerTerm::variable(x, 0),
    ));
    align_ctx.assume(Formula::int_le(
        IntegerTerm::variable(x, 0),
        IntegerTerm::constant(7),
    ));
    align_ctx.assume(Formula::int_congruent(IntegerTerm::variable(x, 0), 0, 8));
    assert_entailed(&align_ctx, Formula::False);

    // A13: CRT contradiction `x == 0 (mod 4) /\ x == 1 (mod 2)` -> UNSAT.
    let mut crt_ctx = ctx.fork();
    crt_ctx.assume(Formula::int_congruent(IntegerTerm::variable(x, 0), 0, 4));
    crt_ctx.assume(Formula::int_congruent(IntegerTerm::variable(x, 0), 1, 2));
    assert_entailed(&crt_ctx, Formula::False);

    // A13: Fixed-difference propagation `y == x + 4` and `x == 0 (mod 8)` => `y == 4 (mod 8)`.
    let mut shift_ctx = ctx.fork();
    shift_ctx.assume(Formula::int_le(
        IntegerTerm::variable(x, 4),
        IntegerTerm::variable(y, 0),
    ));
    shift_ctx.assume(Formula::int_le(
        IntegerTerm::variable(y, 0),
        IntegerTerm::variable(x, 4),
    ));
    shift_ctx.assume(Formula::int_congruent(IntegerTerm::variable(x, 0), 0, 8));
    assert_entailed(
        &shift_ctx,
        Formula::int_congruent(IntegerTerm::variable(y, 0), 4, 8),
    );

    // A13: Non-positive modulus is IllFormed.
    assert_ill_formed(
        &ctx,
        Formula::int_congruent(IntegerTerm::variable(x, 0), 0, 0),
    );
    assert_ill_formed(
        &ctx,
        Formula::int_congruent(IntegerTerm::variable(x, 0), 0, -4),
    );

    // A14 & A15: Unsigned vs Signed BitVec separation at 8-bit boundary (0xFF = 255u = -1s).
    let bv_1 = bv(8, &[1]);
    let bv_ff = bv(8, &[0xFF]);
    assert_entailed(
        &ctx,
        Formula::bv_unsigned_le(bv_1.clone(), bv_ff.clone(), 8),
    );
    assert_entailed(&ctx, Formula::bv_signed_le(bv_ff.clone(), bv_1.clone(), 8));
    assert_not_entailed(&ctx, Formula::bv_unsigned_le(bv_ff, bv_1, 8));

    let v1 = rigid_val(42);
    let v2 = rigid_val(43);
    let mut mix = ctx.fork();
    mix.assume(Formula::bv_unsigned_le(v1.clone(), v2.clone(), 8));
    assert_not_proved(&mix, Formula::bv_signed_le(v1.clone(), v2.clone(), 8));
    assert_not_proved(&mix, Formula::bv_unsigned_le(v1, v2, 16));
}

#[test]
fn a16_a17_a18_a19_rows_scoped_effect_rejection_and_predicate_calls() {
    let mut ctx = Context::default();
    let err_a_id = id(50);
    let err_b_id = id(51);
    let eff_io_id = id(52);
    ctx.admit_nominal_kind(err_a_id, NominalKind::Enum);
    ctx.admit_nominal_kind(err_b_id, NominalKind::Enum);

    let err_a = Term::Nominal {
        declaration: err_a_id,
        arguments: vec![],
    };
    let err_b = Term::Nominal {
        declaration: err_b_id,
        arguments: vec![],
    };
    let u32_ty = Term::Primitive(Primitive::U32);
    let row_a = Term::error_result(vec![err_a.clone()], u32_ty.clone());
    let row_b = Term::error_result(vec![err_b.clone()], u32_ty.clone());
    let row_ab = Term::error_result(vec![err_a.clone(), err_b.clone()], u32_ty.clone());
    let io_op = Operation {
        declaration: eff_io_id,
        arguments: vec![],
    };
    let eff_row = Term::Computation {
        effects: vec![io_op.clone()],
        result: Box::new(u32_ty.clone()),
    };

    // A16–A18 positive & negative error rows.
    assert_entailed(
        &ctx,
        Formula::row_contains(
            RowKind::Error,
            row_ab.clone(),
            RowLabel::Error(err_a.clone()),
        ),
    );
    assert_entailed(
        &ctx,
        Formula::row_contains(
            RowKind::Error,
            row_a.clone(),
            RowLabel::Error(err_b.clone()),
        )
        .negate(),
    );
    assert_entailed(&ctx, Formula::row_subset(row_a.clone(), row_ab.clone()));
    assert_entailed(&ctx, Formula::row_disjoint(row_a.clone(), row_b.clone()));
    assert_entailed(
        &ctx,
        Formula::row_contains(
            RowKind::Effect,
            eff_row.clone(),
            RowLabel::Effect(io_op.clone()),
        ),
    );

    // Transitive RowSubset + RowDisjoint + RowContains contradiction:
    // R1 <= R2, Disjoint(R2, S), E in R1, E in S => UNSAT!
    let r1 = rigid_type(53);
    let r2 = rigid_type(54);
    let s = rigid_type(55);
    let mut row_ctx = ctx.fork();
    row_ctx.assume(Formula::row_subset(r1.clone(), r2.clone()));
    row_ctx.assume(Formula::row_disjoint(r2, s.clone()));
    row_ctx.assume(Formula::row_contains(
        RowKind::Error,
        r1,
        RowLabel::Error(err_a.clone()),
    ));
    row_ctx.assume(Formula::row_contains(
        RowKind::Error,
        s,
        RowLabel::Error(err_a.clone()),
    ));
    assert_entailed(&row_ctx, Formula::False);

    // CRITICAL (WL-05 Reject 3.2-B): RowSubset and RowDisjoint MUST reject scoped effect rows!
    assert_ill_formed(&ctx, Formula::row_subset(eff_row.clone(), eff_row.clone()));
    assert_ill_formed(
        &ctx,
        Formula::row_subset(Term::EffectRowType, row_a.clone()),
    );
    assert_ill_formed(&ctx, Formula::row_disjoint(eff_row.clone(), row_b.clone()));
    assert_ill_formed(
        &ctx,
        Formula::row_disjoint(row_a.clone(), Term::EffectRowType),
    );
    assert_ill_formed(
        &ctx,
        Formula::row_contains(RowKind::Error, eff_row, RowLabel::Error(err_a)),
    );
    assert_ill_formed(
        &ctx,
        Formula::row_contains(RowKind::Effect, row_a, RowLabel::Effect(io_op)),
    );

    // A19: PredicateCall unfolding and opaque Unknown preservation.
    let pred_id = id(60);
    let opaque_id = id(61);
    let p_t = id(62);
    let mut theory = DeclarationTheory::default();
    theory.register_predicate_rule(
        pred_id,
        vec![DeclarationParameter {
            declaration: p_t,
            sort: Sort::Type,
        }],
        Formula::kind(
            Term::Rigid {
                declaration: p_t,
                sort: Sort::Type,
            },
            TypeKind::Record,
        ),
    );
    let pred_ctx = theory.into_context();
    assert_entailed(
        &pred_ctx,
        Formula::predicate_call(
            pred_id,
            vec![Term::Record(vec![("x".into(), u32_ty.clone())])],
            vec![],
        ),
    );
    assert_entailed(
        &pred_ctx,
        Formula::predicate_call(pred_id, vec![u32_ty.clone()], vec![]).negate(),
    );
    assert!(matches!(
        pred_ctx.prove(
            Formula::predicate_call(opaque_id, vec![u32_ty], vec![]),
            Budget::default(),
        ),
        Outcome::Unknown { .. }
    ));
}
