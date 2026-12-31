//! Comprehensive integration & semantic tests for `fcu_tyres`:
//! 1. Bidirectional sibling-argument lambda inference (`apply_first(|item| item + 1, 41i32)`)
//!    preserving source evaluation order `[0, 1]`.
//! 2. Rigid-parameter rejection (and PTC premise override via `fcu_ptc::LocalPtcStack`),
//!    `NormalForm` head non-unfolding (`Identity<i32> != i32`), and `InferenceCheckpoint`
//!    speculative rollback leaving zero leaked bindings.
//! 3. `FrozenImplIndex` O(1) SwissTable selection, blanket fallback, uniform-depth precision
//!    specialization (`Sample<i32>` > `Sample<T>`, while `Sample<?M>` stays `Pending`),
//!    and equal-precision ambiguity rejection (`COHERENCE_OVERLAP` on `Pair<T, T>` vs `Pair<A, B>`).
//! 4. Builtin-package impl exemption (`PackageFlags::BUILTIN_IMPL_EXEMPT`) vs user-package orphan
//!    rejection, plus non-exempt duplicate overlap rejection in builtin packages.
//! 5. Bidirectional trait source priority and independent implementation selection.
//! 6. `LocalImplOverlay`, `MountedNamedImpls`, and `DepGraph` `Dependee::ImplSet` / `BlanketImplSet`
//!    / `InherentSet` / `TraitAssoc` edge recording on `PerThread`.
//! 7. Runtime-dependent `quote .allocator` default (`DefaultAllocator.default` -> `RuntimeGlobal(0)`)
//!    vs custom `arena_ref` (`TypeRef { core: Hole(0), env: [Local(..)] }`), `TypeRef` env
//!    preservation, distinct runtime identity rejection, and `freeze_type_ref` rejecting metas.
//! 8. Associated type projection (`Self.Item` via `pt.ensure_trait_assoc(...)`), recursive
//!    normalization, rigid residuals, and `dyn Trait<args>` object-safety & vtable dispatch.

use fcu::{
    AnalUnit, AssociatedRecipeData, BodyIrHandle, ContractBoundary, DeclAttrBits, DeclFlags,
    DeclId, DeclKind, DeclMeta, DeclSigData, Dependee, ElabResult, ExtraSlice, Fcu, FileId,
    GlobalRuntimeId, GlobalRuntimeOrigin, ImplHeaderData, ImplPhase, ModuleId, OptDeclId, OptSymId,
    OptTermId, PackageEntry, PackageFlags, PackageId, PerThread, SafetyLevel, StableDefHash128,
    ThreadId, TraitHeaderData, TypeHeadKey, UnitExecutor,
};
use fcu_ptc::{FcuPtcWorld, LocalPtcStack};
use fcu_tyres::*;
use semantic_pool::{
    BumpArena, InferenceArena, InferenceError, ParamSpec, RuntimeAtom, RuntimeEnvId, Sort, TermId,
    TermKey, TypeRef,
};
use smallvec::SmallVec;

// ── Test Fixture Helpers ────────────────────────────────────────────────────

fn add_pkg(fcu: &Fcu, name: &str, flags: PackageFlags) -> (PackageId, ModuleId) {
    let tid = ThreadId::MAIN;
    let name_sym = fcu.pool.intern_sym(tid, name);
    let pkg_id = fcu.packages.push_package(PackageEntry {
        id: PackageId(0),
        name: name_sym,
        semantic_id: fcu.packages.len() as u64 + 1,
        flags,
        merkle_key: [0u8; 32],
        root_module: ModuleId(0),
        tests: Box::new([]),
        mounted_flimg: None,
    });
    let root_mod = fcu.modules.add_module(pkg_id, None, true, name_sym);
    (pkg_id, root_mod)
}

fn add_decl(
    fcu: &Fcu,
    pkg: PackageId,
    module: ModuleId,
    kind: DeclKind,
    flags: DeclFlags,
    name: &str,
) -> DeclId {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    fcu.decls.alloc_static_decl(DeclMeta {
        pkg,
        kind,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module,
        flags,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    })
}

fn empty_sig(sig: TermId, attrs: DeclAttrBits) -> DeclSigData {
    DeclSigData {
        sig,
        type_params: ExtraSlice::EMPTY,
        normal_params: ExtraSlice::EMPTY,
        param_domains: ExtraSlice::EMPTY,
        capabilities: ExtraSlice::EMPTY,
        requirements: ExtraSlice::EMPTY,
        result_guarantees: ExtraSlice::EMPTY,
        defaults: ExtraSlice::EMPTY,
        lexical_plan_id: 0,
        safety_level: SafetyLevel::Safe,
        attrs,
    }
}

// ── Test 1: Bidirectional Sibling-Arg Lambda Inference (`apply_first`) ──────

#[test]
fn bidirectional_sibling_arg_lambda_inference_preserves_source_eval_order() {
    let fcu = Fcu::new(1);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let tid = pt.tid;
    let pool = &pt.fcu.pool;

    // Signature: `fn apply_first(function: fn(T) -> U, value: T) -> U where T, U`
    // Outer clause frame (depth 0): 0 = T, 1 = U.
    // Inside `TermKey::Function`, outer frame is at depth 1!
    let bound_t_outer = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let bound_u_outer = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 1,
            sort: Sort::Type,
        },
    );
    let bound_t_in_fn = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 1,
            index: 0,
            sort: Sort::Type,
        },
    );
    let bound_u_in_fn = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 1,
            index: 1,
            sort: Sort::Type,
        },
    );
    let fn_t_to_u = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: bound_t_in_fn,
                sort: Sort::Type,
            }],
            result: bound_u_in_fn,
        },
    );

    let sym_t = pool.intern_sym(tid, "T");
    let sym_u = pool.intern_sym(tid, "U");
    let sym_func = pool.intern_sym(tid, "function");
    let sym_val = pool.intern_sym(tid, "value");

    let scheme = CallScheme {
        callee_decl: None,
        clause_params: vec![
            ClauseParamSpec {
                name: sym_t,
                sort: Sort::Type,
                domain: TermId::TYPE,
                kind: ClauseParamKind::Required,
            },
            ClauseParamSpec {
                name: sym_u,
                sort: Sort::Type,
                domain: TermId::TYPE,
                kind: ClauseParamKind::Required,
            },
        ],
        value_params: vec![
            CallParamSpec {
                name: sym_func,
                ty_template: fn_t_to_u,
                sort: Sort::Type,
                role: ParamRole::Positional,
            },
            CallParamSpec {
                name: sym_val,
                ty_template: bound_t_outer,
                sort: Sort::Type,
                role: ParamRole::Positional,
            },
        ],
        return_ty_template: bound_u_outer,
        requirements: vec![],
        phase: QueryPhase::Runtime,
    };

    // Call: `apply_first(|item| item + 1, 41i32)`
    let args = vec![
        CallArg {
            source_index: 0,
            passing: ArgPassing::Positional,
            kind: CallArgKind::DeferredLambda {
                arity: 1,
                param_annotations: SmallVec::from_elem(None, 1),
                return_annotation: None,
            },
        },
        CallArg {
            source_index: 1,
            passing: ArgPassing::Positional,
            kind: CallArgKind::KnownType(TypeRef::from_closed(TermId::I32)),
        },
    ];

    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let overlay = LocalImplOverlay::new();
    let named = MountedNamedImpls::new();
    let qctx = ImplQueryContext::new(&overlay, &named);
    let caps = CapabilityEnv::new();
    let mut ptc = NoPtcOracle;
    let mut budget = Budget::default();

    let mut observed_lambda_param = None;
    let mut checker = FnLambdaChecker(
        |src_idx: usize, param_tys: &[Option<TypeRef>], _ret_hint: Option<TypeRef>| {
            assert_eq!(src_idx, 0);
            // Later sibling `41i32` MUST have supplied `item: i32` before checking `|item| item + 1`!
            let item_ty =
                param_tys[0].expect("lambda param `item` must receive i32 from sibling arg");
            observed_lambda_param = Some(item_ty);
            // `item + 1` on `i32` yields `i32` (determines U := i32!).
            Ok(item_ty)
        },
    );

    let resolved = infer_call::<fn(&mut PerThread<'_>, AnalUnit) -> ElabResult<u32>>(
        &mut pt,
        None,
        &mut arena,
        &qctx,
        &caps,
        &scheme,
        &[],
        &args,
        None,
        &mut checker,
        &mut ptc,
        &mut budget,
    )
    .expect("bidirectional sibling-arg lambda call should resolve cleanly");

    assert_eq!(
        observed_lambda_param,
        Some(TypeRef::from_closed(TermId::I32))
    );
    assert_eq!(
        resolved.clause_args,
        vec![
            TypeRef::from_closed(TermId::I32),
            TypeRef::from_closed(TermId::I32)
        ]
    );
    assert_eq!(resolved.return_type, TypeRef::from_closed(TermId::I32));
    // Runtime evaluation plan MUST preserve exact source order `[0, 1]`, NOT check order!
    assert_eq!(
        resolved.routing.eval_order,
        vec![
            EvalPlanStep {
                source_index: 0,
                target_param: 0,
            },
            EvalPlanStep {
                source_index: 1,
                target_param: 1,
            },
        ]
    );
}

// ── Test 2: Rigid-Param Rejection, NormalForm Non-Unfolding & Checkpoint Rollback ─

#[test]
fn rigid_param_rejection_normal_form_non_unfolding_and_checkpoint_rollback() {
    let fcu = Fcu::new(1);
    let (pkg, root_mod) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;

    let rigid_t_decl = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::TypeAlias,
        DeclFlags::empty(),
        "T",
    );
    let rigid_u_decl = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::TypeAlias,
        DeclFlags::empty(),
        "U",
    );
    let id_nf_decl = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::NormalFormHead,
        DeclFlags::empty(),
        "Identity",
    );

    let rigid_t = pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: rigid_t_decl,
            sort: Sort::Type,
        },
    );
    let rigid_u = pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: rigid_u_decl,
            sort: Sort::Type,
        },
    );
    let identity_i32 = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: id_nf_decl,
            sort: Sort::Type,
            args: &[TermId::I32],
        },
    );

    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let mut budget = Budget::default();

    // 1. Rigid `T` MUST NOT unify with `i32` or another rigid `U` without a PTC premise!
    let t_inf = arena.frozen(TypeRef::from_closed(rigid_t));
    let u_inf = arena.frozen(TypeRef::from_closed(rigid_u));
    let i32_inf = arena.frozen(TypeRef::from_closed(TermId::I32));
    assert!(matches!(
        unify(&mut arena, pool, tid, t_inf, i32_inf, &mut budget),
        Err(UnifyError::RigidMismatch { rigid, .. }) if rigid == rigid_t_decl
    ));
    assert!(matches!(
        unify(&mut arena, pool, tid, t_inf, u_inf, &mut budget),
        Err(UnifyError::RigidMismatch { .. })
    ));

    // 2. With `fcu_ptc::LocalPtcStack` assuming `TypeEq(T, i32)`, PTC fallback proves equality!
    let mut ptc_stack = LocalPtcStack::new();
    ptc_stack.assume_type_eq(
        TypeRef::from_closed(rigid_t),
        TypeRef::from_closed(TermId::I32),
    );
    let mut ptc_world = FcuPtcWorld::new(&fcu);
    let mut adapter = FcuPtcAdapter::with_fcu_world(&ptc_stack, &mut ptc_world, tid);
    assert!(
        unify_with_ptc(
            &mut arena,
            pool,
            tid,
            t_inf,
            i32_inf,
            &mut adapter,
            UnifyOptions::default(),
            &mut budget,
        )
        .is_ok()
    );

    // 3. NormalForm heads NEVER unfold: `Identity<i32> != i32`!
    let id_inf = arena.frozen(TypeRef::from_closed(identity_i32));
    assert!(matches!(
        unify(&mut arena, pool, tid, id_inf, i32_inf, &mut budget),
        Err(UnifyError::NormalFormMismatch { .. })
    ));

    // 4. Speculative `InferenceCheckpoint` rollback leaves ZERO leaked meta bindings!
    let m1 = arena.fresh_meta(Sort::Type, false);
    let m2 = arena.fresh_meta(Sort::Type, false);
    let m1_t = arena.meta_term(m1);
    let m2_t = arena.meta_term(m2);
    let bool_inf = arena.frozen(TypeRef::from_closed(TermId::BOOL));

    let cp = arena.checkpoint();
    unify(&mut arena, pool, tid, m1_t, i32_inf, &mut budget).unwrap();
    unify(&mut arena, pool, tid, m2_t, bool_inf, &mut budget).unwrap();
    assert_eq!(
        freeze_type_ref(&arena, pool, tid, m1_t).unwrap(),
        TypeRef::from_closed(TermId::I32)
    );
    // Failed nested unification rolls back atomically too.
    assert!(unify(&mut arena, pool, tid, m1_t, bool_inf, &mut budget).is_err());
    // Now roll back the outer speculative trial completely!
    arena.rollback(cp);
    assert_eq!(arena.assigned(m1), None);
    assert_eq!(arena.assigned(m2), None);
    assert_eq!(
        freeze_type_ref(&arena, pool, tid, m1_t),
        Err(InferenceError::Unresolved(m1))
    );
}

// ── Test 3: `FrozenImplIndex` SwissTable, Blanket, Specialization & Ambiguity ─

#[test]
fn frozen_impl_index_specialization_pending_blanket_and_coherence_overlap() {
    let fcu = Fcu::new(1);
    let (pkg, root_mod) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;

    let trait_describe = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Describe",
    );
    let struct_sample = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Sample",
    );
    let struct_pair = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Pair",
    );

    let bound_0 = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let bound_1 = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 1,
            sort: Sort::Type,
        },
    );

    // `impl Describe for Sample<T>` (precision 1)
    let sample_t = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_sample,
            args: &[bound_0],
        },
    );
    let impl_sample_t = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_sample_t",
    );
    fcu.decls.impls.publish(
        impl_sample_t.0,
        ImplHeaderData {
            trait_decl: trait_describe,
            subject: sample_t,
            type_params: encode_param_decls(pool, tid, &[ParamDecl::ty()]),
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );

    // `impl Describe for Sample<i32>` (precision 2 — more specific!)
    let sample_i32 = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_sample,
            args: &[TermId::I32],
        },
    );
    let impl_sample_i32 = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_sample_i32",
    );
    fcu.decls.impls.publish(
        impl_sample_i32.0,
        ImplHeaderData {
            trait_decl: trait_describe,
            subject: sample_i32,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );

    // Blanket `impl Describe for T` (precision 0)
    let impl_blanket = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_blanket",
    );
    fcu.decls.impls.publish(
        impl_blanket.0,
        ImplHeaderData {
            trait_decl: trait_describe,
            subject: bound_0,
            type_params: encode_param_decls(pool, tid, &[ParamDecl::ty()]),
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );

    // Publish into `FrozenImplIndex` and freeze into O(1) SwissTable!
    let sample_head = TypeHeadKey::nominal(struct_sample);
    fcu.impl_index.publish_bucket(
        trait_describe,
        sample_head,
        vec![impl_sample_t, impl_sample_i32],
    );
    fcu.impl_index
        .publish_blankets(trait_describe, vec![impl_blanket]);
    fcu.impl_index.freeze();

    // Coherence check on `[impl_sample_t, impl_sample_i32, impl_blanket]` MUST be coherent (ordered precision 2 > 1 > 0)!
    let mut no_ptc = NoPtcOracle;
    let mut budget = Budget::default();
    let coh = check_bucket_coherence(
        &fcu,
        tid,
        &[impl_sample_t, impl_sample_i32, impl_blanket],
        &mut no_ptc,
        &mut budget,
    );
    assert!(
        coh.is_coherent(),
        "ordered specialization should be coherent: {:?}",
        coh.conflicts
    );

    let mut pt = fcu.per_thread(tid);
    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let overlay = LocalImplOverlay::new();
    let named = MountedNamedImpls::new();
    let qctx = ImplQueryContext::new(&overlay, &named);
    let caps = CapabilityEnv::new();

    // 1. `Sample<i32>` -> selects specialized `impl_sample_i32` (precision 2)!
    let q_i32 = arena.frozen(TypeRef::from_closed(sample_i32));
    match select_impl(
        &mut pt,
        &mut arena,
        &qctx,
        &caps,
        trait_describe,
        q_i32,
        &[],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        ImplSelection::Selected(s) => {
            assert_eq!(s.impl_decl, impl_sample_i32);
            assert_eq!(s.precision, 2);
            assert_eq!(s.source, ImplSource::FrozenIndex);
        }
        other => panic!("expected impl_sample_i32, got {other:?}"),
    }

    // 2. `Sample<bool>` -> `impl_sample_i32` excluded, selects `impl_sample_t` (precision 1)!
    let sample_bool = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_sample,
            args: &[TermId::BOOL],
        },
    );
    let q_bool = arena.frozen(TypeRef::from_closed(sample_bool));
    match select_impl(
        &mut pt,
        &mut arena,
        &qctx,
        &caps,
        trait_describe,
        q_bool,
        &[],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        ImplSelection::Selected(s) => {
            assert_eq!(s.impl_decl, impl_sample_t);
            assert_eq!(s.precision, 1);
            assert_eq!(
                s.subst_args.as_slice(),
                &[TypeRef::from_closed(TermId::BOOL)]
            );
        }
        other => panic!("expected impl_sample_t, got {other:?}"),
    }

    // 3. `Sample<?M>` -> MUST return `Pending` (MUST NOT commit broader `Sample<T>` while `Sample<i32>` is pending)!
    let meta_m = arena.fresh_meta(Sort::Type, false);
    let meta_m_term = arena.meta_term(meta_m);
    let q_open = arena.instantiate(sample_t, RuntimeEnvId::EMPTY, &[meta_m_term]);
    match select_impl(
        &mut pt,
        &mut arena,
        &qctx,
        &caps,
        trait_describe,
        q_open,
        &[],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        ImplSelection::Pending { blocked_on, .. } => {
            assert!(blocked_on.contains(&meta_m));
            // Verify meta_m was NOT mutated by the speculative trial!
            assert_eq!(arena.assigned(meta_m), None);
        }
        other => panic!("expected Pending for Sample<?M>, got {other:?}"),
    }

    // 4. `u64` (no head bucket) -> falls back to blanket `impl_blanket` (precision 0)!
    let q_u64 = arena.frozen(TypeRef::from_closed(TermId::U64));
    match select_impl(
        &mut pt,
        &mut arena,
        &qctx,
        &caps,
        trait_describe,
        q_u64,
        &[],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        ImplSelection::Selected(s) => {
            assert_eq!(s.impl_decl, impl_blanket);
            assert_eq!(s.precision, 0);
            assert_eq!(s.source, ImplSource::BlanketIndex);
        }
        other => panic!("expected blanket impl for u64, got {other:?}"),
    }

    // 5. Equal-precision overlap: `Pair<T, T>` vs `Pair<A, B>` (both precision 1) -> `COHERENCE_OVERLAP`!
    let pair_tt = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_pair,
            args: &[bound_0, bound_0],
        },
    );
    let pair_ab = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_pair,
            args: &[bound_0, bound_1],
        },
    );
    assert_eq!(
        compute_structural_precision(pool, pair_tt, &mut budget)
            .unwrap()
            .depth,
        1
    );
    assert_eq!(
        compute_structural_precision(pool, pair_ab, &mut budget)
            .unwrap()
            .depth,
        1
    );

    let impl_pair_tt = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_pair_tt",
    );
    fcu.decls.impls.publish(
        impl_pair_tt.0,
        ImplHeaderData {
            trait_decl: trait_describe,
            subject: pair_tt,
            type_params: encode_param_decls(pool, tid, &[ParamDecl::ty()]),
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    let impl_pair_ab = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_pair_ab",
    );
    fcu.decls.impls.publish(
        impl_pair_ab.0,
        ImplHeaderData {
            trait_decl: trait_describe,
            subject: pair_ab,
            type_params: encode_param_decls(pool, tid, &[ParamDecl::ty(), ParamDecl::ty()]),
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );

    let pair_coh = check_bucket_coherence(
        &fcu,
        tid,
        &[impl_pair_tt, impl_pair_ab],
        &mut no_ptc,
        &mut budget,
    );
    assert!(!pair_coh.is_coherent());
    assert!(matches!(
        pair_coh.conflicts[0],
        CoherenceConflict::Overlap {
            code: COHERENCE_OVERLAP_CODE,
            precision: 1,
            ..
        }
    ));

    // Selection on `Pair<i32, i32>` MUST also report `Ambiguous` with `COHERENCE_OVERLAP`!
    fcu.impl_index.publish_bucket(
        trait_describe,
        TypeHeadKey::nominal(struct_pair),
        vec![impl_pair_tt, impl_pair_ab],
    );
    fcu.impl_index.freeze();
    let pair_i32_i32 = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_pair,
            args: &[TermId::I32, TermId::I32],
        },
    );
    let q_pair = arena.frozen(TypeRef::from_closed(pair_i32_i32));
    match select_impl(
        &mut pt,
        &mut arena,
        &qctx,
        &caps,
        trait_describe,
        q_pair,
        &[],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        ImplSelection::Ambiguous {
            code,
            precision: 1,
            candidates,
            ..
        } => {
            assert_eq!(code, COHERENCE_OVERLAP_CODE);
            assert_eq!(candidates.len(), 2);
        }
        other => panic!("expected Ambiguous COHERENCE_OVERLAP, got {other:?}"),
    }
}

// ── Test 4: Builtin-Package Impl Exemption & Orphan Rule ────────────────────

#[test]
fn builtin_package_impl_exemption_and_user_orphan_rejection() {
    let fcu = Fcu::new(1);
    let (pkg_builtin, mod_builtin) = add_pkg(
        &fcu,
        "builtin",
        PackageFlags::BUILTIN_IMPL_EXEMPT | PackageFlags::AUTO_PRELUDE,
    );
    let (pkg_std, mod_std) = add_pkg(&fcu, "std", PackageFlags::BUILTIN_IMPL_EXEMPT);
    let (pkg_user, mod_user) = add_pkg(&fcu, "user_app", PackageFlags::IS_PRIMARY);
    let tid = ThreadId::MAIN;

    // Foreign trait defined in `builtin`
    let trait_eq = add_decl(
        &fcu,
        pkg_builtin,
        mod_builtin,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Eq",
    );

    // 1. `std` (one of the 6 builtin exempt packages) implementing `builtin.Eq` for builtin `i32` -> ALLOWED!
    let impl_std_i32 = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Impl,
        DeclFlags::empty(),
        "std_eq_i32",
    );
    assert_eq!(
        check_impl_ownership(&fcu, impl_std_i32, trait_eq, TermId::I32, &[]),
        Ok(OwnershipResult::BuiltinExempt(pkg_std))
    );

    // 2. `user_app` (NOT builtin-exempt) implementing `builtin.Eq` for `i32` -> ORPHAN VIOLATION!
    let impl_user_i32 = add_decl(
        &fcu,
        pkg_user,
        mod_user,
        DeclKind::Impl,
        DeclFlags::empty(),
        "user_eq_i32",
    );
    assert!(matches!(
        check_impl_ownership(&fcu, impl_user_i32, trait_eq, TermId::I32, &[]),
        Err(OwnershipError::OrphanViolation { impl_pkg, .. }) if impl_pkg == pkg_user
    ));

    // 3. Builtin exemption NEVER exempts duplicate/overlapping impls!
    let impl_std_i32_dup = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Impl,
        DeclFlags::empty(),
        "std_eq_i32_dup",
    );
    for d in [impl_std_i32, impl_std_i32_dup] {
        fcu.decls.impls.publish(
            d.0,
            ImplHeaderData {
                trait_decl: trait_eq,
                subject: TermId::I32,
                type_params: ExtraSlice::EMPTY,
                clauses: ExtraSlice::EMPTY,
                phase: ImplPhase::Runtime,
                named_impl: OptSymId::NONE,
                assoc_recipes: ExtraSlice::EMPTY,
                methods: ExtraSlice::EMPTY,
            },
        );
    }
    let mut no_ptc = NoPtcOracle;
    let mut budget = Budget::default();
    let report = check_bucket_coherence(
        &fcu,
        tid,
        &[impl_std_i32, impl_std_i32_dup],
        &mut no_ptc,
        &mut budget,
    );
    assert!(!report.is_coherent());
    assert!(matches!(
        report.conflicts[0],
        CoherenceConflict::Overlap {
            code: COHERENCE_OVERLAP_CODE,
            ..
        }
    ));
}

// ── Test 5: Independent trait identity and bidirectional priority ──

#[test]
fn independent_traits_prefer_matching_group_and_fall_back_both_ways() {
    let fcu = Fcu::new(1);
    let (pkg, root_mod) = add_pkg(&fcu, "std", PackageFlags::BUILTIN_IMPL_EXEMPT);
    let tid = ThreadId::MAIN;
    let str_head = type_head_key_of_term(&fcu.pool, TermId::STR);
    let mut no_ptc = NoPtcOracle;
    let mut budget = Budget::default();
    let mut pt = fcu.per_thread(tid);
    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let overlay = LocalImplOverlay::new();
    let named = MountedNamedImpls::new();
    let qctx = ImplQueryContext::new(&overlay, &named);
    let caps = CapabilityEnv::new();
    let q_str = arena.frozen(TypeRef::from_closed(TermId::STR));
    let trait_eq_rt = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Eq",
    );
    fcu.decls.sigs.publish(
        trait_eq_rt.0,
        empty_sig(TermId::TYPE, DeclAttrBits::empty()),
    );
    let trait_eq_ct = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::IS_COMPTIME,
        "Describe",
    );
    fcu.decls.sigs.publish(
        trait_eq_ct.0,
        empty_sig(TermId::TYPE, DeclAttrBits::empty()),
    );

    let impl_eq_rt = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_eq_rt",
    );
    fcu.decls.impls.publish(
        impl_eq_rt.0,
        ImplHeaderData {
            trait_decl: trait_eq_rt,
            subject: TermId::STR,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    let impl_eq_ct = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::IS_COMPTIME,
        "impl_eq_ct",
    );
    fcu.decls.impls.publish(
        impl_eq_ct.0,
        ImplHeaderData {
            trait_decl: trait_eq_ct,
            subject: TermId::STR,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Comptime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index
        .publish_bucket(trait_eq_rt, str_head, vec![impl_eq_rt]);
    fcu.impl_index
        .publish_bucket(trait_eq_ct, str_head, vec![impl_eq_ct]);
    fcu.impl_index.freeze();

    for (context, source, expected) in [
        (QueryPhase::Runtime, trait_eq_ct, impl_eq_ct),
        (QueryPhase::Comptime, trait_eq_rt, impl_eq_rt),
    ] {
        let result = select_member_trait_source(
            &mut pt,
            &mut arena,
            &qctx,
            &caps,
            &[source, source],
            q_str,
            context,
            &mut no_ptc,
            &mut budget,
        );
        assert!(
            matches!(result, MemberSourceSelection::Selected { trait_id, selected } if trait_id == source && selected.impl_decl == expected)
        );
    }

    // Comptime lookup prefers Describe over Eq.
    match select_member_trait_source(
        &mut pt,
        &mut arena,
        &qctx,
        &caps,
        &[trait_eq_rt, trait_eq_ct],
        q_str,
        QueryPhase::Comptime,
        &mut no_ptc,
        &mut budget,
    ) {
        MemberSourceSelection::Selected { trait_id, selected } => {
            assert_eq!(trait_id, trait_eq_ct);
            assert_eq!(selected.impl_decl, impl_eq_ct);
        }
        other => panic!("expected ComptimeEq priority in comptime phase, got {other:?}"),
    }

    // Runtime unqualified lookup selects `Eq` and ignores `ComptimeEq`!
    match select_member_trait_source(
        &mut pt,
        &mut arena,
        &qctx,
        &caps,
        &[trait_eq_rt, trait_eq_ct],
        q_str,
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        MemberSourceSelection::Selected { trait_id, selected } => {
            assert_eq!(trait_id, trait_eq_rt);
            assert_eq!(selected.impl_decl, impl_eq_rt);
        }
        other => panic!("expected runtime Eq in runtime phase, got {other:?}"),
    }
}

// ── Test 6: `DepGraph` `Dependee::ImplSet` / `BlanketImplSet` / `InherentSet` Recording ─

#[test]
fn dep_graph_records_impl_set_blanket_and_inherent_edges() {
    let fcu = Fcu::new(1);
    let (pkg, root_mod) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let tid = ThreadId::MAIN;

    let trait_show = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Show",
    );
    let fn_caller = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Function,
        DeclFlags::empty(),
        "caller",
    );
    let method_len = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Method,
        DeclFlags::empty(),
        "len",
    );
    let sym_len = fcu.pool.intern_sym(tid, "len");

    let str_head = type_head_key_of_term(&fcu.pool, TermId::STR);
    fcu.inherent_index.insert(str_head, sym_len, method_len);
    fcu.inherent_index.freeze();

    struct ProbeExec {
        trait_show: DeclId,
        sym_len: fcu::SymId,
    }
    impl UnitExecutor for ProbeExec {
        fn execute_unit(&self, pt: &mut PerThread<'_>, _unit: AnalUnit) -> ElabResult<u32> {
            let bump = BumpArena::new();
            let mut arena = InferenceArena::new(&bump);
            let overlay = LocalImplOverlay::new();
            let named = MountedNamedImpls::new();
            let qctx = ImplQueryContext::new(&overlay, &named);
            let caps = CapabilityEnv::new();
            let mut no_ptc = NoPtcOracle;
            let mut budget = Budget::default();
            let q_str = arena.frozen(TypeRef::from_closed(TermId::STR));

            let _ = select_impl(
                pt,
                &mut arena,
                &qctx,
                &caps,
                self.trait_show,
                q_str,
                &[],
                QueryPhase::Runtime,
                &mut no_ptc,
                &mut budget,
            );
            let inherent = resolve_inherent_members(pt, &arena, q_str, self.sym_len);
            assert_eq!(inherent.len(), 1);
            Ok(0)
        }
    }

    let exec = ProbeExec {
        trait_show,
        sym_len,
    };
    let caller_unit = AnalUnit::fn_body(fn_caller);
    let mut pt = fcu.per_thread(tid);
    pt.drive_unit(caller_unit, &exec).unwrap();

    // Verify `DepGraph` recorded exact `ImplSet`, `BlanketImplSet`, and `InherentSet` edges!
    let caller_slot = fcu.units.get_or_alloc(caller_unit);
    let impl_dep = Dependee::ImplSet {
        trait_id: trait_show,
        head: str_head,
    };
    let blanket_dep = Dependee::BlanketImplSet(trait_show);
    let inherent_dep = Dependee::InherentSet {
        head: str_head,
        name: sym_len,
    };

    assert!(fcu.deps.dependers_of(impl_dep).contains(&caller_slot));
    assert!(fcu.deps.dependers_of(blanket_dep).contains(&caller_slot));
    assert!(fcu.deps.dependers_of(inherent_dep).contains(&caller_slot));
}

// ── Test 7: Runtime-Dependent `quote .allocator` & `TypeRef` Env Preservation ─

#[test]
fn runtime_dependent_quote_allocator_default_vs_custom_and_freeze_barrier() {
    let fcu = Fcu::new(1);
    let (pkg_std, mod_std) = add_pkg(&fcu, "std", PackageFlags::BUILTIN_IMPL_EXEMPT);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;

    let default_alloc_global: GlobalRuntimeId = fcu
        .runtime_origins
        .get_or_intern(GlobalRuntimeOrigin::DefaultAllocator);
    let struct_default_alloc = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Struct,
        DeclFlags::empty(),
        "DefaultAllocator",
    );
    let struct_arena = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Struct,
        DeclFlags::empty(),
        "ArenaAllocator",
    );
    let struct_vec = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Vec",
    );

    let default_alloc_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_default_alloc,
            args: &[],
        },
    );
    let arena_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_arena,
            args: &[],
        },
    );

    let b_t = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let b_a = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 1,
            sort: Sort::Type,
        },
    );
    let b_alloc = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 2,
            sort: Sort::Runtime,
        },
    );
    let lift_ptr_a = {
        let ptr_a = pool.intern_term(tid, &TermKey::Pointer(b_a));
        pool.intern_term(tid, &TermKey::Lift(ptr_a))
    };
    let vec_template = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_vec,
            args: &[b_t, b_a, b_alloc],
        },
    );

    // `fn vec_new<T, .A: Type = DefaultAllocator, quote .allocator: lift *A = DefaultAllocator.default>(first: T) -> Vec<T, A, allocator>`
    let sym_t = pool.intern_sym(tid, "T");
    let sym_a = pool.intern_sym(tid, "A");
    let sym_alloc = pool.intern_sym(tid, "allocator");
    let sym_first = pool.intern_sym(tid, "first");

    let scheme = CallScheme {
        callee_decl: None,
        clause_params: vec![
            ClauseParamSpec {
                name: sym_t,
                sort: Sort::Type,
                domain: TermId::TYPE,
                kind: ClauseParamKind::Required,
            },
            ClauseParamSpec {
                name: sym_a,
                sort: Sort::Type,
                domain: TermId::TYPE,
                kind: ClauseParamKind::Optional {
                    default_template: default_alloc_ty,
                },
            },
            ClauseParamSpec {
                name: sym_alloc,
                sort: Sort::Runtime,
                domain: lift_ptr_a,
                kind: ClauseParamKind::QuoteRuntime {
                    default_global: Some(default_alloc_global),
                    default_template: None,
                },
            },
        ],
        value_params: vec![CallParamSpec {
            name: sym_first,
            ty_template: b_t,
            sort: Sort::Type,
            role: ParamRole::Positional,
        }],
        return_ty_template: vec_template,
        requirements: vec![],
        phase: QueryPhase::Runtime,
    };

    let mut pt = fcu.per_thread(tid);
    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let overlay = LocalImplOverlay::new();
    let named = MountedNamedImpls::new();
    let qctx = ImplQueryContext::new(&overlay, &named);
    let caps = CapabilityEnv::new();
    let mut no_ptc = NoPtcOracle;
    let mut no_lam = NoLambdaChecker;
    let mut budget = Budget::default();

    let call_args = vec![CallArg {
        source_index: 0,
        passing: ArgPassing::Positional,
        kind: CallArgKind::KnownType(TypeRef::from_closed(TermId::U8)),
    }];

    // Case A: Default allocator (`vec_new(1u8)`) -> `RuntimeGlobal(0)`, `env == EMPTY`!
    let res_default = infer_call::<fn(&mut PerThread<'_>, AnalUnit) -> ElabResult<u32>>(
        &mut pt,
        None,
        &mut arena,
        &qctx,
        &caps,
        &scheme,
        &[],
        &call_args,
        None,
        &mut no_lam,
        &mut no_ptc,
        &mut budget,
    )
    .expect("default allocator call should succeed");
    assert_eq!(res_default.return_type.env, RuntimeEnvId::EMPTY);
    assert!(contains_global_runtime(
        pool,
        res_default.return_type.core,
        default_alloc_global
    ));

    // Case B: Custom local arena allocators `a1` and `a2` share the SAME `core` TermId,
    //         preserve distinct `RuntimeEnvId`s, and MUST NOT unify with each other!
    let arena1_ref = runtime_atom_to_type_ref(pool, tid, RuntimeAtom::local(42, 1));
    let arena2_ref = runtime_atom_to_type_ref(pool, tid, RuntimeAtom::local(42, 2));

    let res_a1 = infer_call::<fn(&mut PerThread<'_>, AnalUnit) -> ElabResult<u32>>(
        &mut pt,
        None,
        &mut arena,
        &qctx,
        &caps,
        &scheme,
        &[
            ExplicitClauseArg::Named {
                name: sym_a,
                value: TypeRef::from_closed(arena_ty),
            },
            ExplicitClauseArg::Named {
                name: sym_alloc,
                value: arena1_ref,
            },
        ],
        &call_args,
        None,
        &mut no_lam,
        &mut no_ptc,
        &mut budget,
    )
    .expect("custom arena1 call should succeed");

    let res_a2 = infer_call::<fn(&mut PerThread<'_>, AnalUnit) -> ElabResult<u32>>(
        &mut pt,
        None,
        &mut arena,
        &qctx,
        &caps,
        &scheme,
        &[
            ExplicitClauseArg::Named {
                name: sym_a,
                value: TypeRef::from_closed(arena_ty),
            },
            ExplicitClauseArg::Named {
                name: sym_alloc,
                value: arena2_ref,
            },
        ],
        &call_args,
        None,
        &mut no_lam,
        &mut no_ptc,
        &mut budget,
    )
    .expect("custom arena2 call should succeed");

    // Same holed `core`, DIFFERENT `env`!
    assert_eq!(res_a1.return_type.core, res_a2.return_type.core);
    assert_ne!(res_a1.return_type.env, RuntimeEnvId::EMPTY);
    assert_ne!(res_a1.return_type.env, res_a2.return_type.env);
    assert_ne!(res_a1.return_type, res_a2.return_type);

    // Unifying `Vec<u8, Arena, a1>` with `Vec<u8, Arena, a2>` MUST fail with RuntimeIdentityMismatch!
    let v1 = arena.frozen(res_a1.return_type);
    let v2 = arena.frozen(res_a2.return_type);
    assert!(matches!(
        unify(&mut arena, pool, tid, v1, v2, &mut budget),
        Err(UnifyError::RuntimeIdentityMismatch { .. })
    ));

    // Case C: `freeze_type_ref` rejects unresolved metas cleanly!
    let unresolved_m = arena.fresh_meta(Sort::Type, false);
    let m_term = arena.meta_term(unresolved_m);
    let arena_ty_inf = arena.frozen(TypeRef::from_closed(arena_ty));
    let arena1_inf = arena.frozen(arena1_ref);
    let open_vec = arena.instantiate(
        vec_template,
        RuntimeEnvId::EMPTY,
        &[m_term, arena_ty_inf, arena1_inf],
    );
    assert_eq!(
        freeze_type_ref(&arena, pool, tid, open_vec),
        Err(InferenceError::Unresolved(unresolved_m))
    );
}

// ── Test 8: Associated Type Projection & `dyn Trait<args>` Vtable Dispatch ──

#[test]
fn associated_type_projection_and_dyn_trait_vtable_dispatch() {
    let fcu = Fcu::new(1);
    let (pkg, root_mod) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;

    // `trait Iter { type Item; fn next(*self) -> ?u8; }`
    let trait_iter = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Iter",
    );
    let assoc_item = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::AssocType,
        DeclFlags::empty(),
        "Item",
    );
    let method_next = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Method,
        DeclFlags::empty(),
        "next",
    );
    let struct_bytes = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Struct,
        DeclFlags::empty(),
        "BytesIter",
    );
    let impl_bytes_iter = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_bytes_iter",
    );
    let recipe_bytes_item = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::AssocType,
        DeclFlags::empty(),
        "BytesIter_Item",
    );

    let self_param = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let ptr_self = pool.intern_term(tid, &TermKey::Pointer(self_param));
    let next_sig = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: ptr_self,
                sort: Sort::Type,
            }],
            result: TermId::TY_OPT_U8,
        },
    );
    fcu.decls
        .sigs
        .publish(method_next.0, empty_sig(next_sig, DeclAttrBits::empty()));
    fcu.decls.traits.publish(
        trait_iter.0,
        TraitHeaderData {
            self_param,
            type_params: ExtraSlice::EMPTY,
            members: encode_decl_slice(pool, tid, &[assoc_item, method_next]),
            member_phases: encode_phase_slice(pool, tid, &[ImplPhase::Both, ImplPhase::Runtime]),
            super_capabilities: ExtraSlice::EMPTY,
        },
    );

    let bytes_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_bytes,
            args: &[],
        },
    );
    fcu.decls.impls.publish(
        impl_bytes_iter.0,
        ImplHeaderData {
            trait_decl: trait_iter,
            subject: bytes_ty,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: encode_decl_slice(pool, tid, &[recipe_bytes_item]),
            methods: encode_decl_slice(pool, tid, &[method_next]),
        },
    );
    fcu.impl_index.publish_bucket(
        trait_iter,
        TypeHeadKey::nominal(struct_bytes),
        vec![impl_bytes_iter],
    );
    fcu.impl_index.freeze();

    // Executor that publishes `AssociatedRecipeData` on demand via `pt.ensure_trait_assoc(...)`!
    struct AssocExec {
        recipe_decl: DeclId,
        impl_decl: DeclId,
        member_decl: DeclId,
    }
    impl UnitExecutor for AssocExec {
        fn execute_unit(&self, pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32> {
            if unit == AnalUnit::trait_assoc(self.recipe_decl) {
                pt.fcu.decls.assoc_recipes.publish(
                    self.recipe_decl.0,
                    AssociatedRecipeData {
                        impl_decl: self.impl_decl,
                        member_decl: self.member_decl,
                        equation_term: OptTermId::some(TermId::U8),
                        init_body: BodyIrHandle::NONE,
                    },
                );
                return Ok(0);
            }
            // Bucket/impl units are pre-populated above.
            Ok(0)
        }
    }

    let exec = AssocExec {
        recipe_decl: recipe_bytes_item,
        impl_decl: impl_bytes_iter,
        member_decl: assoc_item,
    };

    let mut pt = fcu.per_thread(tid);
    let overlay = LocalImplOverlay::new();
    let named = MountedNamedImpls::new();
    let qctx = ImplQueryContext::new(&overlay, &named);
    let caps = CapabilityEnv::new();
    let mut no_ptc = NoPtcOracle;
    let mut budget = Budget::default();

    // 1. Project `BytesIter.as(Iter).Item` -> `u8` via `pt.ensure_trait_assoc(...)`!
    let query = AssocQuery::new(
        TypeRef::from_closed(bytes_ty),
        trait_iter,
        assoc_item,
        SmallVec::new(),
        QueryPhase::Runtime,
    );
    match project_associated_type(
        &mut pt,
        Some(&exec),
        &qctx,
        &caps,
        &query,
        &mut no_ptc,
        &mut budget,
    ) {
        AssocResolution::Resolved {
            value, impl_decl, ..
        } => {
            assert_eq!(value, TypeRef::from_closed(TermId::U8));
            assert_eq!(impl_decl, Some(impl_bytes_iter));
        }
        other => panic!("expected BytesIter.Item == u8, got {other:?}"),
    }

    // 2. Build `dyn Iter` vtable layout and resolve `next` dispatch slot!
    let dyn_iter = pool.intern_term(
        tid,
        &TermKey::TraitObject {
            interface: trait_iter,
            args: &[],
        },
    );
    let sym_next = pool.intern_sym(tid, "next");
    let slot = resolve_dyn_method(
        &mut pt,
        Some(&exec),
        TypeRef::from_closed(dyn_iter),
        sym_next,
    )
    .expect("Iter should be object-safe")
    .expect("next slot should exist");
    assert_eq!(slot.slot_index, 0);
    assert_eq!(slot.member_decl, method_next);

    // 3. Verify `BytesIter -> dyn Iter` coercion!
    let (vtable, cap_out) = verify_dyn_coercion(
        &mut pt,
        Some(&exec),
        &qctx,
        &caps,
        TypeRef::from_closed(bytes_ty),
        trait_iter,
        &[],
        &mut no_ptc,
        &mut budget,
    )
    .expect("dyn coercion should validate vtable");
    assert_eq!(vtable.slots.len(), 1);
    assert!(
        matches!(cap_out, CapabilityOutcome::Satisfied(CapabilityWitness::Impl { impl_decl, .. }) if impl_decl == impl_bytes_iter)
    );

    // 4. Verify non-object-safe traits (generic method / missing receiver) are rejected!
    let bad_trait = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "NotObjSafe",
    );
    let bad_method = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Method,
        DeclFlags::IS_GENERIC,
        "generic_m",
    );
    fcu.decls
        .sigs
        .publish(bad_method.0, empty_sig(next_sig, DeclAttrBits::empty()));
    fcu.decls.traits.publish(
        bad_trait.0,
        TraitHeaderData {
            self_param,
            type_params: ExtraSlice::EMPTY,
            members: encode_decl_slice(pool, tid, &[bad_method]),
            member_phases: encode_phase_slice(pool, tid, &[ImplPhase::Runtime]),
            super_capabilities: ExtraSlice::EMPTY,
        },
    );
    assert!(matches!(
        build_vtable_layout(&mut pt, Some(&exec), bad_trait, &[]),
        Err(ObjectSafetyError::GenericMethod { member, .. }) if member == bad_method
    ));
}

// ── Test 9: LocalImplOverlay, MountedNamedImpls, Routing & Super-Trait Caps ─

#[test]
fn local_overlay_named_mounts_parameter_routing_and_super_trait_capabilities() {
    let fcu = Fcu::new(1);
    let (pkg, root_mod) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;

    // 1. `LocalImplOverlay` & `MountedNamedImpls` (via `ModuleTree::lookup_export`) without
    //    mutating `Fcu::impl_index`!
    let trait_fmt = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Fmt",
    );
    let struct_tok = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Token",
    );
    let tok_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_tok,
            args: &[],
        },
    );
    let tok_head = TypeHeadKey::nominal(struct_tok);

    let local_impl = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "local_fmt_tok",
    );
    fcu.decls.impls.publish(
        local_impl.0,
        ImplHeaderData {
            trait_decl: trait_fmt,
            subject: tok_ty,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );

    let named_sym = pool.intern_sym(tid, "hex_fmt");
    let named_impl = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::NAMED_IMPL,
        "hex_fmt",
    );
    fcu.decls.impls.publish(
        named_impl.0,
        ImplHeaderData {
            trait_decl: trait_fmt,
            subject: tok_ty,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::some(named_sym),
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.modules.insert_export(root_mod, named_sym, named_impl);

    let mut pt = fcu.per_thread(tid);
    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let q_tok = arena.frozen(TypeRef::from_closed(tok_ty));
    let caps = CapabilityEnv::new();
    let mut no_ptc = NoPtcOracle;
    let mut budget = Budget::default();

    // Empty overlay + empty named mounts -> NotFound (global FrozenImplIndex is untouched!).
    let mut overlay = LocalImplOverlay::new();
    let mut named = MountedNamedImpls::new();
    let qctx_empty = ImplQueryContext::new(&overlay, &named);
    assert_eq!(
        select_impl(
            &mut pt,
            &mut arena,
            &qctx_empty,
            &caps,
            trait_fmt,
            q_tok,
            &[],
            QueryPhase::Runtime,
            &mut no_ptc,
            &mut budget
        ),
        ImplSelection::NotFound
    );

    // Push into `LocalImplOverlay` -> selected from `ImplSource::LocalOverlay`, then rollback!
    let ov_cp = overlay.checkpoint();
    overlay.push(trait_fmt, tok_head, local_impl);
    let qctx_local = ImplQueryContext::new(&overlay, &named);
    match select_impl(
        &mut pt,
        &mut arena,
        &qctx_local,
        &caps,
        trait_fmt,
        q_tok,
        &[],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        ImplSelection::Selected(s) => {
            assert_eq!(s.impl_decl, local_impl);
            assert_eq!(s.source, ImplSource::LocalOverlay);
        }
        other => panic!("expected LocalOverlay selection, got {other:?}"),
    }
    overlay.rollback(ov_cp);

    // Mount named `impl:hex_fmt` from `ModuleTree` -> selected via `ImplSource::NamedMount`!
    assert_eq!(
        named.mount_from_module(&mut pt, root_mod, named_sym),
        Some(named_impl)
    );
    let qctx_named = ImplQueryContext::new(&overlay, &named);
    match select_impl(
        &mut pt,
        &mut arena,
        &qctx_named,
        &caps,
        trait_fmt,
        q_tok,
        &[],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        ImplSelection::Selected(s) => {
            assert_eq!(s.impl_decl, named_impl);
            assert_eq!(s.source, ImplSource::NamedMount(named_sym));
        }
        other => panic!("expected NamedMount selection, got {other:?}"),
    }

    // 2. Parameter routing: `implicit` + `post do` -> `ParamRole::Lambda` + generic variadic collector!
    let s_head = pool.intern_sym(tid, "head");
    let s_items = pool.intern_sym(tid, "items");
    let s_action = pool.intern_sym(tid, "action");
    let s_bias = pool.intern_sym(tid, "bias");

    let params = vec![
        CallParamSpec {
            name: s_head,
            ty_template: TermId::BOOL,
            sort: Sort::Type,
            role: ParamRole::Positional,
        },
        CallParamSpec {
            name: s_items,
            ty_template: TermId::TY_EMPTY_TUPLE,
            sort: Sort::Type,
            role: ParamRole::VariadicCollector {
                collector_ty_template: TermId::TY_EMPTY_TUPLE,
            },
        },
        CallParamSpec {
            name: s_action,
            ty_template: TermId::UNIT,
            sort: Sort::Type,
            role: ParamRole::Lambda,
        },
        CallParamSpec {
            name: s_bias,
            ty_template: TermId::I32,
            sort: Sort::Type,
            role: ParamRole::Implicit,
        },
    ];

    let args = vec![
        CallArg {
            source_index: 0,
            passing: ArgPassing::Positional,
            kind: CallArgKind::KnownType(TypeRef::from_closed(TermId::BOOL)),
        },
        CallArg {
            source_index: 1,
            passing: ArgPassing::Positional,
            kind: CallArgKind::KnownType(TypeRef::from_closed(TermId::U8)),
        },
        CallArg {
            source_index: 2,
            passing: ArgPassing::Named(s_bias),
            kind: CallArgKind::KnownType(TypeRef::from_closed(TermId::I32)),
        },
        CallArg {
            source_index: 3,
            passing: ArgPassing::Positional,
            kind: CallArgKind::KnownType(TypeRef::from_closed(TermId::U16)),
        },
        CallArg {
            source_index: 4,
            passing: ArgPassing::PostDo,
            kind: CallArgKind::KnownType(TypeRef::from_closed(TermId::UNIT)),
        },
    ];

    let plan = route_call_arguments(&params, &args).expect("routing should succeed");
    assert_eq!(
        plan.param_sources[0],
        RoutedParamSource::Direct { source_index: 0 }
    );
    assert_eq!(
        plan.param_sources[1],
        RoutedParamSource::Collected {
            source_indices: SmallVec::from_slice(&[1, 3])
        }
    );
    assert_eq!(
        plan.param_sources[2],
        RoutedParamSource::Direct { source_index: 4 }
    );
    assert_eq!(
        plan.param_sources[3],
        RoutedParamSource::Direct { source_index: 2 }
    );
    // Source evaluation order MUST be strictly `[0, 1, 2, 3, 4]` even though `.bias` was interleaved!
    let eval_src_indices: Vec<usize> = plan.eval_order.iter().map(|s| s.source_index).collect();
    assert_eq!(eval_src_indices, vec![0, 1, 2, 3, 4]);

    // Missing `implicit` parameter MUST be rejected (never falls back to lexical search)!
    let missing_implicit_args: Vec<CallArg> =
        args.into_iter().filter(|a| a.source_index != 2).collect();
    assert_eq!(
        route_call_arguments(&params, &missing_implicit_args),
        Err(CallError::MissingImplicitArg(s_bias))
    );

    // 3. Super-trait capability closure: `requires T :- Ord` implies `T :- Eq`!
    let trait_eq = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Eq",
    );
    let trait_ord = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Ord",
    );
    let self_b = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    fcu.decls.traits.publish(
        trait_ord.0,
        TraitHeaderData {
            self_param: self_b,
            type_params: ExtraSlice::EMPTY,
            members: ExtraSlice::EMPTY,
            member_phases: ExtraSlice::EMPTY,
            super_capabilities: encode_clauses(
                pool,
                tid,
                &[ClauseItem::TraitBound {
                    subject: self_b,
                    trait_id: trait_eq,
                    trait_args: SmallVec::new(),
                }],
            ),
        },
    );

    let rigid_t_decl = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::TypeAlias,
        DeclFlags::empty(),
        "T_ord",
    );
    let rigid_t = pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: rigid_t_decl,
            sort: Sort::Type,
        },
    );
    let mut cap_env = CapabilityEnv::new();
    cap_env.push(TraitGoal::new(
        TypeRef::from_closed(rigid_t),
        trait_ord,
        SmallVec::new(),
        QueryPhase::Runtime,
    ));

    let eq_goal = TraitGoal::new(
        TypeRef::from_closed(rigid_t),
        trait_eq,
        SmallVec::new(),
        QueryPhase::Runtime,
    );
    let empty_overlay = LocalImplOverlay::new();
    let empty_named = MountedNamedImpls::new();
    let qctx_empty = ImplQueryContext::new(&empty_overlay, &empty_named);
    let outcome = discharge_trait_goal::<fn(&mut PerThread<'_>, AnalUnit) -> ElabResult<u32>>(
        &mut pt,
        None,
        &qctx_empty,
        &cap_env,
        &eq_goal,
        &mut no_ptc,
        &mut budget,
    );
    assert!(matches!(
        outcome,
        CapabilityOutcome::Satisfied(CapabilityWitness::Given {
            assumption_index: 0,
            via_super: Some(s),
        }) if s == trait_ord
    ));
}

#[test]
fn independent_specialization_coherence_and_closure_subject() {
    let fcu = Fcu::new(1);
    let (pkg, root_mod) = add_pkg(&fcu, "app", PackageFlags::empty());
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;

    let trait_dual = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Dual",
    );
    let pair_decl = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Pair",
    );
    let tag_a_decl = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Struct,
        DeclFlags::empty(),
        "TagA",
    );
    let tag_b_decl = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Struct,
        DeclFlags::empty(),
        "TagB",
    );
    let tag_a = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: tag_a_decl,
            args: &[],
        },
    );
    let tag_b = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: tag_b_decl,
            args: &[],
        },
    );
    let bound0 = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let pair_a_t = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: pair_decl,
            args: &[tag_a, bound0],
        },
    );
    let pair_u_b = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: pair_decl,
            args: &[bound0, tag_b],
        },
    );
    let one_ty_param = encode_param_decls(pool, tid, &[ParamDecl::ty()]);

    // Equal precision overlap inside one declaration is still a conflict.
    let impl_a_rt = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_pair_a_rt",
    );
    fcu.decls.impls.publish(
        impl_a_rt.0,
        ImplHeaderData {
            trait_decl: trait_dual,
            subject: pair_a_t,
            type_params: one_ty_param,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    let impl_b_rt = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_pair_b_rt",
    );
    fcu.decls.impls.publish(
        impl_b_rt.0,
        ImplHeaderData {
            trait_decl: trait_dual,
            subject: pair_u_b,
            type_params: one_ty_param,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    let mut no_ptc = NoPtcOracle;
    let mut budget = Budget::default();
    let coh = check_bucket_coherence(&fcu, tid, &[impl_a_rt, impl_b_rt], &mut no_ptc, &mut budget);
    assert!(
        !coh.is_coherent(),
        "equal-precision overlap `Pair<TagA, T>` vs `Pair<U, TagB>` must conflict"
    );

    let other_trait = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::IS_COMPTIME,
        "Describe",
    );
    // Same head under a different definition has independent coherence.
    let impl_blanket_rt = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_blanket_rt",
    );
    fcu.decls.impls.publish(
        impl_blanket_rt.0,
        ImplHeaderData {
            trait_decl: trait_dual,
            subject: bound0,
            type_params: one_ty_param,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    let impl_blanket_ct = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::IS_COMPTIME,
        "impl_blanket_ct",
    );
    fcu.decls.impls.publish(
        impl_blanket_ct.0,
        ImplHeaderData {
            trait_decl: other_trait,
            subject: bound0,
            type_params: one_ty_param,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Comptime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    let coh_ok = check_bucket_coherence(
        &fcu,
        tid,
        &[impl_blanket_rt, impl_blanket_ct],
        &mut no_ptc,
        &mut budget,
    );
    assert!(
        coh_ok.is_coherent(),
        "separate definitions must be coherent"
    );

    // An ordinary specialization has no effect on another definition.
    let impl_i32_rt = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_i32_rt",
    );
    fcu.decls.impls.publish(
        impl_i32_rt.0,
        ImplHeaderData {
            trait_decl: trait_dual,
            subject: TermId::I32,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index.publish_bucket(
        trait_dual,
        type_head_key_of_term(pool, TermId::I32),
        vec![impl_i32_rt],
    );
    fcu.impl_index
        .publish_blankets(trait_dual, vec![impl_blanket_rt]);
    fcu.impl_index
        .publish_blankets(other_trait, vec![impl_blanket_ct]);
    fcu.impl_index.freeze();

    let mut pt = fcu.per_thread(tid);
    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let overlay = LocalImplOverlay::new();
    let named = MountedNamedImpls::new();
    let qctx = ImplQueryContext::new(&overlay, &named);
    let caps = CapabilityEnv::new();
    let q_i32 = arena.frozen(TypeRef::from_closed(TermId::I32));

    for (definition, expected) in [(trait_dual, impl_i32_rt), (other_trait, impl_blanket_ct)] {
        for phase in [QueryPhase::Comptime, QueryPhase::Runtime] {
            let sel = select_impl(
                &mut pt,
                &mut arena,
                &qctx,
                &caps,
                definition,
                q_i32,
                &[],
                phase,
                &mut no_ptc,
                &mut budget,
            );
            assert!(
                matches!(&sel, ImplSelection::Selected(s) if s.impl_decl == expected),
                "{sel:?}"
            );
        }
    }

    // C25-D: Closure types cannot be the subject of user impls AND user blanket impls are
    // excluded when queried on a closure subject.
    let fn_sig = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[],
            result: TermId::I32,
        },
    );
    let closure_ty = pool.intern_term(
        tid,
        &TermKey::Closure {
            environment: &[TermId::I32],
            signature: fn_sig,
        },
    );
    let impl_clos = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_clos",
    );
    assert!(matches!(
        check_impl_ownership(&fcu, impl_clos, trait_dual, closure_ty, &[]),
        Err(OwnershipError::ClosureSubjectForbidden { .. })
    ));

    let q_clos = arena.frozen(TypeRef::from_closed(closure_ty));
    let sel_clos = select_impl(
        &mut pt,
        &mut arena,
        &qctx,
        &caps,
        trait_dual,
        q_clos,
        &[],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    );
    assert!(
        matches!(sel_clos, ImplSelection::NotFound),
        "user blanket impl must not match closure subject, got {sel_clos:?}"
    );
}

#[test]
fn coherence_blanket_inherent_ordered_local_identity_and_subtree_locality() {
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;

    let (pkg_base, mod_base) = add_pkg(&fcu, "base", PackageFlags::empty());
    let (pkg_app, mod_app_root) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let mod_sub_a = fcu.modules.add_module(
        pkg_app,
        Some(mod_app_root),
        false,
        pool.intern_sym(tid, "a"),
    );
    let mod_sub_a_child = fcu.modules.add_module(
        pkg_app,
        Some(mod_sub_a),
        false,
        pool.intern_sym(tid, "child"),
    );
    let mod_sub_b = fcu.modules.add_module(
        pkg_app,
        Some(mod_app_root),
        false,
        pool.intern_sym(tid, "b"),
    );

    // Foreign trait `base.Label` and foreign generic wrapper `base.Pair<A, B>`.
    let trait_label = add_decl(
        &fcu,
        pkg_base,
        mod_base,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Label",
    );
    let pair_decl = add_decl(
        &fcu,
        pkg_base,
        mod_base,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Pair",
    );

    // Local struct `app.a.LocalA` and `app.RootStruct`.
    let local_a_decl = add_decl(
        &fcu,
        pkg_app,
        mod_sub_a,
        DeclKind::Struct,
        DeclFlags::empty(),
        "LocalA",
    );
    let local_a_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: local_a_decl,
            args: &[],
        },
    );
    let root_struct_decl = add_decl(
        &fcu,
        pkg_app,
        mod_app_root,
        DeclKind::Struct,
        DeclFlags::empty(),
        "RootStruct",
    );
    let root_struct_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: root_struct_decl,
            args: &[],
        },
    );

    let bound_t = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let pair_local_t = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: pair_decl,
            args: &[local_a_ty, bound_t],
        },
    );
    let pair_t_local = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: pair_decl,
            args: &[bound_t, local_a_ty],
        },
    );
    let assoc_of_t = pool.intern_term(
        tid,
        &TermKey::AssociatedType {
            interface: trait_label,
            member: DeclId(999),
            subject: bound_t,
            args: &[],
        },
    );
    let pair_assoc_local = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: pair_decl,
            args: &[assoc_of_t, local_a_ty],
        },
    );

    // 1. Blanket inherent impl `impl T where T` MUST be rejected.
    let impl_blanket_inh = add_decl(
        &fcu,
        pkg_app,
        mod_app_root,
        DeclKind::Impl,
        DeclFlags::empty(),
        "blanket_inh",
    );
    assert!(matches!(
        check_inherent_ownership(&fcu, impl_blanket_inh, bound_t),
        Err(OwnershipError::InherentRequiresLocalHead { impl_pkg, .. }) if impl_pkg == pkg_app
    ));

    // 2. Closure inherent impl MUST be rejected for user packages (both `Closure` and `ContextualClosure`).
    let fn_sig = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[],
            result: TermId::I32,
        },
    );
    let clos_ty = pool.intern_term(
        tid,
        &TermKey::Closure {
            environment: &[TermId::I32],
            signature: fn_sig,
        },
    );
    let ctx_clos_ty = pool.intern_term(
        tid,
        &TermKey::ContextualClosure {
            context: TermId::CLOSURE_CONTEXT_TYPE,
            signature: fn_sig,
        },
    );
    assert!(matches!(
        check_inherent_ownership(&fcu, impl_blanket_inh, clos_ty),
        Err(OwnershipError::ClosureSubjectForbidden { impl_pkg }) if impl_pkg == pkg_app
    ));
    assert!(matches!(
        check_closure_subject(&fcu, pkg_app, ctx_clos_ty),
        Err(OwnershipError::ClosureSubjectForbidden { impl_pkg }) if impl_pkg == pkg_app
    ));

    // 3. Ordered local identity rule (`docs/traits/coherence.md`):
    //    - `Pair<LocalA, T>`: LocalA appears before T -> ALLOWED.
    //    - `Pair<T, LocalA>`: uncovered T precedes LocalA -> REJECTED.
    //    - `Pair<T.Assoc, LocalA>`: undetermined structure precedes LocalA -> REJECTED.
    //    - `Label<LocalA> for i32`: concrete foreign subject then local trait arg -> ALLOWED.
    //    - `Label<LocalA> for T`: uncovered T in subject before local trait arg -> REJECTED.
    let impl_in_a = add_decl(
        &fcu,
        pkg_app,
        mod_sub_a,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_in_a",
    );
    assert_eq!(
        check_impl_ownership(&fcu, impl_in_a, trait_label, pair_local_t, &[]),
        Ok(OwnershipResult::LocalNominal(local_a_decl))
    );
    assert!(matches!(
        check_impl_ownership(&fcu, impl_in_a, trait_label, pair_t_local, &[]),
        Err(OwnershipError::OpenBeforeLocalIdentity { impl_pkg }) if impl_pkg == pkg_app
    ));
    assert!(matches!(
        check_impl_ownership(&fcu, impl_in_a, trait_label, pair_assoc_local, &[]),
        Err(OwnershipError::OpenBeforeLocalIdentity { impl_pkg }) if impl_pkg == pkg_app
    ));
    assert_eq!(
        check_impl_ownership(&fcu, impl_in_a, trait_label, TermId::I32, &[local_a_ty]),
        Ok(OwnershipResult::LocalNominal(local_a_decl))
    );
    assert!(matches!(
        check_impl_ownership(&fcu, impl_in_a, trait_label, bound_t, &[local_a_ty]),
        Err(OwnershipError::OpenBeforeLocalIdentity { impl_pkg }) if impl_pkg == pkg_app
    ));

    // 4. Non-root module-subtree locality (`docs/compilation/incremental-architecture.md`):
    //    - Impl in `a` or `a.child` for `a.LocalA` (or `Pair<a.LocalA, T>`) -> ALLOWED.
    //    - Impl in sibling `b` for `a.LocalA` -> REJECTED.
    //    - Impl in `a` for root-module `RootStruct` -> REJECTED (root does NOT diffuse downward!).
    //    - Named `impl:name` and block-local `IS_LOCAL_IMPL` bypass subtree check.
    let impl_in_a_child = add_decl(
        &fcu,
        pkg_app,
        mod_sub_a_child,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_in_a_child",
    );
    let impl_in_b = add_decl(
        &fcu,
        pkg_app,
        mod_sub_b,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_in_b",
    );
    let named_in_b = add_decl(
        &fcu,
        pkg_app,
        mod_sub_b,
        DeclKind::Impl,
        DeclFlags::NAMED_IMPL,
        "named_in_b",
    );
    let local_in_b = add_decl(
        &fcu,
        pkg_app,
        mod_sub_b,
        DeclKind::Impl,
        DeclFlags::IS_LOCAL_IMPL,
        "local_in_b",
    );
    assert!(check_anonymous_subtree_locality(&fcu, impl_in_a, trait_label, pair_local_t).is_ok());
    assert!(
        check_anonymous_subtree_locality(&fcu, impl_in_a_child, trait_label, local_a_ty).is_ok()
    );
    assert!(matches!(
        check_anonymous_subtree_locality(&fcu, impl_in_b, trait_label, local_a_ty),
        Err(OwnershipError::AnonymousImplOutsideSubtree { impl_decl }) if impl_decl == impl_in_b
    ));
    assert!(matches!(
        check_anonymous_subtree_locality(&fcu, impl_in_a, trait_label, root_struct_ty),
        Err(OwnershipError::AnonymousImplOutsideSubtree { impl_decl }) if impl_decl == impl_in_a
    ));
    assert!(check_anonymous_subtree_locality(&fcu, named_in_b, trait_label, local_a_ty).is_ok());
    assert!(check_anonymous_subtree_locality(&fcu, local_in_b, trait_label, local_a_ty).is_ok());
}

#[test]
fn dyn_method_call_validation_rejects_non_receiver_self_generics_comptime_and_cycles() {
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;
    let (pkg, root_mod) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let mut pt = fcu.per_thread(tid);
    let exec = NoExec;

    let tr = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Obj",
    );
    let self_param = pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: tr,
            sort: Sort::Type,
        },
    );
    let ptr_self = pool.intern_term(tid, &TermKey::Pointer(self_param));
    fcu.decls.traits.publish(
        tr.0,
        TraitHeaderData {
            self_param,
            type_params: ExtraSlice::EMPTY,
            members: ExtraSlice::EMPTY,
            member_phases: ExtraSlice::EMPTY,
            super_capabilities: ExtraSlice::EMPTY,
        },
    );

    let m_ok = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Method,
        DeclFlags::empty(),
        "read",
    );
    let ok_sig = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: ptr_self,
                sort: Sort::Runtime,
            }],
            result: self_param,
        },
    );
    // Returning `Self` is allowed for Flurry `dyn Trait` (re-boxes into `dyn Trait`).
    assert!(
        validate_dyn_method_call(
            &mut pt,
            Some(&exec),
            tr,
            tr,
            m_ok,
            self_param,
            &[ptr_self],
            ok_sig,
            0,
        )
        .is_ok()
    );

    // Non-receiver `*Self` parameter MUST be rejected.
    assert!(matches!(
        validate_dyn_method_call(
            &mut pt,
            Some(&exec),
            tr,
            tr,
            m_ok,
            self_param,
            &[ptr_self, ptr_self],
            ok_sig,
            0,
        ),
        Err(ObjectSafetyError::NonReceiverSelf { .. })
    ));

    // Method-level generic parameters MUST be rejected.
    assert!(matches!(
        validate_dyn_method_call(
            &mut pt,
            Some(&exec),
            tr,
            tr,
            m_ok,
            self_param,
            &[ptr_self],
            ok_sig,
            1,
        ),
        Err(ObjectSafetyError::GenericMethod { .. })
    ));

    // Comptime parameter MUST be rejected.
    let ct_sig = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[
                ParamSpec {
                    ty: ptr_self,
                    sort: Sort::Runtime,
                },
                ParamSpec {
                    ty: TermId::U32,
                    sort: Sort::ComptimeValue,
                },
            ],
            result: TermId::I32,
        },
    );
    assert!(matches!(
        validate_dyn_method_call(
            &mut pt,
            Some(&exec),
            tr,
            tr,
            m_ok,
            self_param,
            &[ptr_self, TermId::U32],
            ct_sig,
            0,
        ),
        Err(ObjectSafetyError::ComptimeOnlyMember { .. })
    ));

    // Missing `self` receiver MUST be rejected.
    assert!(matches!(
        validate_dyn_method_call(
            &mut pt,
            Some(&exec),
            tr,
            tr,
            m_ok,
            self_param,
            &[TermId::I32],
            ok_sig,
            0,
        ),
        Err(ObjectSafetyError::MissingReceiver { .. })
    ));
}

// ── Wave 2A: Closure Structural `Send` / `Sync` Marker-Trait Propagation ─────

#[test]
fn wave2a_closure_structural_send_sync_propagation_and_user_trait_isolation() {
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;

    let (pkg_std, mod_std) = add_pkg(&fcu, "std", PackageFlags::BUILTIN_IMPL_EXEMPT);
    let (pkg_app, mod_app) = add_pkg(&fcu, "my_app", PackageFlags::empty());

    let trait_send = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Trait,
        DeclFlags::IS_PUBLIC,
        "Send",
    );
    let trait_sync = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Trait,
        DeclFlags::IS_PUBLIC,
        "Sync",
    );
    // A user-defined trait that happens to be named `Send` in a non-`std` package MUST NOT
    // receive automatic closure propagation!
    let user_send = add_decl(
        &fcu,
        pkg_app,
        mod_app,
        DeclKind::Trait,
        DeclFlags::IS_PUBLIC,
        "Send",
    );

    let send_only_decl = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Struct,
        DeclFlags::IS_PUBLIC,
        "FileHandle",
    );
    let non_send_decl = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Struct,
        DeclFlags::IS_PUBLIC,
        "RcBox",
    );

    let send_only_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: send_only_decl,
            args: &[],
        },
    );
    let non_send_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: non_send_decl,
            args: &[],
        },
    );
    let ptr_i32 = fcu.pool.intern_term(tid, &TermKey::Pointer(TermId::I32));
    let fn_sig = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[],
            result: TermId::I32,
        },
    );

    // Publish `impl Send for i32`, `impl Sync for i32`, `impl Send for FileHandle` (NOT Sync),
    // and NO `Send`/`Sync` for `RcBox` or `*i32`.
    let impl_send_i32 = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Impl,
        DeclFlags::empty(),
        "send_i32",
    );
    let impl_sync_i32 = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Impl,
        DeclFlags::empty(),
        "sync_i32",
    );
    let impl_send_file = add_decl(
        &fcu,
        pkg_std,
        mod_std,
        DeclKind::Impl,
        DeclFlags::empty(),
        "send_file",
    );
    fcu.decls.impls.publish(
        impl_send_i32.0,
        ImplHeaderData {
            trait_decl: trait_send,
            subject: TermId::I32,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
            assoc_recipes: ExtraSlice::EMPTY,
        },
    );
    fcu.decls.impls.publish(
        impl_sync_i32.0,
        ImplHeaderData {
            trait_decl: trait_sync,
            subject: TermId::I32,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
            assoc_recipes: ExtraSlice::EMPTY,
        },
    );
    fcu.decls.impls.publish(
        impl_send_file.0,
        ImplHeaderData {
            trait_decl: trait_send,
            subject: send_only_ty,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
            assoc_recipes: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index.publish_bucket(
        trait_send,
        TypeHeadKey::primitive(TermId::I32.0),
        vec![impl_send_i32],
    );
    fcu.impl_index.publish_bucket(
        trait_sync,
        TypeHeadKey::primitive(TermId::I32.0),
        vec![impl_sync_i32],
    );
    fcu.impl_index.publish_bucket(
        trait_send,
        TypeHeadKey::nominal(send_only_decl),
        vec![impl_send_file],
    );
    fcu.impl_index.freeze();

    // Closure types:
    let clos_empty = fcu.pool.intern_term(
        tid,
        &TermKey::Closure {
            environment: &[],
            signature: fn_sig,
        },
    );
    let clos_send_and_sync = fcu.pool.intern_term(
        tid,
        &TermKey::Closure {
            environment: &[TermId::I32],
            signature: fn_sig,
        },
    );
    let clos_send_only = fcu.pool.intern_term(
        tid,
        &TermKey::Closure {
            environment: &[TermId::I32, send_only_ty],
            signature: fn_sig,
        },
    );
    let clos_capturing_ptr = fcu.pool.intern_term(
        tid,
        &TermKey::Closure {
            environment: &[TermId::I32, ptr_i32],
            signature: fn_sig,
        },
    );
    let clos_capturing_rc = fcu.pool.intern_term(
        tid,
        &TermKey::Closure {
            environment: &[non_send_ty],
            signature: fn_sig,
        },
    );
    let nested_good = fcu.pool.intern_term(
        tid,
        &TermKey::Closure {
            environment: &[clos_send_and_sync],
            signature: fn_sig,
        },
    );
    let nested_bad = fcu.pool.intern_term(
        tid,
        &TermKey::Closure {
            environment: &[clos_capturing_ptr],
            signature: fn_sig,
        },
    );
    let ctx_good = fcu.pool.intern_term(
        tid,
        &TermKey::ClosureContextValue(&[TermId::I32, send_only_ty]),
    );
    let ctx_clos_good = fcu.pool.intern_term(
        tid,
        &TermKey::ContextualClosure {
            context: ctx_good,
            signature: fn_sig,
        },
    );
    let ctx_bad = fcu
        .pool
        .intern_term(tid, &TermKey::ClosureContextValue(&[TermId::I32, ptr_i32]));
    let ctx_clos_bad = fcu.pool.intern_term(
        tid,
        &TermKey::ContextualClosure {
            context: ctx_bad,
            signature: fn_sig,
        },
    );
    let rigid_c_decl = add_decl(
        &fcu,
        pkg_app,
        mod_app,
        DeclKind::Const,
        DeclFlags::empty(),
        "c",
    );
    let rigid_c = fcu.pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: rigid_c_decl,
            sort: Sort::Type,
        },
    );
    let ctx_clos_open = fcu.pool.intern_term(
        tid,
        &TermKey::ContextualClosure {
            context: rigid_c,
            signature: fn_sig,
        },
    );

    let mut pt = fcu.per_thread(tid);
    let overlay = LocalImplOverlay::new();
    let mounts = MountedNamedImpls::new();
    let qctx = ImplQueryContext::new(&overlay, &mounts);
    let caps = CapabilityEnv::new();
    let mut ptc = NoPtcOracle;

    let mut check = |pt: &mut PerThread<'_>, subj: TermId, tr: DeclId| {
        let mut budget = Budget::default();
        let goal = TraitGoal::new(
            TypeRef::from_closed(subj),
            tr,
            SmallVec::new(),
            QueryPhase::Runtime,
        );
        discharge_trait_goal::<NoExec>(pt, None, &qctx, &caps, &goal, &mut ptc, &mut budget)
    };

    // 1. Captureless closure satisfies both `Send` and `Sync`.
    assert!(matches!(
        check(&mut pt, clos_empty, trait_send),
        CapabilityOutcome::Satisfied(CapabilityWitness::ClosureStructural { .. })
    ));
    assert!(matches!(
        check(&mut pt, clos_empty, trait_sync),
        CapabilityOutcome::Satisfied(CapabilityWitness::ClosureStructural { .. })
    ));

    // 2. Closure capturing `i32` satisfies both `Send` and `Sync`.
    assert!(matches!(
        check(&mut pt, clos_send_and_sync, trait_send),
        CapabilityOutcome::Satisfied(CapabilityWitness::ClosureStructural { .. })
    ));
    assert!(matches!(
        check(&mut pt, clos_send_and_sync, trait_sync),
        CapabilityOutcome::Satisfied(CapabilityWitness::ClosureStructural { .. })
    ));

    // 3. Closure capturing `FileHandle` (Send, !Sync) satisfies `Send` and is REJECTED for `Sync`.
    assert!(matches!(
        check(&mut pt, clos_send_only, trait_send),
        CapabilityOutcome::Satisfied(CapabilityWitness::ClosureStructural { .. })
    ));
    assert_eq!(
        check(&mut pt, clos_send_only, trait_sync),
        CapabilityOutcome::Unsatisfied
    );

    // 4. Closures capturing `*i32` or `RcBox` are REJECTED for `Send`.
    assert_eq!(
        check(&mut pt, clos_capturing_ptr, trait_send),
        CapabilityOutcome::Unsatisfied
    );
    assert_eq!(
        check(&mut pt, clos_capturing_rc, trait_send),
        CapabilityOutcome::Unsatisfied
    );

    // 5. Nested closures propagate recursively.
    assert!(matches!(
        check(&mut pt, nested_good, trait_send),
        CapabilityOutcome::Satisfied(CapabilityWitness::ClosureStructural { .. })
    ));
    assert_eq!(
        check(&mut pt, nested_bad, trait_send),
        CapabilityOutcome::Unsatisfied
    );

    // 6. Concrete `ContextualClosure` propagates cleanly; open `Rigid` closure context does NOT.
    assert!(matches!(
        check(&mut pt, ctx_clos_good, trait_send),
        CapabilityOutcome::Satisfied(CapabilityWitness::ClosureStructural { .. })
    ));
    assert_eq!(
        check(&mut pt, ctx_clos_bad, trait_send),
        CapabilityOutcome::Unsatisfied
    );
    assert_eq!(
        check(&mut pt, ctx_clos_open, trait_send),
        CapabilityOutcome::Unsatisfied
    );

    // 7. User-defined `my_app.Send` does NOT receive automatic closure propagation!
    assert_eq!(
        check(&mut pt, clos_send_and_sync, user_send),
        CapabilityOutcome::Unsatisfied
    );
}

// ── Issue 0064: Multi-Parameter Trait Coherence & Precision over Full Head ──

#[test]
fn multiparam_trait_precision_accepts_specialization_and_rejects_equal_depth_overlap() {
    let fcu = Fcu::new(1);
    let (pkg, root_mod) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;

    let trait_convert = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Convert",
    );
    let struct_box = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Box",
    );

    let bound_0 = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let bound_1 = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 1,
            sort: Sort::Type,
        },
    );
    let box_t = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_box,
            args: &[bound_0],
        },
    );
    let box_i32 = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: struct_box,
            args: &[TermId::I32],
        },
    );

    let mut budget = Budget::default();

    // Direct precision invariants for `compute_impl_head_precision`:
    // Zero-arg trait matches `compute_structural_precision`.
    assert_eq!(
        compute_impl_head_precision(pool, TermId::I32, &[], &mut budget).unwrap(),
        1
    );
    assert_eq!(
        compute_impl_head_precision(pool, bound_0, &[], &mut budget).unwrap(),
        0
    );
    // 1-arg trait: `(subject, trait_arg)` forms a root relation node.
    assert_eq!(
        compute_impl_head_precision(pool, TermId::I32, &[bound_0], &mut budget).unwrap(),
        1
    );
    assert_eq!(
        compute_impl_head_precision(pool, TermId::I32, &[TermId::I32], &mut budget).unwrap(),
        2
    );
    assert_eq!(
        compute_impl_head_precision(pool, bound_0, &[TermId::I32], &mut budget).unwrap(),
        1
    );
    assert_eq!(
        compute_impl_head_precision(pool, bound_0, &[bound_0], &mut budget).unwrap(),
        1
    );
    assert_eq!(
        compute_impl_head_precision(pool, bound_0, &[bound_1], &mut budget).unwrap(),
        1
    );
    assert_eq!(
        compute_impl_head_precision(pool, TermId::I32, &[box_t], &mut budget).unwrap(),
        2
    );
    assert_eq!(
        compute_impl_head_precision(pool, TermId::I32, &[box_i32], &mut budget).unwrap(),
        3
    );

    // Repro 1 (Issue 0064):
    //   impl Convert<T> for i32 where T: Type   -> full head (i32, T), prec 1
    //   impl Convert<i32> for i32               -> full head (i32, i32), prec 2
    // MUST be accepted as OrderedSpecialization (previously falsely rejected!).
    let impl_i32_to_t = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_convert_i32_t",
    );
    fcu.decls.impls.publish(
        impl_i32_to_t.0,
        ImplHeaderData {
            trait_decl: trait_convert,
            subject: TermId::I32,
            type_params: encode_param_decls(pool, tid, &[ParamDecl::ty()]),
            clauses: encode_clauses(pool, tid, &[ClauseItem::TraitArg(bound_0)]),
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );

    let impl_i32_to_i32 = add_decl(
        &fcu,
        pkg,
        root_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_convert_i32_i32",
    );
    fcu.decls.impls.publish(
        impl_i32_to_i32.0,
        ImplHeaderData {
            trait_decl: trait_convert,
            subject: TermId::I32,
            type_params: ExtraSlice::EMPTY,
            clauses: encode_clauses(pool, tid, &[ClauseItem::TraitArg(TermId::I32)]),
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );

    let mut no_ptc = NoPtcOracle;
    let spec_coh = check_bucket_coherence(
        &fcu,
        tid,
        &[impl_i32_to_t, impl_i32_to_i32],
        &mut no_ptc,
        &mut budget,
    );
    assert!(
        spec_coh.is_coherent(),
        "Convert<i32> for i32 must legally specialize Convert<T> for i32; conflicts: {:?}",
        spec_coh.conflicts
    );
    assert!(matches!(
        spec_coh.assessments.as_slice(),
        [(
            _,
            _,
            PairAssessment::OrderedSpecialization {
                more_specific,
                less_specific,
                high_precision: 2,
                low_precision: 1,
            }
        )] if *more_specific == impl_i32_to_i32 && *less_specific == impl_i32_to_t
    ));

    // Selection on `(i32, Convert<i32>)` MUST pick `impl_i32_to_i32`,
    // `(i32, Convert<u64>)` MUST pick `impl_i32_to_t`,
    // and `(i32, Convert<?M>)` MUST stay `Pending`!
    fcu.impl_index.publish_bucket(
        trait_convert,
        type_head_key_of_term(pool, TermId::I32),
        vec![impl_i32_to_t, impl_i32_to_i32],
    );
    fcu.impl_index.freeze();

    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let mut pt = PerThread::new(&fcu, tid);
    let overlay = LocalImplOverlay::new();
    let mounts = MountedNamedImpls::new();
    let qctx = ImplQueryContext::new(&overlay, &mounts);
    let caps = CapabilityEnv::new();

    let q_i32 = arena.frozen(TypeRef::from_closed(TermId::I32));
    let q_u64 = arena.frozen(TypeRef::from_closed(TermId::U64));
    match select_impl(
        &mut pt,
        &mut arena,
        &qctx,
        &caps,
        trait_convert,
        q_i32,
        &[q_i32],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        ImplSelection::Selected(sel) => {
            assert_eq!(sel.impl_decl, impl_i32_to_i32);
            assert_eq!(sel.precision, 2);
        }
        other => panic!("expected impl_i32_to_i32 selected, got {other:?}"),
    }

    match select_impl(
        &mut pt,
        &mut arena,
        &qctx,
        &caps,
        trait_convert,
        q_i32,
        &[q_u64],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        ImplSelection::Selected(sel) => {
            assert_eq!(sel.impl_decl, impl_i32_to_t);
            assert_eq!(sel.precision, 1);
        }
        other => panic!("expected impl_i32_to_t selected, got {other:?}"),
    }

    let meta_arg = arena.fresh_meta(Sort::Type, false);
    let q_meta = arena.meta_term(meta_arg);
    match select_impl(
        &mut pt,
        &mut arena,
        &qctx,
        &caps,
        trait_convert,
        q_i32,
        &[q_meta],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        ImplSelection::Pending { blocked_on, .. } => {
            assert!(blocked_on.contains(&meta_arg));
        }
        other => panic!(
            "expected Pending when higher-precision trait-arg impl is unresolved, got {other:?}"
        ),
    }

    // Repro 2 (Issue 0064):
    //   impl Convert<i32> for T where T: Type   -> full head (T, i32), prec 1
    //   impl Convert<U> for i32 where U: Type   -> full head (i32, U), prec 1
    // MUST be rejected by coherence with COHERENCE_OVERLAP at precision 1,
    // AND selection on `(i32, Convert<i32>)` MUST return Ambiguous!
    let fcu2 = Fcu::new(1);
    let (pkg2, mod2) = add_pkg(&fcu2, "app", PackageFlags::IS_PRIMARY);
    let pool2 = &fcu2.pool;
    let trait_conv2 = add_decl(
        &fcu2,
        pkg2,
        mod2,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Convert",
    );
    let b0_2 = pool2.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );

    let impl_t_to_i32 = add_decl(
        &fcu2,
        pkg2,
        mod2,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_convert_t_i32",
    );
    fcu2.decls.impls.publish(
        impl_t_to_i32.0,
        ImplHeaderData {
            trait_decl: trait_conv2,
            subject: b0_2,
            type_params: encode_param_decls(pool2, tid, &[ParamDecl::ty()]),
            clauses: encode_clauses(pool2, tid, &[ClauseItem::TraitArg(TermId::I32)]),
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );

    let impl_i32_to_u = add_decl(
        &fcu2,
        pkg2,
        mod2,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_convert_i32_u",
    );
    fcu2.decls.impls.publish(
        impl_i32_to_u.0,
        ImplHeaderData {
            trait_decl: trait_conv2,
            subject: TermId::I32,
            type_params: encode_param_decls(pool2, tid, &[ParamDecl::ty()]),
            clauses: encode_clauses(pool2, tid, &[ClauseItem::TraitArg(b0_2)]),
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );

    let overlap_coh = check_bucket_coherence(
        &fcu2,
        tid,
        &[impl_t_to_i32, impl_i32_to_u],
        &mut no_ptc,
        &mut budget,
    );
    assert!(
        !overlap_coh.is_coherent(),
        "Convert<i32> for T and Convert<U> for i32 have equal full-head precision 1 and MUST fail coherence!"
    );
    assert!(matches!(
        overlap_coh.conflicts.as_slice(),
        [CoherenceConflict::Overlap {
            code: COHERENCE_OVERLAP_CODE,
            precision: 1,
            ..
        }]
    ));

    fcu2.impl_index
        .publish_blankets(trait_conv2, vec![impl_t_to_i32]);
    fcu2.impl_index.publish_bucket(
        trait_conv2,
        type_head_key_of_term(pool2, TermId::I32),
        vec![impl_i32_to_u],
    );
    fcu2.impl_index.freeze();

    let bump2 = BumpArena::new();
    let mut arena2 = InferenceArena::new(&bump2);
    let mut pt2 = PerThread::new(&fcu2, tid);
    let q_i32_2 = arena2.frozen(TypeRef::from_closed(TermId::I32));
    match select_impl(
        &mut pt2,
        &mut arena2,
        &qctx,
        &caps,
        trait_conv2,
        q_i32_2,
        &[q_i32_2],
        QueryPhase::Runtime,
        &mut no_ptc,
        &mut budget,
    ) {
        ImplSelection::Ambiguous {
            code,
            precision: 1,
            candidates,
            ..
        } => {
            assert_eq!(code, COHERENCE_OVERLAP_CODE);
            assert_eq!(candidates.len(), 2);
        }
        other => panic!("expected Ambiguous COHERENCE_OVERLAP at precision 1, got {other:?}"),
    }
}

#[test]
fn shared_premises_use_one_proof_per_goal_and_never_cache_exhaustion() {
    let fcu = Fcu::new(1);
    let (pkg, module) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;
    let leaf = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Leaf",
    );
    let subject = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: leaf,
            args: &[],
        },
    );
    let mut prev = Vec::new();
    for depth in 0..=24 {
        let mut next = Vec::new();
        for side in ["Left", "Right"] {
            let name = format!("{side}{depth}");
            let iface = add_decl(
                &fcu,
                pkg,
                module,
                DeclKind::Trait,
                DeclFlags::empty(),
                &name,
            );
            let imp = add_decl(
                &fcu,
                pkg,
                module,
                DeclKind::Impl,
                DeclFlags::empty(),
                &format!("impl_{name}"),
            );
            fcu.decls.impls.publish(
                imp.0,
                ImplHeaderData {
                    trait_decl: iface,
                    subject,
                    type_params: ExtraSlice::EMPTY,
                    clauses: encode_clauses(pool, tid, &prev),
                    phase: ImplPhase::Runtime,
                    named_impl: OptSymId::NONE,
                    assoc_recipes: ExtraSlice::EMPTY,
                    methods: ExtraSlice::EMPTY,
                },
            );
            fcu.impl_index
                .publish_bucket(iface, TypeHeadKey::nominal(leaf), vec![imp]);
            next.push(ClauseItem::TraitBound {
                subject,
                trait_id: iface,
                trait_args: SmallVec::new(),
            });
        }
        prev = next;
    }
    fcu.impl_index.freeze();
    let mut pt = fcu.per_thread(tid);
    let overlay = LocalImplOverlay::new();
    let named = MountedNamedImpls::new();
    let ctx = ImplQueryContext::new(&overlay, &named);
    let caps = CapabilityEnv::new();
    let mut solve = |steps| {
        discharge_clauses::<fcu_tyres::impl_select::NoExec>(
            &mut pt,
            None,
            &ctx,
            &caps,
            &prev,
            &[],
            QueryPhase::Runtime,
            &[],
            &mut NoPtcOracle,
            &mut Budget::new(steps, 64),
        )
    };
    assert_eq!(solve(8), Err(CapabilityOutcome::BudgetExhausted));
    let proofs = solve(512).unwrap();
    let children = |w: &CapabilityWitness| match w {
        CapabilityWitness::Impl { sub_witnesses, .. } => sub_witnesses.clone(),
        _ => panic!("expected a selected impl"),
    };
    let mut left = children(&proofs[0]);
    let mut right = children(&proofs[1]);
    for _ in 0..24 {
        for i in 0..2 {
            assert!(std::sync::Arc::ptr_eq(
                &children(&left[i]),
                &children(&right[i])
            ));
        }
        right = children(&left[1]);
        left = children(&left[0]);
    }
    assert!(left.is_empty() && right.is_empty());
    assert_eq!(solve(8), Err(CapabilityOutcome::BudgetExhausted));
}

#[test]
fn diamond_exact_expansion_and_edge_counts_for_depth_n() {
    for depth in [1usize, 4, 8, 24] {
        let fcu = Fcu::new(1);
        let (pkg, module) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
        let tid = ThreadId::MAIN;
        let pool = &fcu.pool;
        let leaf = add_decl(
            &fcu,
            pkg,
            module,
            DeclKind::Struct,
            DeclFlags::empty(),
            "Leaf",
        );
        let subject = pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: leaf,
                args: &[],
            },
        );
        let mut prev = Vec::new();
        let mut top_left = DeclId(0);
        for level in 0..=depth {
            let mut next = Vec::new();
            for side in ["Left", "Right"] {
                if level == depth && side == "Right" {
                    break;
                }
                let name = format!("{side}{level}");
                let iface = add_decl(
                    &fcu,
                    pkg,
                    module,
                    DeclKind::Trait,
                    DeclFlags::empty(),
                    &name,
                );
                if level == depth && side == "Left" {
                    top_left = iface;
                }
                let imp = add_decl(
                    &fcu,
                    pkg,
                    module,
                    DeclKind::Impl,
                    DeclFlags::empty(),
                    &format!("impl_{name}"),
                );
                fcu.decls.impls.publish(
                    imp.0,
                    ImplHeaderData {
                        trait_decl: iface,
                        subject,
                        type_params: ExtraSlice::EMPTY,
                        clauses: encode_clauses(pool, tid, &prev),
                        phase: ImplPhase::Runtime,
                        named_impl: OptSymId::NONE,
                        assoc_recipes: ExtraSlice::EMPTY,
                        methods: ExtraSlice::EMPTY,
                    },
                );
                fcu.impl_index
                    .publish_bucket(iface, TypeHeadKey::nominal(leaf), vec![imp]);
                next.push(ClauseItem::TraitBound {
                    subject,
                    trait_id: iface,
                    trait_args: SmallVec::new(),
                });
            }
            prev = next;
        }
        fcu.impl_index.freeze();
        let mut pt = fcu.per_thread(tid);
        let overlay = LocalImplOverlay::new();
        let named = MountedNamedImpls::new();
        let ctx = ImplQueryContext::new(&overlay, &named);
        let caps = CapabilityEnv::new();
        let goal = TraitGoal::new(
            TypeRef::from_closed(subject),
            top_left,
            SmallVec::new(),
            QueryPhase::Runtime,
        );
        let (outcome, stats) = discharge_trait_goal_with_stats::<fcu_tyres::impl_select::NoExec>(
            &mut pt,
            None,
            &ctx,
            &caps,
            &goal,
            &mut NoPtcOracle,
            &mut Budget::new(1024, 64),
        );
        assert!(
            matches!(outcome, CapabilityOutcome::Satisfied(_)),
            "depth {depth}: got {outcome:?}"
        );
        assert_eq!(
            stats.unique_expansions,
            2 * depth + 1,
            "depth {depth}: expected 2n+1 unique expansions"
        );
        assert_eq!(
            stats.dependency_edges,
            4 * depth - 2,
            "depth {depth}: expected 4n-2 dependency edges"
        );
        assert_eq!(stats.scc_fixpoint_rounds, 0);
    }
}

#[test]
fn positive_recursion_with_exit_succeeds_in_both_rule_orders() {
    // Models the SLG counterexample:
    //   Q <- A & B (and Q <- B & A)
    //   A <- B (blanket prec 0), A <- C (specific prec 1) — tested in BOTH candidate orders!
    //   B <- A
    //   C (fact)
    for (q_b_first, a_c_first) in [(false, false), (false, true), (true, false), (true, true)] {
        let fcu = Fcu::new(1);
        let (pkg, module) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
        let tid = ThreadId::MAIN;
        let pool = &fcu.pool;
        let leaf = add_decl(
            &fcu,
            pkg,
            module,
            DeclKind::Struct,
            DeclFlags::empty(),
            "Leaf",
        );
        let subject = pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: leaf,
                args: &[],
            },
        );
        let bound_t = pool.intern_term(
            tid,
            &TermKey::Bound {
                depth: 0,
                index: 0,
                sort: Sort::Type,
            },
        );

        let tr_q = add_decl(&fcu, pkg, module, DeclKind::Trait, DeclFlags::empty(), "Q");
        let tr_a = add_decl(&fcu, pkg, module, DeclKind::Trait, DeclFlags::empty(), "A");
        let tr_b = add_decl(&fcu, pkg, module, DeclKind::Trait, DeclFlags::empty(), "B");
        let tr_c = add_decl(&fcu, pkg, module, DeclKind::Trait, DeclFlags::empty(), "C");

        let imp_c = add_decl(
            &fcu,
            pkg,
            module,
            DeclKind::Impl,
            DeclFlags::empty(),
            "impl_C",
        );
        fcu.decls.impls.publish(
            imp_c.0,
            ImplHeaderData {
                trait_decl: tr_c,
                subject,
                type_params: ExtraSlice::EMPTY,
                clauses: ExtraSlice::EMPTY,
                phase: ImplPhase::Runtime,
                named_impl: OptSymId::NONE,
                assoc_recipes: ExtraSlice::EMPTY,
                methods: ExtraSlice::EMPTY,
            },
        );
        fcu.impl_index
            .publish_bucket(tr_c, TypeHeadKey::nominal(leaf), vec![imp_c]);

        // B <- A
        let imp_b = add_decl(
            &fcu,
            pkg,
            module,
            DeclKind::Impl,
            DeclFlags::empty(),
            "impl_B",
        );
        fcu.decls.impls.publish(
            imp_b.0,
            ImplHeaderData {
                trait_decl: tr_b,
                subject,
                type_params: ExtraSlice::EMPTY,
                clauses: encode_clauses(
                    pool,
                    tid,
                    &[ClauseItem::TraitBound {
                        subject,
                        trait_id: tr_a,
                        trait_args: SmallVec::new(),
                    }],
                ),
                phase: ImplPhase::Runtime,
                named_impl: OptSymId::NONE,
                assoc_recipes: ExtraSlice::EMPTY,
                methods: ExtraSlice::EMPTY,
            },
        );
        fcu.impl_index
            .publish_bucket(tr_b, TypeHeadKey::nominal(leaf), vec![imp_b]);

        // A <- B (prec 0 blanket) and A <- C (prec 1 specific)
        let imp_a_from_b = add_decl(
            &fcu,
            pkg,
            module,
            DeclKind::Impl,
            DeclFlags::empty(),
            "impl_A_B",
        );
        fcu.decls.impls.publish(
            imp_a_from_b.0,
            ImplHeaderData {
                trait_decl: tr_a,
                subject: bound_t,
                type_params: encode_param_decls(pool, tid, &[ParamDecl::ty()]),
                clauses: encode_clauses(
                    pool,
                    tid,
                    &[ClauseItem::TraitBound {
                        subject: bound_t,
                        trait_id: tr_b,
                        trait_args: SmallVec::new(),
                    }],
                ),
                phase: ImplPhase::Runtime,
                named_impl: OptSymId::NONE,
                assoc_recipes: ExtraSlice::EMPTY,
                methods: ExtraSlice::EMPTY,
            },
        );
        let imp_a_from_c = add_decl(
            &fcu,
            pkg,
            module,
            DeclKind::Impl,
            DeclFlags::empty(),
            "impl_A_C",
        );
        fcu.decls.impls.publish(
            imp_a_from_c.0,
            ImplHeaderData {
                trait_decl: tr_a,
                subject,
                type_params: ExtraSlice::EMPTY,
                clauses: encode_clauses(
                    pool,
                    tid,
                    &[ClauseItem::TraitBound {
                        subject,
                        trait_id: tr_c,
                        trait_args: SmallVec::new(),
                    }],
                ),
                phase: ImplPhase::Runtime,
                named_impl: OptSymId::NONE,
                assoc_recipes: ExtraSlice::EMPTY,
                methods: ExtraSlice::EMPTY,
            },
        );
        // Put both in the exact bucket in the requested order to exercise SCC wakeups!
        let a_bucket = if a_c_first {
            vec![imp_a_from_c, imp_a_from_b]
        } else {
            vec![imp_a_from_b, imp_a_from_c]
        };
        fcu.impl_index
            .publish_bucket(tr_a, TypeHeadKey::nominal(leaf), a_bucket);

        // Q <- A & B (or B & A)
        let q_clauses = if q_b_first {
            vec![
                ClauseItem::TraitBound {
                    subject,
                    trait_id: tr_b,
                    trait_args: SmallVec::new(),
                },
                ClauseItem::TraitBound {
                    subject,
                    trait_id: tr_a,
                    trait_args: SmallVec::new(),
                },
            ]
        } else {
            vec![
                ClauseItem::TraitBound {
                    subject,
                    trait_id: tr_a,
                    trait_args: SmallVec::new(),
                },
                ClauseItem::TraitBound {
                    subject,
                    trait_id: tr_b,
                    trait_args: SmallVec::new(),
                },
            ]
        };
        let imp_q = add_decl(
            &fcu,
            pkg,
            module,
            DeclKind::Impl,
            DeclFlags::empty(),
            "impl_Q",
        );
        fcu.decls.impls.publish(
            imp_q.0,
            ImplHeaderData {
                trait_decl: tr_q,
                subject,
                type_params: ExtraSlice::EMPTY,
                clauses: encode_clauses(pool, tid, &q_clauses),
                phase: ImplPhase::Runtime,
                named_impl: OptSymId::NONE,
                assoc_recipes: ExtraSlice::EMPTY,
                methods: ExtraSlice::EMPTY,
            },
        );
        fcu.impl_index
            .publish_bucket(tr_q, TypeHeadKey::nominal(leaf), vec![imp_q]);
        fcu.impl_index.freeze();

        let mut pt = fcu.per_thread(tid);
        let overlay = LocalImplOverlay::new();
        let named = MountedNamedImpls::new();
        let ctx = ImplQueryContext::new(&overlay, &named);
        let caps = CapabilityEnv::new();
        let goal = TraitGoal::new(
            TypeRef::from_closed(subject),
            tr_q,
            SmallVec::new(),
            QueryPhase::Runtime,
        );
        let (outcome, stats) = discharge_trait_goal_with_stats::<fcu_tyres::impl_select::NoExec>(
            &mut pt,
            None,
            &ctx,
            &caps,
            &goal,
            &mut NoPtcOracle,
            &mut Budget::new(512, 64),
        );
        assert!(
            matches!(outcome, CapabilityOutcome::Satisfied(_)),
            "order (q_b_first={q_b_first}, a_c_first={a_c_first}) failed: {outcome:?}"
        );
        if !q_b_first && !a_c_first {
            assert!(
                stats.scc_fixpoint_rounds >= 1,
                "expected SCC fixpoint wakeup when B failed provisionally before A's exit C"
            );
        }
    }
}

#[test]
fn pure_cycle_without_exit_and_higher_specificity_cycle_never_self_prove_or_fallback() {
    let fcu = Fcu::new(1);
    let (pkg, module) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;
    let leaf = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Leaf",
    );
    let subject = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: leaf,
            args: &[],
        },
    );
    let bound_t = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );

    // Pure cycle: P1 <- P2, P2 <- P1
    let tr_p1 = add_decl(&fcu, pkg, module, DeclKind::Trait, DeclFlags::empty(), "P1");
    let tr_p2 = add_decl(&fcu, pkg, module, DeclKind::Trait, DeclFlags::empty(), "P2");
    let imp_p1 = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_P1",
    );
    let imp_p2 = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_P2",
    );
    fcu.decls.impls.publish(
        imp_p1.0,
        ImplHeaderData {
            trait_decl: tr_p1,
            subject,
            type_params: ExtraSlice::EMPTY,
            clauses: encode_clauses(
                pool,
                tid,
                &[ClauseItem::TraitBound {
                    subject,
                    trait_id: tr_p2,
                    trait_args: SmallVec::new(),
                }],
            ),
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.decls.impls.publish(
        imp_p2.0,
        ImplHeaderData {
            trait_decl: tr_p2,
            subject,
            type_params: ExtraSlice::EMPTY,
            clauses: encode_clauses(
                pool,
                tid,
                &[ClauseItem::TraitBound {
                    subject,
                    trait_id: tr_p1,
                    trait_args: SmallVec::new(),
                }],
            ),
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index
        .publish_bucket(tr_p1, TypeHeadKey::nominal(leaf), vec![imp_p1]);
    fcu.impl_index
        .publish_bucket(tr_p2, TypeHeadKey::nominal(leaf), vec![imp_p2]);

    // Higher-specificity cycle blocking lower-specificity blanket:
    //   impl S for Leaf where Leaf :- P1   (prec 1 -> Cycle!)
    //   impl S for T                       (prec 0 blanket)
    let tr_s = add_decl(&fcu, pkg, module, DeclKind::Trait, DeclFlags::empty(), "S");
    let imp_s_spec = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_S_spec",
    );
    let imp_s_blanket = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_S_blanket",
    );
    fcu.decls.impls.publish(
        imp_s_spec.0,
        ImplHeaderData {
            trait_decl: tr_s,
            subject,
            type_params: ExtraSlice::EMPTY,
            clauses: encode_clauses(
                pool,
                tid,
                &[ClauseItem::TraitBound {
                    subject,
                    trait_id: tr_p1,
                    trait_args: SmallVec::new(),
                }],
            ),
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.decls.impls.publish(
        imp_s_blanket.0,
        ImplHeaderData {
            trait_decl: tr_s,
            subject: bound_t,
            type_params: encode_param_decls(pool, tid, &[ParamDecl::ty()]),
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index
        .publish_bucket(tr_s, TypeHeadKey::nominal(leaf), vec![imp_s_spec]);
    fcu.impl_index.publish_blankets(tr_s, vec![imp_s_blanket]);
    fcu.impl_index.freeze();

    let mut pt = fcu.per_thread(tid);
    let overlay = LocalImplOverlay::new();
    let named = MountedNamedImpls::new();
    let ctx = ImplQueryContext::new(&overlay, &named);
    let caps = CapabilityEnv::new();

    let g_pure = TraitGoal::new(
        TypeRef::from_closed(subject),
        tr_p1,
        SmallVec::new(),
        QueryPhase::Runtime,
    );
    assert_eq!(
        discharge_trait_goal::<fcu_tyres::impl_select::NoExec>(
            &mut pt,
            None,
            &ctx,
            &caps,
            &g_pure,
            &mut NoPtcOracle,
            &mut Budget::new(256, 64),
        ),
        CapabilityOutcome::Cycle
    );

    let g_spec = TraitGoal::new(
        TypeRef::from_closed(subject),
        tr_s,
        SmallVec::new(),
        QueryPhase::Runtime,
    );
    assert_eq!(
        discharge_trait_goal::<fcu_tyres::impl_select::NoExec>(
            &mut pt,
            None,
            &ctx,
            &caps,
            &g_spec,
            &mut NoPtcOracle,
            &mut Budget::new(256, 64),
        ),
        CapabilityOutcome::Cycle
    );
}

#[test]
fn canonical_open_goal_cache_replays_pending_respects_budget_and_revalidates_world() {
    let fcu = Fcu::new(1);
    let (pkg, module) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;

    let sample = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Sample",
    );
    let tr = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Trait,
        DeclFlags::empty(),
        "Describe",
    );
    let bound_t = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let sample_t = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: sample,
            args: &[bound_t],
        },
    );
    let sample_i32 = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: sample,
            args: &[TermId::I32],
        },
    );
    let imp_gen = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_gen",
    );
    let imp_i32 = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_i32",
    );
    let imp_local = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_local",
    );
    fcu.decls.impls.publish(
        imp_gen.0,
        ImplHeaderData {
            trait_decl: tr,
            subject: sample_t,
            type_params: encode_param_decls(pool, tid, &[ParamDecl::ty()]),
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.decls.impls.publish(
        imp_i32.0,
        ImplHeaderData {
            trait_decl: tr,
            subject: sample_i32,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.decls.impls.publish(
        imp_local.0,
        ImplHeaderData {
            trait_decl: tr,
            subject: sample_i32,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index
        .publish_bucket(tr, TypeHeadKey::nominal(sample), vec![imp_gen, imp_i32]);
    fcu.impl_index.freeze();

    let mut pt = fcu.per_thread(tid);
    let mut overlay = LocalImplOverlay::new();
    let named = MountedNamedImpls::new();
    let caps = CapabilityEnv::new();
    let mut cache = ValidatedSelectionCache::new();

    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let m0 = arena.fresh_meta(Sort::Type, false);
    let m1 = arena.fresh_meta(Sort::Type, false);
    let m0_term = arena.meta_term(m0);
    let m1_term = arena.meta_term(m1);
    let q0 = arena.instantiate(sample_t, RuntimeEnvId::EMPTY, &[m0_term]);
    let q1 = arena.instantiate(sample_t, RuntimeEnvId::EMPTY, &[m1_term]);

    // 1. First open query: misses cache, higher-specificity Sample<i32> blocks Sample<T> -> Pending([m0])!
    let ctx = ImplQueryContext::new(&overlay, &named);
    let sel0 = cache.select::<fcu_tyres::impl_select::NoExec>(
        &mut pt,
        None,
        &mut arena,
        &ctx,
        &caps,
        tr,
        q0,
        &[],
        QueryPhase::Runtime,
        &mut NoPtcOracle,
        &mut Budget::new(256, 64),
    );
    assert_eq!(
        sel0,
        ImplSelection::Pending {
            trait_id: tr,
            blocked_on: SmallVec::from_elem(m0, 1),
        }
    );
    assert_eq!(cache.misses, 1);
    assert_eq!(cache.hits, 0);

    // 2. Second alpha-equivalent open query Sample<?m1> hits the SAME canonical entry and
    //    replays `blocked_on` back to `m1`!
    let sel1 = cache.select::<fcu_tyres::impl_select::NoExec>(
        &mut pt,
        None,
        &mut arena,
        &ctx,
        &caps,
        tr,
        q1,
        &[],
        QueryPhase::Runtime,
        &mut NoPtcOracle,
        &mut Budget::new(256, 64),
    );
    assert_eq!(
        sel1,
        ImplSelection::Pending {
            trait_id: tr,
            blocked_on: SmallVec::from_elem(m1, 1),
        }
    );
    assert_eq!(cache.hits, 1);

    // 3. Warm cache with insufficient budget STILL returns BudgetExhausted!
    let sel_tight = cache.select::<fcu_tyres::impl_select::NoExec>(
        &mut pt,
        None,
        &mut arena,
        &ctx,
        &caps,
        tr,
        q1,
        &[],
        QueryPhase::Runtime,
        &mut NoPtcOracle,
        &mut Budget::new(1, 64),
    );
    assert_eq!(sel_tight, ImplSelection::BudgetExhausted);

    // 4. Adding a local impl in overlay changes ResolutionWorldStamp -> triggers revalidation!
    let concrete_i32 = arena.frozen(TypeRef::from_closed(sample_i32));
    let sel_before = cache.select::<fcu_tyres::impl_select::NoExec>(
        &mut pt,
        None,
        &mut arena,
        &ctx,
        &caps,
        tr,
        concrete_i32,
        &[],
        QueryPhase::Runtime,
        &mut NoPtcOracle,
        &mut Budget::new(256, 64),
    );
    assert!(matches!(sel_before, ImplSelection::Selected(s) if s.impl_decl == imp_i32));
    let misses_before = cache.misses;

    overlay.push(tr, TypeHeadKey::nominal(sample), imp_local);
    let ctx_with_local = ImplQueryContext::new(&overlay, &named);
    let sel_after = cache.select::<fcu_tyres::impl_select::NoExec>(
        &mut pt,
        None,
        &mut arena,
        &ctx_with_local,
        &caps,
        tr,
        concrete_i32,
        &[],
        QueryPhase::Runtime,
        &mut NoPtcOracle,
        &mut Budget::new(256, 64),
    );
    assert!(matches!(sel_after, ImplSelection::Ambiguous { .. }));
    assert_eq!(cache.misses, misses_before + 1);
}

#[test]
fn same_core_different_runtime_env_never_collides_in_goal_or_cache() {
    let fcu = Fcu::new(1);
    let (pkg, module) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;

    let buf = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Buf",
    );
    let tr = add_decl(
        &fcu,
        pkg,
        module,
        DeclKind::Trait,
        DeclFlags::empty(),
        "PoolAware",
    );
    let hole0 = pool.intern_term(
        tid,
        &TermKey::Hole {
            index: 0,
            sort: Sort::Runtime,
        },
    );
    let core = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: buf,
            args: &[hole0],
        },
    );
    let env_a = pool.intern_env(tid, &[RuntimeAtom::local(0, 0)]);
    let env_b = pool.intern_env(tid, &[RuntimeAtom::local(0, 1)]);
    assert_ne!(env_a, env_b);
    let ty_a = TypeRef::new(core, env_a);
    let ty_b = TypeRef::new(core, env_b);

    fcu.impl_index.freeze();
    let mut pt = fcu.per_thread(tid);
    let overlay = LocalImplOverlay::new();
    let named = MountedNamedImpls::new();
    let ctx = ImplQueryContext::new(&overlay, &named);

    // Only `ty_a` (env_a) is assumed in `caps`; `ty_b` (same core, env_b) MUST NOT match!
    let mut caps = CapabilityEnv::new();
    caps.push(TraitGoal::new(
        ty_a,
        tr,
        SmallVec::new(),
        QueryPhase::Runtime,
    ));

    let g_a = TraitGoal::new(ty_a, tr, SmallVec::new(), QueryPhase::Runtime);
    let g_b = TraitGoal::new(ty_b, tr, SmallVec::new(), QueryPhase::Runtime);
    assert!(matches!(
        discharge_trait_goal::<fcu_tyres::impl_select::NoExec>(
            &mut pt,
            None,
            &ctx,
            &caps,
            &g_a,
            &mut NoPtcOracle,
            &mut Budget::new(256, 64),
        ),
        CapabilityOutcome::Satisfied(CapabilityWitness::Given { .. })
    ));
    assert_eq!(
        discharge_trait_goal::<fcu_tyres::impl_select::NoExec>(
            &mut pt,
            None,
            &ctx,
            &caps,
            &g_b,
            &mut NoPtcOracle,
            &mut Budget::new(256, 64),
        ),
        CapabilityOutcome::Unsatisfied
    );

    // Also verify `ValidatedSelectionCache` keeps `ty_a` and `ty_b` distinct.
    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let mut cache = ValidatedSelectionCache::new();
    let inf_a = arena.frozen(ty_a);
    let inf_b = arena.frozen(ty_b);
    let _ = cache.select::<fcu_tyres::impl_select::NoExec>(
        &mut pt,
        None,
        &mut arena,
        &ctx,
        &caps,
        tr,
        inf_a,
        &[],
        QueryPhase::Runtime,
        &mut NoPtcOracle,
        &mut Budget::new(256, 64),
    );
    let _ = cache.select::<fcu_tyres::impl_select::NoExec>(
        &mut pt,
        None,
        &mut arena,
        &ctx,
        &caps,
        tr,
        inf_b,
        &[],
        QueryPhase::Runtime,
        &mut NoPtcOracle,
        &mut Budget::new(256, 64),
    );
    assert_eq!(cache.misses, 2);
    assert_eq!(cache.hits, 0);
}

#[test]
fn open_world_negative_bound_and_stratified_negation() {
    let fcu = Fcu::new(1);
    let (app_pkg, app_mod) = add_pkg(&fcu, "app", PackageFlags::IS_PRIMARY);
    let (foreign_pkg, foreign_mod) = add_pkg(&fcu, "foreign", PackageFlags::empty());
    let tid = ThreadId::MAIN;
    let pool = &fcu.pool;

    let local_ty = add_decl(
        &fcu,
        app_pkg,
        app_mod,
        DeclKind::Struct,
        DeclFlags::empty(),
        "LocalTy",
    );
    let wrap_ty = add_decl(
        &fcu,
        app_pkg,
        app_mod,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Wrap",
    );
    let local_tr = add_decl(
        &fcu,
        app_pkg,
        app_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "LocalTr",
    );
    let foreign_tr = add_decl(
        &fcu,
        foreign_pkg,
        foreign_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "ForeignTr",
    );
    let self_neg_tr = add_decl(
        &fcu,
        app_pkg,
        app_mod,
        DeclKind::Trait,
        DeclFlags::empty(),
        "SelfNeg",
    );

    let local_subj = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: local_ty,
            args: &[],
        },
    );
    let rigid_t = pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: local_tr,
            sort: Sort::Type,
        },
    );
    let symbolic_wrap = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: wrap_ty,
            args: &[rigid_t],
        },
    );

    // Unstratified negative self-cycle: `impl SelfNeg for LocalTy where not (LocalTy :- SelfNeg)`
    let imp_self_neg = add_decl(
        &fcu,
        app_pkg,
        app_mod,
        DeclKind::Impl,
        DeclFlags::empty(),
        "impl_self_neg",
    );
    fcu.decls.impls.publish(
        imp_self_neg.0,
        ImplHeaderData {
            trait_decl: self_neg_tr,
            subject: local_subj,
            type_params: ExtraSlice::EMPTY,
            clauses: encode_clauses(
                pool,
                tid,
                &[ClauseItem::NotTraitBound {
                    subject: local_subj,
                    trait_id: self_neg_tr,
                    trait_args: SmallVec::new(),
                }],
            ),
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index.publish_bucket(
        self_neg_tr,
        TypeHeadKey::nominal(local_ty),
        vec![imp_self_neg],
    );
    fcu.impl_index.freeze();

    let mut pt = fcu.per_thread(tid);
    let overlay = LocalImplOverlay::new();
    let named = MountedNamedImpls::new();
    let ctx = ImplQueryContext::new(&overlay, &named).with_caller_pkg(app_pkg);
    let caps = CapabilityEnv::new();

    // 1. Closed local orphan pair (concrete local subject + local trait) -> Proved!
    assert_eq!(
        prove_negative_trait_bound::<fcu_tyres::impl_select::NoExec>(
            &mut pt,
            None,
            &ctx,
            &caps,
            TypeRef::from_closed(local_subj),
            local_tr,
            &[],
            QueryPhase::Runtime,
            &mut NoPtcOracle,
            &mut Budget::new(256, 64),
        ),
        NegativeBoundOutcome::Proved
    );

    // 2. Cross-package pair (local subject + foreign trait, no `impl not`) -> Unproved!
    assert_eq!(
        prove_negative_trait_bound::<fcu_tyres::impl_select::NoExec>(
            &mut pt,
            None,
            &ctx,
            &caps,
            TypeRef::from_closed(local_subj),
            foreign_tr,
            &[],
            QueryPhase::Runtime,
            &mut NoPtcOracle,
            &mut Budget::new(256, 64),
        ),
        NegativeBoundOutcome::Unproved
    );

    // 3. Symbolic subject Wrap<T> even in local package -> Unproved!
    assert_eq!(
        prove_negative_trait_bound::<fcu_tyres::impl_select::NoExec>(
            &mut pt,
            None,
            &ctx,
            &caps,
            TypeRef::from_closed(symbolic_wrap),
            local_tr,
            &[],
            QueryPhase::Runtime,
            &mut NoPtcOracle,
            &mut Budget::new(256, 64),
        ),
        NegativeBoundOutcome::Unproved
    );

    // 4. Unstratified negative self-cycle `SelfNeg <- not SelfNeg` -> NEVER Satisfied!
    let g_neg = TraitGoal::new(
        TypeRef::from_closed(local_subj),
        self_neg_tr,
        SmallVec::new(),
        QueryPhase::Runtime,
    );
    let neg_out = discharge_trait_goal::<fcu_tyres::impl_select::NoExec>(
        &mut pt,
        None,
        &ctx,
        &caps,
        &g_neg,
        &mut NoPtcOracle,
        &mut Budget::new(256, 64),
    );
    assert!(
        !matches!(neg_out, CapabilityOutcome::Satisfied(_)),
        "unstratified negative self-cycle must never self-prove, got {neg_out:?}"
    );
}
