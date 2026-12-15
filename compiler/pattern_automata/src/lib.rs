//! Maranget-style runtime pattern-matching decision-DAG compiler and reference evaluator.
//!
//! Algorithm attribution:
//! - Based on Luc Maranget, *"Compiling Pattern Matching to Good Decision Trees"*
//!   (ML Workshop 2008) and *"Warnings for Pattern Matching"* (JFP 2007).
//!
//! Implements Flurry pattern matrix compilation (`if ... is do` / `match` / `while ... is do`),
//! structural hash-consing for `Or`-patterns, guard-aware source-order fallthrough, exact arm
//! reachability, `BitVec<N>` segment alignment & mask partitioning, and counterexample witness
//! extraction for exhaustiveness diagnostics.

pub mod bitvec;
pub mod compile;
pub mod decision;
pub mod eval;
pub mod pattern;
mod sexpr;

pub use bitvec::{BitInterval, BitValue, BitVecError};
pub use compile::{
    CompileOutput, CompileStats, MissingWitness, WitnessPayload, compile, compile_arms,
    compile_with_budget, patterns_overlap,
};
pub use decision::{
    Binding, DagBuilder, DagNode, DecisionDag, LenInterval, NodeId, Place, PlaceStep, SwitchKind,
};
pub use eval::{EnumValuePayload, EvalError, MatchOutcome, Value, eval_dag, eval_linear};
pub use pattern::{
    BitSegmentPattern, BitVecPattern, CharInterval, CompileBudget, CompileError, EnumType,
    ErrorRowType, ErrorTag, FiniteInt, FloatBound, FloatInterval, FloatLit, FloatType, IntInterval,
    IntLit, IntType, LowerPoint, MatchArm, Pattern, PatternMatrix, RangeBound, TypeDesc,
    UpperPoint, VariantPayloadPattern, VariantPayloadType, VariantSchema, VariantTag,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finite_int_extremes_and_formatting() {
        let min_s = FiniteInt::from_i128(i128::MIN);
        let below_min = min_s.sub_one();
        assert_eq!(below_min.add_one(), min_s);
        assert_eq!(
            below_min.to_string(),
            "-170141183460469231731687303715884105729"
        );

        let max_u = FiniteInt::from_u128(u128::MAX);
        let above_max = max_u.add_one();
        assert_eq!(above_max.sub_one(), max_u);
        assert_eq!(
            above_max.to_string(),
            "340282366920938463463374607431768211456"
        );
    }

    #[test]
    fn bit_value_operations_and_radix_parsing() {
        let bin = BitValue::from_radix_str(2, "1010_0110").unwrap();
        assert_eq!(bin.width(), 8);
        assert_eq!(bin.to_u128(), Some(0b1010_0110));

        let oct = BitValue::from_radix_str(8, "7_3").unwrap();
        assert_eq!(oct.width(), 6);
        assert_eq!(oct.to_u128(), Some(0o73));

        let hex = BitValue::from_radix_str(16, "AF_3C").unwrap();
        assert_eq!(hex.width(), 16);
        assert_eq!(hex.to_u128(), Some(0xAF3C));

        let hi = BitValue::from_radix_str(16, "AF").unwrap();
        let lo = BitValue::from_radix_str(16, "3C").unwrap();
        assert_eq!(hi.concat(&lo), hex);
        assert_eq!(hex.slice(8, 16), hi);
        assert_eq!(hex.slice(0, 8), lo);

        let neg = BitValue::from_i128(4, -3).unwrap();
        assert_eq!(neg.to_u128(), Some(0b1101));
        assert_eq!(neg.to_signed_i128(), Some(-3));

        let one_bit_neg = BitValue::from_i128(1, -1).unwrap();
        assert_eq!(one_bit_neg.to_signed_i128(), Some(-1));
        assert!(BitValue::from_i128(1, 1).is_err());

        let zero = BitValue::zero(4);
        assert_eq!(zero.checked_sub_one(), None);
        let ones = BitValue::all_ones(4);
        assert_eq!(ones.checked_add_one(), None);
        assert_eq!(ones.checked_sub_one().unwrap().to_u128(), Some(14));
    }

    #[test]
    fn dag_builder_hash_consing_and_dead_switch_collapse() {
        let mut builder = DagBuilder::new(CompileBudget::default());
        let leaf0 = builder.leaf(0, Vec::new()).unwrap();
        let leaf0_dup = builder.leaf(0, Vec::new()).unwrap();
        assert_eq!(leaf0, leaf0_dup);

        // Collapses redundant bool switch whose branches point to the same node.
        let collapsed = builder
            .switch(
                Place::root(),
                SwitchKind::Bool {
                    on_false: leaf0,
                    on_true: leaf0_dup,
                },
            )
            .unwrap();
        assert_eq!(collapsed, leaf0);
        assert_eq!(builder.allocated_nodes(), 1);
    }

    #[test]
    fn float_nan_signed_zero_and_range_exhaustiveness() {
        // Covering all of [-inf, +inf] without a wildcard MUST NOT be exhaustive because NaN is uncovered!
        let arms = vec![
            MatchArm::unguarded(
                0,
                Pattern::FloatRange {
                    start: RangeBound::Unbounded,
                    end: RangeBound::Inclusive(FloatLit::ZERO),
                },
            )
            .expect("arm 0"),
            MatchArm::unguarded(
                1,
                Pattern::FloatRange {
                    start: RangeBound::Exclusive(FloatLit::ZERO),
                    end: RangeBound::Unbounded,
                },
            )
            .expect("arm 1"),
        ];
        let out = compile_arms(
            TypeDesc::Float(FloatType::F64),
            arms.clone(),
            CompileBudget::default(),
        )
        .expect("compile float");
        assert!(
            !out.is_exhaustive,
            "float match without wildcard must never be exhaustive"
        );
        assert_eq!(
            out.missing_witnesses,
            vec![MissingWitness::Float(FloatLit::NAN)]
        );
        assert!(out.unreachable_arms.is_empty());

        // Signed zero -0.0 must match arm 0 (<= +0.0) in both DAG and linear evaluation!
        let neg_zero = Value::float(-0.0);
        let dag_res = eval_dag(&out.dag, &neg_zero, |_, _| true).expect("dag eval");
        let lin_res = eval_linear(&arms, &neg_zero, |_, _| true);
        assert_eq!(dag_res, lin_res);
        assert_eq!(dag_res.expect("matched").arm_index, 0);

        // NaN must fail to match in both DAG and linear evaluation!
        let nan_val = Value::float(f64::NAN);
        assert_eq!(
            eval_dag(&out.dag, &nan_val, |_, _| true).expect("dag"),
            None
        );
        assert_eq!(eval_linear(&arms, &nan_val, |_, _| true), None);

        // Adding a wildcard makes it exhaustive and catches NaN!
        let mut with_wild = arms;
        with_wild.push(MatchArm::unguarded(2, Pattern::Wild).expect("arm 2"));
        let out_ex = compile_arms(
            TypeDesc::Float(FloatType::F64),
            with_wild.clone(),
            CompileBudget::default(),
        )
        .expect("compile exhaustive float");
        assert!(out_ex.is_exhaustive);
        assert!(out_ex.missing_witnesses.is_empty());
        assert_eq!(
            eval_dag(&out_ex.dag, &nan_val, |_, _| true)
                .expect("dag")
                .expect("matched")
                .arm_index,
            2
        );
    }

    #[test]
    fn float_nan_pattern_is_unreachable_and_non_overlapping() {
        let nan_pat = Pattern::Float(FloatLit::NAN);
        assert!(
            !patterns_overlap(
                &TypeDesc::Float(FloatType::F64),
                &nan_pat,
                &Pattern::Wild,
                CompileBudget::default()
            )
            .expect("overlap")
        );
        let arms = vec![
            MatchArm::unguarded(0, nan_pat).expect("arm 0"),
            MatchArm::unguarded(1, Pattern::Wild).expect("arm 1"),
        ];
        let out = compile_arms(
            TypeDesc::Float(FloatType::F64),
            arms,
            CompileBudget::default(),
        )
        .expect("compile");
        assert!(out.is_exhaustive);
        assert_eq!(out.unreachable_arms, vec![0]);
    }

    #[test]
    fn str_and_symbol_infinite_domain_dag_and_overlap() {
        let str_arms = vec![
            MatchArm::unguarded(0, Pattern::str_lit("GET")).expect("arm 0"),
            MatchArm::unguarded(
                1,
                Pattern::Or(vec![Pattern::str_lit("POST"), Pattern::str_lit("PUT")]),
            )
            .expect("arm 1"),
            MatchArm::unguarded(2, Pattern::str_lit("GET")).expect("arm 2 shadowed"),
        ];
        let str_out = compile_arms(TypeDesc::Str, str_arms.clone(), CompileBudget::default())
            .expect("compile str");
        assert!(!str_out.is_exhaustive);
        assert_eq!(str_out.unreachable_arms, vec![2]);
        assert!(!str_out.missing_witnesses.is_empty());
        for probe in ["GET", "POST", "PUT", "DELETE", ""] {
            let v = Value::str_lit(probe);
            assert_eq!(
                eval_dag(&str_out.dag, &v, |_, _| true).expect("dag"),
                eval_linear(&str_arms, &v, |_, _| true)
            );
        }

        let sym_arms = vec![
            MatchArm::unguarded(0, Pattern::symbol("ok")).expect("arm 0"),
            MatchArm::unguarded(1, Pattern::symbol("err")).expect("arm 1"),
        ];
        let sym_out = compile_arms(TypeDesc::Symbol, sym_arms.clone(), CompileBudget::default())
            .expect("compile sym");
        assert!(!sym_out.is_exhaustive);
        assert!(matches!(
            sym_out.missing_witnesses[0],
            MissingWitness::Symbol(_)
        ));
        assert!(
            !patterns_overlap(
                &TypeDesc::Symbol,
                &Pattern::symbol("ok"),
                &Pattern::symbol("err"),
                CompileBudget::default()
            )
            .expect("overlap")
        );
        assert!(
            patterns_overlap(
                &TypeDesc::Symbol,
                &Pattern::symbol("ok"),
                &Pattern::symbol("ok"),
                CompileBudget::default()
            )
            .expect("overlap")
        );
        for probe in ["ok", "err", "other"] {
            let v = Value::symbol(probe);
            assert_eq!(
                eval_dag(&sym_out.dag, &v, |_, _| true).expect("dag"),
                eval_linear(&sym_arms, &v, |_, _| true)
            );
        }
    }
}
