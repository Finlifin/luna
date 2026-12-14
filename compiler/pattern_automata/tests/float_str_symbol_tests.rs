//! Differential and exhaustiveness tests for `pattern_automata` first-class
//! `Float`, `Str`, and `Symbol` `TypeDesc` support (`CMP-03-01`).

use pattern_automata::{
    CompileBudget, CompileError, FloatLit, FloatType, MatchArm, MissingWitness, Pattern,
    RangeBound, TypeDesc, Value, compile_arms, eval_dag, eval_linear, patterns_overlap,
};
use std::collections::BTreeMap;

#[test]
fn float_ranges_signed_zero_infinities_and_nan_differential() {
    let arms = vec![
        MatchArm::unguarded(0, Pattern::float(0.0)).expect("arm 0"),
        MatchArm::unguarded(
            1,
            Pattern::FloatRange {
                start: RangeBound::Exclusive(FloatLit::from_f64(0.0)),
                end: RangeBound::Exclusive(FloatLit::from_f64(1.0)),
            },
        )
        .expect("arm 1"),
        MatchArm::unguarded(
            2,
            Pattern::FloatRange {
                start: RangeBound::Inclusive(FloatLit::from_f64(1.0)),
                end: RangeBound::Inclusive(FloatLit::from_f64(10.0)),
            },
        )
        .expect("arm 2"),
        MatchArm::unguarded(3, Pattern::float(f64::NEG_INFINITY)).expect("arm 3"),
        MatchArm::unguarded(4, Pattern::float(f64::INFINITY)).expect("arm 4"),
        MatchArm::guarded(5, Pattern::var("x")).expect("arm 5 guarded"),
        MatchArm::unguarded(6, Pattern::Wild).expect("arm 6 fallback"),
    ];

    let out = compile_arms(
        TypeDesc::Float(FloatType::F64),
        arms.clone(),
        CompileBudget::default(),
    )
    .expect("compile float match");
    assert!(out.is_exhaustive);
    assert!(out.unreachable_arms.is_empty());
    assert!(out.dag.to_string().contains("(float (cases"));

    let test_values = [
        -0.0,
        0.0,
        0.5,
        1.0,
        5.25,
        10.0,
        10.5,
        -1.0,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::NAN,
    ];
    for raw in test_values {
        let v = Value::float(raw);
        for guard_pass in [false, true] {
            let dag_res = eval_dag(&out.dag, &v, |_, _| guard_pass).expect("dag eval");
            let lin_res = eval_linear(&arms, &v, |_, _| guard_pass);
            assert_eq!(
                dag_res, lin_res,
                "DAG vs linear mismatch for float {raw} (guard={guard_pass})"
            );
        }
    }

    // Verify -0.0 hits arm 0 (exact 0.0) and NaN skips all numeric arms to arm 5/6!
    assert_eq!(
        eval_dag(&out.dag, &Value::float(-0.0), |_, _| false)
            .expect("dag")
            .expect("match")
            .arm_index,
        0
    );
    assert_eq!(
        eval_dag(&out.dag, &Value::float(f64::NAN), |_, _| false)
            .expect("dag")
            .expect("match")
            .arm_index,
        6
    );
    assert_eq!(
        eval_dag(&out.dag, &Value::float(f64::NAN), |_, _| true)
            .expect("dag")
            .expect("match")
            .arm_index,
        5
    );
}

#[test]
fn float_exhaustiveness_never_true_without_wildcard() {
    // Even Unbounded..Unbounded covers only [-inf, +inf], NOT NaN!
    let unbounded_only = vec![
        MatchArm::unguarded(
            0,
            Pattern::FloatRange {
                start: RangeBound::Unbounded,
                end: RangeBound::Unbounded,
            },
        )
        .expect("arm 0"),
    ];
    let out = compile_arms(
        TypeDesc::Float(FloatType::F32),
        unbounded_only,
        CompileBudget::default(),
    )
    .expect("compile");
    assert!(!out.is_exhaustive);
    assert_eq!(
        out.missing_witnesses,
        vec![MissingWitness::Float(FloatLit::NAN)]
    );

    // Witness for finite gap should be a concrete uncovered finite float!
    let finite_only = vec![
        MatchArm::unguarded(0, Pattern::float(0.0)).expect("arm 0"),
        MatchArm::unguarded(1, Pattern::float(1.0)).expect("arm 1"),
    ];
    let out2 = compile_arms(
        TypeDesc::Float(FloatType::F64),
        finite_only.clone(),
        CompileBudget::default(),
    )
    .expect("compile");
    assert!(!out2.is_exhaustive);
    let w_val = out2.missing_witnesses[0]
        .to_value()
        .expect("concrete witness");
    assert_eq!(eval_linear(&finite_only, &w_val, |_, _| true), None);
}

#[test]
fn float_overlap_checks_including_signed_zero_and_open_bounds() {
    let f64_ty = TypeDesc::Float(FloatType::F64);
    let budget = CompileBudget::default();

    // -0.0 and +0.0 MUST overlap!
    assert!(
        patterns_overlap(&f64_ty, &Pattern::float(-0.0), &Pattern::float(0.0), budget)
            .expect("overlap")
    );
    // [0.0, 1.0) and [1.0, 2.0] MUST NOT overlap!
    let r1 = Pattern::FloatRange {
        start: RangeBound::Inclusive(FloatLit::from_f64(0.0)),
        end: RangeBound::Exclusive(FloatLit::from_f64(1.0)),
    };
    let r2 = Pattern::FloatRange {
        start: RangeBound::Inclusive(FloatLit::from_f64(1.0)),
        end: RangeBound::Inclusive(FloatLit::from_f64(2.0)),
    };
    assert!(!patterns_overlap(&f64_ty, &r1, &r2, budget).expect("overlap"));

    // [0.0, 1.0] and [1.0, 2.0] MUST overlap at 1.0!
    let r1_inc = Pattern::FloatRange {
        start: RangeBound::Inclusive(FloatLit::from_f64(0.0)),
        end: RangeBound::Inclusive(FloatLit::from_f64(1.0)),
    };
    assert!(patterns_overlap(&f64_ty, &r1_inc, &r2, budget).expect("overlap"));
}

#[test]
fn str_and_symbol_nested_in_tuples_and_records_differential() {
    let mut rec_fields = BTreeMap::new();
    rec_fields.insert("method".to_string(), TypeDesc::Str);
    rec_fields.insert("kind".to_string(), TypeDesc::Symbol);
    let ty = TypeDesc::Tuple(vec![TypeDesc::Record(rec_fields), TypeDesc::Bool]);

    let make_rec_pat = |m: Pattern, k: Pattern| {
        let mut map = BTreeMap::new();
        map.insert("method".to_string(), m);
        map.insert("kind".to_string(), k);
        Pattern::Record(map)
    };

    let arms = vec![
        MatchArm::unguarded(
            0,
            Pattern::Tuple(vec![
                make_rec_pat(Pattern::str_lit("GET"), Pattern::symbol("http1")),
                Pattern::Bool(true),
            ]),
        )
        .expect("arm 0"),
        MatchArm::unguarded(
            1,
            Pattern::Tuple(vec![
                make_rec_pat(
                    Pattern::bind_as(
                        "m",
                        Pattern::Or(vec![Pattern::str_lit("POST"), Pattern::str_lit("PUT")]),
                    ),
                    Pattern::symbol("http2"),
                ),
                Pattern::Wild,
            ]),
        )
        .expect("arm 1"),
        MatchArm::unguarded(2, Pattern::Wild).expect("arm 2"),
    ];

    let out = compile_arms(ty, arms.clone(), CompileBudget::default()).expect("compile");
    assert!(out.is_exhaustive);
    assert!(out.unreachable_arms.is_empty());
    let dag_s = out.dag.to_string();
    assert!(dag_s.contains("(str (cases"));
    assert!(dag_s.contains("(symbol (cases"));

    for method in ["GET", "POST", "PUT", "DELETE", ""] {
        for kind in ["http1", "http2", "quic"] {
            for flag in [false, true] {
                let mut f = BTreeMap::new();
                f.insert("method".to_string(), Value::str_lit(method));
                f.insert("kind".to_string(), Value::symbol(kind));
                let val = Value::Tuple(vec![Value::Record(f), Value::Bool(flag)]);
                assert_eq!(
                    eval_dag(&out.dag, &val, |_, _| true).expect("dag"),
                    eval_linear(&arms, &val, |_, _| true),
                    "mismatch for ({method}, {kind}, {flag})"
                );
            }
        }
    }
}

#[test]
fn type_mismatch_rejected_for_float_str_and_symbol() {
    assert!(matches!(
        compile_arms(
            TypeDesc::Str,
            vec![MatchArm::unguarded(0, Pattern::symbol("ok")).expect("arm")],
            CompileBudget::default()
        ),
        Err(CompileError::TypeMismatch { .. })
    ));
    assert!(matches!(
        compile_arms(
            TypeDesc::Symbol,
            vec![MatchArm::unguarded(0, Pattern::str_lit("ok")).expect("arm")],
            CompileBudget::default()
        ),
        Err(CompileError::TypeMismatch { .. })
    ));
    assert!(matches!(
        compile_arms(
            TypeDesc::Float(FloatType::F64),
            vec![MatchArm::unguarded(0, Pattern::signed(1)).expect("arm")],
            CompileBudget::default()
        ),
        Err(CompileError::TypeMismatch { .. })
    ));
}
