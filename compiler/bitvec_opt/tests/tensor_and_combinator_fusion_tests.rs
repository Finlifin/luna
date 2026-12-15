//! Comprehensive differential integration tests for `bitvec_opt::tensor_fusion`
//! and `bitvec_opt::combinator_fusion` (`GAP-00-09`, `WL-09-10..16`).

use bitvec_opt::{
    ArithmeticMode, BinaryElemOp, CombinatorBudget, CombinatorExpr, CombinatorFallbackReason,
    CombinatorFusionOutcome, CombinatorJustification, CombinatorPurity, CombinatorValue, FoldOp,
    ReduceOp, StreamElemOp, StreamFilterMapOp, StreamFlatMapOp, StreamPred, TensorExpr,
    TensorFallbackReason, TensorFusionBudget, TensorFusionError, TensorFusionOutcome,
    TensorJustification, TensorProofStatus, TensorPurity, TensorShape, TensorValue, UnaryElemOp,
    compute_matmul_tiling, eval_combinator, eval_fused_pipeline, eval_tensor,
    evaluate_matmul_chain_cost, fuse_combinator_expr, fuse_tensor_expr,
};
use std::collections::BTreeMap;

#[test]
fn tensor_differential_equivalence_across_complex_pipelines() {
    // Pipeline: Reduce(Sum, 1, Map(AddConst(3), Map(MulConst(2), Transpose([1,0], Transpose([1,0], Broadcast(v, [4, 3]))))))
    let v_shape = TensorShape::new(vec![3]).expect("shape");
    let target = TensorShape::new(vec![4, 3]).expect("shape");
    let v = TensorExpr::source("v", v_shape.clone());
    let bc = TensorExpr::broadcast(v, target).expect("bc");
    let t1 = TensorExpr::transpose(vec![1, 0], bc).expect("t1");
    let t2 = TensorExpr::transpose(vec![1, 0], t1).expect("t2");
    let m1 = TensorExpr::map(UnaryElemOp::MulConst(2), t2);
    let m2 = TensorExpr::map(UnaryElemOp::AddConst(3), m1);
    let red = TensorExpr::reduce(ReduceOp::Sum, 1, m2).expect("red");

    for mode in [ArithmeticMode::ExactInt, ArithmeticMode::IeeeFloat] {
        let out = fuse_tensor_expr(&red, mode, TensorFusionBudget::default());
        match out {
            TensorFusionOutcome::Fused {
                expr, steps, proof, ..
            } => {
                assert!(matches!(proof, TensorProofStatus::Verified { .. }));
                assert!(!steps.is_empty());
                assert!(expr.to_string().starts_with("(tensor "));

                // Additional explicit differential check with hand-crafted data
                let mut env = BTreeMap::new();
                match mode {
                    ArithmeticMode::ExactInt => {
                        env.insert(
                            "v".to_string(),
                            TensorValue::from_ints(v_shape.clone(), vec![-5, 0, 7]).expect("val"),
                        );
                    }
                    ArithmeticMode::IeeeFloat | ArithmeticMode::AssociativeFloat => {
                        env.insert(
                            "v".to_string(),
                            TensorValue::from_floats(v_shape.clone(), vec![-2.5, 0.0, 3.25])
                                .expect("val"),
                        );
                    }
                }
                let base_v = eval_tensor(&red, &env).expect("base eval");
                let fused_v = eval_tensor(&expr, &env).expect("fused eval");
                assert!(base_v.bit_exact_eq(&fused_v));
            }
            other => panic!("expected Fused for {mode}, got {other}"),
        }
    }
}

#[test]
fn tensor_reshape_transpose_zipmap_and_contract_differential() {
    // Reshape composition + ZipMap with implicit broadcast + Contract
    let s_a = TensorShape::new(vec![2, 3]).expect("s");
    let s_b = TensorShape::new(vec![3]).expect("s");
    let a = TensorExpr::source("a", s_a.clone());
    let b = TensorExpr::source("b", s_b.clone());
    let r1 = TensorExpr::reshape(a, TensorShape::new(vec![6]).expect("s")).expect("r1");
    let r2 = TensorExpr::reshape(r1, TensorShape::new(vec![2, 3]).expect("s")).expect("r2");
    let z = TensorExpr::zip_map(BinaryElemOp::Add, r2, b).expect("zip");
    let c = TensorExpr::source("c", TensorShape::new(vec![3, 2]).expect("s"));
    let contracted = TensorExpr::contract(z, 1, c, 0).expect("contract");
    assert_eq!(contracted.shape.dims(), &[2, 2]);

    let outcome = fuse_tensor_expr(
        &contracted,
        ArithmeticMode::ExactInt,
        TensorFusionBudget::default(),
    );
    match outcome {
        TensorFusionOutcome::Fused { expr, steps, .. } => {
            assert!(
                steps
                    .iter()
                    .any(|s| s.rule == TensorJustification::ReshapeCompose
                        || s.rule == TensorJustification::ReshapeIdentityElim)
            );
            let mut env = BTreeMap::new();
            env.insert(
                "a".to_string(),
                TensorValue::from_ints(s_a, vec![1, 2, 3, 4, 5, 6]).expect("a"),
            );
            env.insert(
                "b".to_string(),
                TensorValue::from_ints(s_b, vec![10, 20, 30]).expect("b"),
            );
            env.insert(
                "c".to_string(),
                TensorValue::from_ints(
                    TensorShape::new(vec![3, 2]).expect("s"),
                    vec![1, 0, 0, 1, 1, 1],
                )
                .expect("c"),
            );
            let base_v = eval_tensor(&contracted, &env).expect("base");
            let fused_v = eval_tensor(&expr, &env).expect("fused");
            assert!(base_v.bit_exact_eq(&fused_v));
        }
        other => panic!("expected Fused, got {other}"),
    }
}

#[test]
fn tensor_batched_matmul_tiling_and_cost_model() {
    let (left, right) = evaluate_matmul_chain_cost(32, 4, 64, 2);
    assert!(right.flops < left.flops);
    assert!(right.intermediate_elems < left.intermediate_elems);

    let tile = compute_matmul_tiling(128, 64, 96, 4096);
    assert!(tile.tile_m <= 128 && tile.tile_m >= 1);
    assert!(tile.tile_n <= 96 && tile.tile_n >= 1);
    assert!(tile.tile_k <= 64 && tile.tile_k >= 1);
    assert!(tile.to_string().starts_with("(tile "));

    // Batched matmul: [2, 1, 3, 2] @ [1, 4, 2, 3] => [2, 4, 3, 3]
    let lhs = TensorExpr::source("L", TensorShape::new(vec![2, 1, 3, 2]).expect("s"));
    let rhs = TensorExpr::source("R", TensorShape::new(vec![1, 4, 2, 3]).expect("s"));
    let mm = TensorExpr::matmul(lhs, rhs).expect("batched mm");
    assert_eq!(mm.shape.dims(), &[2, 4, 3, 3]);
    let out = fuse_tensor_expr(&mm, ArithmeticMode::ExactInt, TensorFusionBudget::default());
    assert!(matches!(out, TensorFusionOutcome::Fused { .. }));

    // Invalid contraction axis mismatch must be rejected statically
    let bad = TensorExpr::matmul(
        TensorExpr::source("A", TensorShape::new(vec![2, 5]).expect("s")),
        TensorExpr::source("B", TensorShape::new(vec![4, 3]).expect("s")),
    );
    assert!(matches!(
        bad,
        Err(TensorFusionError::ContractionAxisMismatch {
            lhs_dim: 5,
            rhs_dim: 4
        })
    ));
}

#[test]
fn tensor_transpose_3d_composition_and_volatile_fallback() {
    let s = TensorShape::new(vec![2, 3, 4]).expect("s");
    let x = TensorExpr::source("x", s.clone());
    // perm1 = [2, 0, 1] => shape [4, 2, 3]; perm2 = [1, 2, 0] => shape [2, 3, 4] (identity!)
    let t1 = TensorExpr::transpose(vec![2, 0, 1], x.clone()).expect("t1");
    let t2 = TensorExpr::transpose(vec![1, 2, 0], t1).expect("t2");
    match fuse_tensor_expr(&t2, ArithmeticMode::ExactInt, TensorFusionBudget::default()) {
        TensorFusionOutcome::Fused { expr, steps, .. } => {
            assert_eq!(expr, x);
            assert!(
                steps
                    .iter()
                    .any(|st| st.rule == TensorJustification::TransposeIdentityElim)
            );
        }
        other => panic!("expected identity elimination, got {other}"),
    }

    // P3Stable source is below P4ValuePure -> must fall back safely
    let p3_src = TensorExpr::source_with_purity("stable_buf", s, TensorPurity::P3Stable);
    let expr = TensorExpr::map(UnaryElemOp::Abs, p3_src);
    assert!(matches!(
        fuse_tensor_expr(
            &expr,
            ArithmeticMode::ExactInt,
            TensorFusionBudget::default()
        ),
        TensorFusionOutcome::FallbackBaseline {
            reason: TensorFallbackReason::ImpureOrVolatile {
                purity: TensorPurity::P3Stable
            },
            ..
        }
    ));
}

#[test]
fn combinator_full_deforestation_and_once_resource_conservation() {
    let expr = CombinatorExpr::linear_source("stream")
        .skip(0)
        .skip(1)
        .skip(1)
        .map(StreamElemOp::Add(2))
        .map(StreamElemOp::Mul(3))
        .filter(StreamPred::Ge(0))
        .filter(StreamPred::Le(30))
        .filter_map(StreamFilterMapOp::FilterThenMap {
            pred: StreamPred::ModEq { modulus: 2, rem: 0 },
            map: StreamElemOp::Sub(1),
        })
        .take(5)
        .take(3)
        .fold(0, FoldOp::WeightedSum { multiplier: 2 });

    match fuse_combinator_expr(&expr, CombinatorBudget::default()) {
        CombinatorFusionOutcome::Fused {
            rewritten,
            pipeline,
            steps,
            samples_checked,
        } => {
            assert!(samples_checked >= 1);
            let pipe = pipeline.expect("linear pipeline");
            assert!(
                steps
                    .iter()
                    .any(|s| s.rule == CombinatorJustification::SkipSimplify)
            );
            assert!(
                steps
                    .iter()
                    .any(|s| s.rule == CombinatorJustification::TakeTakeMerge)
            );
            assert!(
                steps
                    .iter()
                    .any(|s| s.rule == CombinatorJustification::FilterMapChain)
            );

            let mut env = BTreeMap::new();
            env.insert(
                "stream".to_string(),
                vec![-10, -5, -2, 0, 1, 2, 3, 4, 5, 6, 8, 10, 12],
            );
            let base = eval_combinator(&expr, &env).expect("base");
            let rw = eval_combinator(&rewritten, &env).expect("rw");
            let fused = eval_fused_pipeline(&pipe, &env).expect("fused");
            assert_eq!(base, rw);
            assert_eq!(base, fused);
            // Exact Once conservation: pulled == emitted + dropped
            let pulled = *fused.pulled_from_source.get("stream").unwrap_or(&0);
            assert_eq!(pulled, fused.emitted_count + fused.dropped_count);
            assert!(expr.to_string().starts_with("(fold "));
            assert!(pipe.to_string().starts_with("(fused-pipeline "));
        }
        other => panic!("expected Fused, got {other}"),
    }
}

#[test]
fn combinator_flatmap_zip_and_take_zero_edge_cases() {
    // FlatMap + Map + Filter + Take + Collect
    let fm_expr = CombinatorExpr::source("xs")
        .flat_map(StreamFlatMapOp::PairWithOffset(10))
        .map(StreamElemOp::Add(1))
        .filter(StreamPred::Gt(5))
        .take(4)
        .collect();
    match fuse_combinator_expr(&fm_expr, CombinatorBudget::default()) {
        CombinatorFusionOutcome::Fused { pipeline, .. } => {
            let pipe = pipeline.expect("fused");
            let mut env = BTreeMap::new();
            env.insert("xs".to_string(), vec![1, 2, 3, 4, 5]);
            let base = eval_combinator(&fm_expr, &env).expect("base");
            let fused = eval_fused_pipeline(&pipe, &env).expect("fused");
            assert_eq!(base, fused);
            assert_eq!(fused.value, CombinatorValue::Seq(vec![12, 13, 14, 15]));
        }
        other => panic!("expected Fused, got {other}"),
    }

    // Take(0) must pull ZERO items from source!
    let take_zero = CombinatorExpr::linear_source("xs")
        .map(StreamElemOp::Mul(7))
        .take(0)
        .fold(42, FoldOp::Sum);
    match fuse_combinator_expr(&take_zero, CombinatorBudget::default()) {
        CombinatorFusionOutcome::Fused { pipeline, .. } => {
            let pipe = pipeline.expect("fused");
            let mut env = BTreeMap::new();
            env.insert("xs".to_string(), vec![1, 2, 3]);
            let rep = eval_fused_pipeline(&pipe, &env).expect("eval");
            assert_eq!(rep.value, CombinatorValue::Scalar(42));
            assert_eq!(rep.pulled_from_source.get("xs").copied().unwrap_or(0), 0);
        }
        other => panic!("expected Fused, got {other}"),
    }

    // Zip of two fused streams
    let zip_expr = CombinatorExpr::source("a")
        .map(StreamElemOp::Add(1))
        .map(StreamElemOp::Mul(2))
        .zip(CombinatorExpr::source("b").filter(StreamPred::Gt(0)))
        .collect();
    match fuse_combinator_expr(&zip_expr, CombinatorBudget::default()) {
        CombinatorFusionOutcome::Fused {
            rewritten,
            pipeline,
            ..
        } => {
            assert!(pipeline.is_none());
            let mut env = BTreeMap::new();
            env.insert("a".to_string(), vec![1, 2, 3]);
            env.insert("b".to_string(), vec![-1, 10, 20]);
            let base = eval_combinator(&zip_expr, &env).expect("base");
            let rw = eval_combinator(&rewritten, &env).expect("rw");
            assert_eq!(base, rw);
            assert_eq!(rw.value, CombinatorValue::Pairs(vec![(4, 10), (6, 20)]));
        }
        other => panic!("expected Fused, got {other}"),
    }

    // Opaque pure operator cannot be verified -> safe fallback
    let opaque = CombinatorExpr::source("xs")
        .filter(StreamPred::Opaque {
            name: "user_pred".to_string(),
            purity: CombinatorPurity::P4ValuePure,
        })
        .collect();
    assert!(matches!(
        fuse_combinator_expr(&opaque, CombinatorBudget::default()),
        CombinatorFusionOutcome::FallbackBaseline {
            reason: CombinatorFallbackReason::OpaqueOperator { .. },
            ..
        }
    ));
}
