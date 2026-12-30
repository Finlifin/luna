//! Comprehensive integration tests for `fcu_ptc` (FCU-native Proposition Type Checker).

use fcu::{
    ContractBoundary, DeclFlags, DeclKind, DeclMeta, Fcu, ImplHeaderData, ImplPhase,
    NominalHeaderData, StableDefHash128, TraitHeaderData,
};
use fcu_ptc::{
    Atom, AtomDisplay, Budget, CmpOp, CompatibilityDomain, FcuPtcWorld, Formula, FormulaDisplay,
    LocalPtcStack, MatchDomain, MatchPattern, PlainPtcWorld, PtcWorld, QueryOutcome, TypeKind,
    prove_subtype, prove_trait_bound, prove_type_eq, type_head_key,
};
use semantic_pool::{
    DeclId, EffectOpRef, ExtraSlice, FileId, GlobalRuntimeId, ModuleId, NominalKind,
    NormalFormRole, OptDeclId, OptSymId, OptTermId, PackageId, ParamSpec, RuntimeAtom, Sort,
    TermId, TermKey, ThreadId, TypeRef,
};

fn alloc_decl(fcu: &Fcu, kind: DeclKind, name: &str) -> DeclId {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    })
}

fn rigid_ty(fcu: &Fcu, decl: DeclId) -> TermId {
    fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Rigid {
            decl,
            sort: Sort::Type,
        },
    )
}

fn rigid_val(fcu: &Fcu, decl: DeclId) -> TermId {
    fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Rigid {
            decl,
            sort: Sort::ComptimeValue,
        },
    )
}

fn int_val(fcu: &Fcu, v: i32) -> TermId {
    fcu.pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32(v))
}

// ── 1. Congruence & NormalForm Head Non-Unfolding ────────────────────────────

#[test]
fn normal_form_head_never_unfolds_and_injectivity_is_gated() {
    let fcu = Fcu::new(1);
    let identity_decl = alloc_decl(&fcu, DeclKind::NormalFormHead, "Identity");
    let const_decl = alloc_decl(&fcu, DeclKind::NormalFormHead, "Const");
    let opaque_decl = DeclId(999); // unregistered
    let t_decl = alloc_decl(&fcu, DeclKind::TypeAlias, "T");
    let u_decl = alloc_decl(&fcu, DeclKind::TypeAlias, "U");

    let t = rigid_ty(&fcu, t_decl);
    let u = rigid_ty(&fcu, u_decl);

    let id_u32 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: identity_decl,
            sort: Sort::Type,
            args: &[TermId::U32],
        },
    );
    let id_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: identity_decl,
            sort: Sort::Type,
            args: &[t],
        },
    );
    let id_u = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: identity_decl,
            sort: Sort::Type,
            args: &[u],
        },
    );
    let const_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: const_decl,
            sort: Sort::Type,
            args: &[t],
        },
    );
    let const_u = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: const_decl,
            sort: Sort::Type,
            args: &[u],
        },
    );
    let opaque_u32 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: opaque_decl,
            sort: Sort::Type,
            args: &[TermId::U32],
        },
    );

    let mut world = FcuPtcWorld::new(&fcu);
    world.register_injective_normal_form(identity_decl);
    // `const_decl` is a declared NormalFormHead (`NormalFormRole::Other`), NOT injective!

    let mut stack = LocalPtcStack::new();
    let budget = Budget::default();

    // `Identity<u32> != u32`: NormalForm heads NEVER unfold!
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(id_u32),
            TypeRef::from_closed(TermId::U32),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::term_neq(id_u32, TermId::U32), budget),
        QueryOutcome::Valid
    );

    // Unregistered opaque NormalForm STILL never unfolds (`Opaque<u32> == u32` is NOT Valid!).
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(opaque_u32),
            TypeRef::from_closed(TermId::U32),
            budget
        ),
        QueryOutcome::Unknown
    );

    // Injective `Identity`: `Identity<T> == Identity<U> => T == U`.
    let cp = stack.checkpoint();
    stack.assume(Formula::term_eq(id_t, id_u));
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(t),
            TypeRef::from_closed(u),
            budget
        ),
        QueryOutcome::Valid
    );
    stack.rollback(cp);

    // Non-injective `Const`: `Const<T> == Const<U>` does NOT entail `T == U`!
    let cp = stack.checkpoint();
    stack.assume(Formula::term_eq(const_t, const_u));
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(t),
            TypeRef::from_closed(u),
            budget
        ),
        QueryOutcome::Unknown
    );
    stack.rollback(cp);

    // Forward congruence: `T == U => Const<T> == Const<U>` AND `*T == *U`.
    let ptr_t = fcu.pool.intern_term(ThreadId::MAIN, &TermKey::Pointer(t));
    let ptr_u = fcu.pool.intern_term(ThreadId::MAIN, &TermKey::Pointer(u));
    let cp = stack.checkpoint();
    stack.assume(Formula::term_eq(t, u));
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(const_t),
            TypeRef::from_closed(const_u),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(ptr_t),
            TypeRef::from_closed(ptr_u),
            budget
        ),
        QueryOutcome::Valid
    );
    stack.rollback(cp);

    // Inductive structural occurs check: `T == *T` is Refuted!
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(t),
            TypeRef::from_closed(ptr_t),
            budget
        ),
        QueryOutcome::Refuted
    );
    // Opaque unregistered `NormalForm` does NOT trigger false occurs check (`T == Opaque<T>` is Unknown).
    let opaque_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: opaque_decl,
            sort: Sort::Type,
            args: &[t],
        },
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(t),
            TypeRef::from_closed(opaque_t),
            budget
        ),
        QueryOutcome::Unknown
    );
}

// ── 2. TypeRef RuntimeEnvId Distinction (Same Core, Different Env) ───────────

#[test]
fn type_ref_same_core_different_env_is_strictly_distinct() {
    let fcu = Fcu::new(1);
    let vec_decl = alloc_decl(&fcu, DeclKind::Struct, "Vec");
    let arena_decl = alloc_decl(&fcu, DeclKind::Struct, "Arena");
    let def_alloc_decl = alloc_decl(&fcu, DeclKind::Struct, "DefaultAllocator");
    let t_decl = alloc_decl(&fcu, DeclKind::TypeAlias, "T");
    let r1_decl = alloc_decl(&fcu, DeclKind::Const, "r1");
    let r2_decl = alloc_decl(&fcu, DeclKind::Const, "r2");

    let arena_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: arena_decl,
            args: &[],
        },
    );
    let def_alloc_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: def_alloc_decl,
            args: &[],
        },
    );
    let hole0 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Hole {
            index: 0,
            sort: Sort::Runtime,
        },
    );
    let vec_core = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[TermId::U8, arena_ty, hole0],
        },
    );

    let env_a1 = fcu
        .pool
        .intern_env(ThreadId::MAIN, &[RuntimeAtom::local(1, 0)]);
    let env_a2 = fcu
        .pool
        .intern_env(ThreadId::MAIN, &[RuntimeAtom::local(1, 1)]);
    let env_r1 = fcu
        .pool
        .intern_env(ThreadId::MAIN, &[RuntimeAtom::rigid(r1_decl)]);
    let env_r2 = fcu
        .pool
        .intern_env(ThreadId::MAIN, &[RuntimeAtom::rigid(r2_decl)]);

    let vec_a1 = TypeRef {
        core: vec_core,
        env: env_a1,
    };
    let vec_a2 = TypeRef {
        core: vec_core,
        env: env_a2,
    };
    let vec_r1 = TypeRef {
        core: vec_core,
        env: env_r1,
    };
    let vec_r2 = TypeRef {
        core: vec_core,
        env: env_r2,
    };

    // Global DefaultAllocator via direct `RuntimeGlobal(0)` vs via `Hole(0) + env([Global(0)])`.
    let global0 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::RuntimeGlobal(GlobalRuntimeId(0)));
    let vec_def_closed = TypeRef::from_closed(fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[TermId::U8, def_alloc_ty, global0],
        },
    ));
    let vec_def_hole_core = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[TermId::U8, def_alloc_ty, hole0],
        },
    );
    let env_global0 = fcu
        .pool
        .intern_env(ThreadId::MAIN, &[RuntimeAtom::global(GlobalRuntimeId(0))]);
    let vec_def_via_hole = TypeRef {
        core: vec_def_hole_core,
        env: env_global0,
    };
    let vec_def_via_local = TypeRef {
        core: vec_def_hole_core,
        env: env_a1,
    };

    let mut world = FcuPtcWorld::new(&fcu);
    let mut stack = LocalPtcStack::new();
    let budget = Budget::default();

    // Same core, SAME env -> Valid.
    assert_eq!(
        prove_type_eq(&stack, &mut world, vec_a1, vec_a1, budget),
        QueryOutcome::Valid
    );
    // Same core, DIFFERENT local allocator envs (`a1` vs `a2`) -> Refuted!
    assert_eq!(
        prove_type_eq(&stack, &mut world, vec_a1, vec_a2, budget),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::type_neq(vec_a1, vec_a2), budget),
        QueryOutcome::Valid
    );

    // Same core, DIFFERENT abstract rigid runtime envs (`r1` vs `r2`) -> Unknown (NEVER Valid!).
    assert_eq!(
        prove_type_eq(&stack, &mut world, vec_r1, vec_r2, budget),
        QueryOutcome::Unknown
    );

    // Global runtime singleton matches whether inline or through `Hole(0) -> Global(0)`.
    assert_eq!(
        prove_type_eq(&stack, &mut world, vec_def_closed, vec_def_via_hole, budget),
        QueryOutcome::Valid
    );
    // Global singleton vs local variable -> Refuted!
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            vec_def_closed,
            vec_def_via_local,
            budget
        ),
        QueryOutcome::Refuted
    );

    // Hole-free core with different `RuntimeEnvId`s still refutes equality!
    let hole_free_core = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[TermId::U8],
        },
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef {
                core: hole_free_core,
                env: env_a1
            },
            TypeRef {
                core: hole_free_core,
                env: env_a2
            },
            budget
        ),
        QueryOutcome::Refuted
    );

    // Transitivity through rigid `T`: `T == Vec<u8, a1> ∧ T == Vec<u8, a2>` is unsatisfiable!
    let t = TypeRef::from_closed(rigid_ty(&fcu, t_decl));
    stack.assume_type_eq(t, vec_a1);
    stack.assume_type_eq(t, vec_a2);
    assert_eq!(
        stack.is_satisfiable(&mut world, &Formula::True, budget),
        QueryOutcome::Refuted
    );
}

// ── 3. LocalPtcStack Checkpoint / Rollback & `inline when` Isolation ─────────

#[test]
fn local_ptc_stack_checkpoint_rollback_and_inline_when_isolation() {
    let fcu = Fcu::new(1);
    let t_decl = alloc_decl(&fcu, DeclKind::TypeAlias, "T");
    let nf_decl = alloc_decl(&fcu, DeclKind::NormalFormHead, "Wrap");
    let t = rigid_ty(&fcu, t_decl);

    let mut world = FcuPtcWorld::new(&fcu);
    let mut stack = LocalPtcStack::new();
    let budget = Budget::default();

    // Base context: `T` is unconstrained.
    assert_eq!(
        stack.entails(&mut world, &Formula::term_eq(t, TermId::U32), budget),
        QueryOutcome::Unknown
    );

    // Simulate `inline when` arm 1 (`T == u32`):
    let arm1_cond = Formula::term_eq(t, TermId::U32);
    let cp_outer = stack.checkpoint();
    stack.with_branch(arm1_cond.clone(), |s| {
        s.push_scope(&[Sort::Type]);
        s.admit_injective_head(nf_decl);
        assert_eq!(
            s.entails(
                &mut world,
                &Formula::has_kind(t, TypeKind::UnsignedInteger),
                budget
            ),
            QueryOutcome::Valid
        );
        assert_eq!(
            s.entails(&mut world, &Formula::has_kind(t, TypeKind::Integer), budget),
            QueryOutcome::Valid
        );
        assert_eq!(
            s.entails(&mut world, &Formula::term_eq(t, TermId::I32), budget),
            QueryOutcome::Refuted
        );
    });
    // Verify zero leakage after arm 1 exits!
    assert_eq!(stack.assumption_count(), 0);
    assert!(stack.scopes().is_empty());

    // Simulate `inline when` arm 2 (negated arm 1 + arm 2 `T == i32`):
    let cp_arm2 = stack.checkpoint();
    stack.assume(arm1_cond.negate());
    stack.assume(Formula::term_eq(t, TermId::I32));
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(t, TypeKind::SignedInteger),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::term_eq(t, TermId::U32), budget),
        QueryOutcome::Refuted
    );

    // Dead sub-branch (`T == u32` inside arm 2 where `T == i32`):
    let cp_dead = stack.checkpoint();
    stack.assume(Formula::term_eq(t, TermId::U32));
    assert_eq!(
        stack.is_satisfiable(&mut world, &Formula::True, budget),
        QueryOutcome::Refuted
    );
    stack.rollback(cp_dead);

    // Arm 2 still alive after rolling back dead sub-branch!
    assert_eq!(
        stack.is_satisfiable(&mut world, &Formula::True, budget),
        QueryOutcome::Valid
    );
    stack.rollback(cp_arm2);
    stack.rollback(cp_outer);

    // Base context completely untouched.
    assert_eq!(stack.assumption_count(), 0);
    assert_eq!(
        stack.entails(&mut world, &Formula::term_eq(t, TermId::U32), budget),
        QueryOutcome::Unknown
    );
}

// ── 4. TypeKind Classification Lattice, Tuple NormalForm & Nominal Kinds ─────

#[test]
fn type_kind_lattice_disjointness_tuple_nf_and_nominals() {
    let fcu = Fcu::new(1);
    let tuple_head = alloc_decl(&fcu, DeclKind::NormalFormHead, "Tuple");
    let list_head = alloc_decl(&fcu, DeclKind::NormalFormHead, "List");
    let struct_decl = alloc_decl(&fcu, DeclKind::Struct, "Point");
    let enum_decl = alloc_decl(&fcu, DeclKind::Enum, "Color");
    let newtype_decl = alloc_decl(&fcu, DeclKind::Newtype, "Meters");
    let t_decl = alloc_decl(&fcu, DeclKind::TypeAlias, "T");

    let list_type_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: list_head,
            sort: Sort::Type,
            args: &[TermId::TYPE],
        },
    );
    let list_val = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValNominal {
            ty: list_type_ty,
            variant: None,
            fields: &[TermId::I32, TermId::BOOL],
        },
    );
    let tuple_nf = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: tuple_head,
            sort: Sort::Type,
            args: &[list_val],
        },
    );
    let point_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: struct_decl,
            args: &[],
        },
    );
    let color_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: enum_decl,
            args: &[],
        },
    );
    let meters_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: newtype_decl,
            args: &[],
        },
    );
    let t = rigid_ty(&fcu, t_decl);

    let mut world = FcuPtcWorld::new(&fcu);
    world.register_normal_form_role(tuple_head, NormalFormRole::Tuple);
    world.register_normal_form_role(list_head, NormalFormRole::List);

    let mut stack = LocalPtcStack::new();
    let budget = Budget::default();

    // Concrete integer lattice checks.
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(TermId::I32, TypeKind::SignedInteger),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(TermId::I32, TypeKind::Integer),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(TermId::I32, TypeKind::UnsignedInteger),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(TermId::INTEGER, TypeKind::Integer),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(TermId::INTEGER, TypeKind::SignedInteger),
            budget
        ),
        QueryOutcome::Unknown
    );

    // NormalForm `Tuple` role classification.
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(tuple_nf, TypeKind::Tuple),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(tuple_nf, TypeKind::Record),
            budget
        ),
        QueryOutcome::Refuted
    );

    // Nominal kind classification (Struct / Enum / Newtype mutually disjoint).
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(point_ty, TypeKind::Nominal(NominalKind::Struct)),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(point_ty, TypeKind::Nominal(NominalKind::Enum)),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(color_ty, TypeKind::Nominal(NominalKind::Enum)),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(meters_ty, TypeKind::Nominal(NominalKind::Newtype)),
            budget
        ),
        QueryOutcome::Valid
    );

    // Abstract lattice entailment & contrapositive.
    let cp = stack.checkpoint();
    stack.assume_kind(t, TypeKind::SignedInteger);
    assert_eq!(
        stack.entails(&mut world, &Formula::has_kind(t, TypeKind::Integer), budget),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(t, TypeKind::UnsignedInteger),
            budget
        ),
        QueryOutcome::Refuted
    );
    stack.rollback(cp);

    let cp = stack.checkpoint();
    stack.assume(Formula::has_kind(t, TypeKind::Integer).negate());
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(t, TypeKind::SignedInteger),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(t, TypeKind::UnsignedInteger),
            budget
        ),
        QueryOutcome::Refuted
    );
    stack.rollback(cp);
}

// ── 5. Linear Integer Arithmetic, CRT, BitVecWidthEq & BitVec Orders ─────────

#[test]
fn integer_difference_crt_and_bitvec_constraints() {
    let fcu = Fcu::new(1);
    let a = rigid_val(&fcu, alloc_decl(&fcu, DeclKind::Const, "a"));
    let b = rigid_val(&fcu, alloc_decl(&fcu, DeclKind::Const, "b"));
    let c = rigid_val(&fcu, alloc_decl(&fcu, DeclKind::Const, "c"));
    let w = rigid_val(&fcu, alloc_decl(&fcu, DeclKind::Const, "w"));
    let array_head = alloc_decl(&fcu, DeclKind::NormalFormHead, "Array");

    let zero = int_val(&fcu, 0);
    let one = int_val(&fcu, 1);
    let two = int_val(&fcu, 2);
    let eight = int_val(&fcu, 8);
    let sixteen = int_val(&fcu, 16);
    let neg_one = int_val(&fcu, -1);

    let mut world = FcuPtcWorld::new(&fcu);
    world.register_normal_form_role(array_head, NormalFormRole::Array);

    let mut stack = LocalPtcStack::new();
    let budget = Budget::default();

    // Transitivity & negative cycle: `a < b ∧ b < c => a < c`, and `c <= a` refutes.
    let cp = stack.checkpoint();
    stack.assume(Formula::int_cmp(CmpOp::Lt, a, b));
    stack.assume(Formula::int_cmp(CmpOp::Lt, b, c));
    assert_eq!(
        stack.entails(&mut world, &Formula::int_cmp(CmpOp::Lt, a, c), budget),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::int_cmp(CmpOp::Le, c, a), budget),
        QueryOutcome::Refuted
    );
    stack.rollback(cp);

    // Nelson-Oppen integer -> EUF propagation: `0 <= a ∧ a <= 0 => Array<u8, a> == Array<u8, 0>`.
    let arr_a = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: array_head,
            sort: Sort::Type,
            args: &[TermId::U8, a],
        },
    );
    let arr_0 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: array_head,
            sort: Sort::Type,
            args: &[TermId::U8, zero],
        },
    );
    let cp = stack.checkpoint();
    stack.assume(Formula::int_cmp(CmpOp::Le, zero, a));
    stack.assume(Formula::int_cmp(CmpOp::Le, a, zero));
    assert_eq!(
        stack.entails(&mut world, &Formula::int_cmp(CmpOp::Eq, a, zero), budget),
        QueryOutcome::Valid
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(arr_a),
            TypeRef::from_closed(arr_0),
            budget
        ),
        QueryOutcome::Valid
    );
    stack.rollback(cp);

    // Modular congruence (CRT) + interval narrowing: `0 <= a <= 2 ∧ a ≡ 1 (mod 2) => a == 1`.
    let cp = stack.checkpoint();
    stack.assume(Formula::int_cmp(CmpOp::Le, zero, a));
    stack.assume(Formula::int_cmp(CmpOp::Le, a, two));
    stack.assume(Formula::int_congruent(a, 1, 2));
    assert_eq!(
        stack.entails(&mut world, &Formula::int_cmp(CmpOp::Eq, a, one), budget),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::int_congruent(a, 0, 2), budget),
        QueryOutcome::Refuted
    );
    stack.rollback(cp);

    // Invalid modulus (`<= 0`) returns Unknown (never falsely Valid or Refuted!).
    assert_eq!(
        stack.entails(&mut world, &Formula::int_congruent(a, 0, 0), budget),
        QueryOutcome::Unknown
    );

    // `BitVecWidthEq` constraints (`BitVec(8)` vs `BitVec(16)` and symbolic `w`).
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::bv_width_eq(TermId::BV8, TermId::BV8),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::bv_width_eq(TermId::BV8, TermId::BV16),
            budget
        ),
        QueryOutcome::Refuted
    );
    let cp = stack.checkpoint();
    stack.assume(Formula::bv_width_eq(TermId::BV8, w));
    assert_eq!(
        stack.entails(&mut world, &Formula::int_cmp(CmpOp::Eq, w, eight), budget),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::int_cmp(CmpOp::Lt, w, sixteen), budget),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::bv_width_eq(TermId::BV16, w), budget),
        QueryOutcome::Refuted
    );
    stack.rollback(cp);

    // Fixed-width bit-vector signed vs unsigned order separation (`-1 <=_s 0`, `0xFF >_u 0`).
    let bv_ff = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValBitVec {
            width: 8,
            words: &[0xFF],
        },
    );
    let bv_00 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValBitVec {
            width: 8,
            words: &[0x00],
        },
    );
    // In 8-bit signed two's complement, `0xFF` is `-1 < 0`.
    assert_eq!(
        stack.entails(&mut world, &Formula::bv_signed_le(bv_ff, bv_00, 8), budget),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::bv_signed_le(neg_one, zero, 8), budget),
        QueryOutcome::Valid
    );
    // In 8-bit unsigned, `0xFF = 255 > 0`, so `0xFF <=_u 0` is Refuted!
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::bv_unsigned_le(bv_ff, bv_00, 8),
            budget
        ),
        QueryOutcome::Refuted
    );
    // Strict separation: assuming `a <=_s b` at 8 bits does NOT entail `a <=_u b` or `a <=_s b` at 16 bits!
    let cp = stack.checkpoint();
    stack.assume(Formula::bv_signed_le(a, b, 8));
    assert_eq!(
        stack.entails(&mut world, &Formula::bv_unsigned_le(a, b, 8), budget),
        QueryOutcome::Unknown
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::bv_signed_le(a, b, 16), budget),
        QueryOutcome::Unknown
    );
    stack.rollback(cp);

    // Width 0 bit-vector comparison returns Unknown.
    assert_eq!(
        stack.entails(&mut world, &Formula::bv_unsigned_le(a, b, 0), budget),
        QueryOutcome::Unknown
    );
}

// ── 6. Error Row vs Effect Row Strict Separation ─────────────────────────────

#[test]
fn error_rows_and_effect_rows_are_strictly_separated() {
    let fcu = Fcu::new(1);
    let io_err = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: alloc_decl(&fcu, DeclKind::Enum, "IoErr"),
            args: &[],
        },
    );
    let parse_err = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: alloc_decl(&fcu, DeclKind::Enum, "ParseErr"),
            args: &[],
        },
    );
    let state_op = alloc_decl(&fcu, DeclKind::EffectOp, "State");
    let log_op = alloc_decl(&fcu, DeclKind::EffectOp, "Log");

    let err_io = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[io_err],
            result: TermId::I32,
        },
    );
    let err_parse = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[parse_err],
            result: TermId::I32,
        },
    );
    let err_both = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[io_err, parse_err],
            result: TermId::I32,
        },
    );
    let err_nested = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[parse_err],
            result: err_io,
        },
    );

    let eff_state = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[EffectOpRef {
                decl: state_op,
                args: &[TermId::I32],
            }],
            result: TermId::I32,
        },
    );
    let eff_log = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[EffectOpRef {
                decl: log_op,
                args: &[],
            }],
            result: TermId::I32,
        },
    );
    let eff_both = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[
                EffectOpRef {
                    decl: state_op,
                    args: &[TermId::I32],
                },
                EffectOpRef {
                    decl: log_op,
                    args: &[],
                },
            ],
            result: TermId::I32,
        },
    );
    let state_args = fcu.pool.alloc_term_slice(ThreadId::MAIN, &[TermId::I32]);
    let empty_args = ExtraSlice::EMPTY;

    let mut world = FcuPtcWorld::new(&fcu);
    let stack = LocalPtcStack::new();
    let budget = Budget::default();

    // Error row subset, disjointness, membership, and flattening equivalence.
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::error_row_subset(err_io, err_both),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::error_row_subset(err_both, err_io),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::error_row_disjoint(err_io, err_parse),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::error_row_disjoint(err_io, err_both),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::error_row_contains(err_io, io_err),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::error_row_contains(err_parse, io_err),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(err_nested),
            TypeRef::from_closed(err_both),
            budget
        ),
        QueryOutcome::Valid
    );

    // Effect row subset, disjointness, membership.
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_subset(eff_state, eff_both),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_subset(eff_both, eff_state),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_disjoint(eff_state, eff_log),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_disjoint(eff_state, eff_both),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_contains(eff_state, state_op, state_args),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_contains(eff_state, log_op, empty_args),
            budget
        ),
        QueryOutcome::Refuted
    );

    // STRICT SEPARATION between error rows and effect rows!
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::error_row_contains(eff_state, io_err),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_contains(err_io, state_op, state_args),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::error_row_subset(err_io, eff_state),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_subset(eff_state, err_io),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(err_io),
            TypeRef::from_closed(eff_state),
            budget
        ),
        QueryOutcome::Refuted
    );

    // Effect row equality, multiplicity distinction, and conditional symbolic commutation.
    let eff_state_twice = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[
                EffectOpRef {
                    decl: state_op,
                    args: &[TermId::I32],
                },
                EffectOpRef {
                    decl: state_op,
                    args: &[TermId::I32],
                },
            ],
            result: TermId::I32,
        },
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(eff_state_twice),
            TypeRef::from_closed(eff_state),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(eff_state),
            TypeRef::from_closed(eff_log),
            budget
        ),
        QueryOutcome::Refuted
    );

    let t = rigid_ty(&fcu, alloc_decl(&fcu, DeclKind::TypeAlias, "EffT"));
    let u = rigid_ty(&fcu, alloc_decl(&fcu, DeclKind::TypeAlias, "EffU"));
    let eff_tu = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[
                EffectOpRef {
                    decl: state_op,
                    args: &[t],
                },
                EffectOpRef {
                    decl: state_op,
                    args: &[u],
                },
            ],
            result: TermId::I32,
        },
    );
    let eff_ut = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[
                EffectOpRef {
                    decl: state_op,
                    args: &[u],
                },
                EffectOpRef {
                    decl: state_op,
                    args: &[t],
                },
            ],
            result: TermId::I32,
        },
    );
    // Without `T != U`, symbolic `[State<T>, State<U>]` and `[State<U>, State<T>]` stay Unknown.
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(eff_tu),
            TypeRef::from_closed(eff_ut),
            budget
        ),
        QueryOutcome::Unknown
    );
    // Once `T != U` is assumed, PTC proves `[State<T>, State<U>] == [State<U>, State<T>]`.
    let mut stack_ne = LocalPtcStack::new();
    stack_ne.push_scope(&[]);
    stack_ne.assume(Formula::type_neq(
        TypeRef::from_closed(t),
        TypeRef::from_closed(u),
    ));
    assert_eq!(
        prove_type_eq(
            &stack_ne,
            &mut world,
            TypeRef::from_closed(eff_tu),
            TypeRef::from_closed(eff_ut),
            budget
        ),
        QueryOutcome::Valid
    );
}

// ── 7. Subtype, Compatible, HasField, NotSized, Matches & HasTrait ───────────

#[test]
fn subtype_compatible_has_field_not_sized_matches_and_traits() {
    let fcu = Fcu::new(1);
    let t = rigid_ty(&fcu, alloc_decl(&fcu, DeclKind::TypeAlias, "T"));
    let a = rigid_ty(&fcu, alloc_decl(&fcu, DeclKind::TypeAlias, "A"));
    let b = rigid_ty(&fcu, alloc_decl(&fcu, DeclKind::TypeAlias, "B"));
    let c = rigid_ty(&fcu, alloc_decl(&fcu, DeclKind::TypeAlias, "C"));

    let opt_t = fcu.pool.intern_term(ThreadId::MAIN, &TermKey::Optional(t));
    let opt_opt_t = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(opt_t));
    let opt_never = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::NEVER));
    let opt_u32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::U32));
    let ptr_never = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::NEVER));
    let ptr_u32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::U32));

    let fn_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: TermId::I32,
                sort: Sort::Runtime,
            }],
            result: TermId::BOOL,
        },
    );
    let pure_fn_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::PureFunction(fn_ty));

    let io_err = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: alloc_decl(&fcu, DeclKind::Enum, "IoErr"),
            args: &[],
        },
    );
    let parse_err = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: alloc_decl(&fcu, DeclKind::Enum, "ParseErr"),
            args: &[],
        },
    );
    let err_io_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[io_err],
            result: t,
        },
    );
    let err_both_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[io_err, parse_err],
            result: t,
        },
    );

    // Struct with field `x: f64` (sized) + unsized struct `DynSlice`.
    let point_decl = alloc_decl(&fcu, DeclKind::Struct, "Point");
    let sym_x = fcu.pool.intern_sym(ThreadId::MAIN, "x");
    let sym_y = fcu.pool.intern_sym(ThreadId::MAIN, "y");
    let fields_slice = fcu
        .pool
        .alloc_extra(ThreadId::MAIN, &[sym_x.0, TermId::F64.0]);
    fcu.decls.nominals.publish(
        point_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: fields_slice,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: OptTermId::NONE,
        },
    );
    let point_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: point_decl,
            args: &[],
        },
    );

    let unsized_decl = alloc_decl(&fcu, DeclKind::Struct, "DynSlice");
    fcu.decls.nominals.publish(
        unsized_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: false,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: ExtraSlice::EMPTY,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: OptTermId::NONE,
        },
    );
    let unsized_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: unsized_decl,
            args: &[],
        },
    );

    // Traits `Eq`, `Ord` (with super-trait `Eq`), `Once` (blanket impl), plus concrete `impl Eq for u32`
    // and named `impl:custom Eq for i32` (must NOT be globally active!).
    let eq_trait = alloc_decl(&fcu, DeclKind::Trait, "Eq");
    let ord_trait = alloc_decl(&fcu, DeclKind::Trait, "Ord");
    let once_trait = alloc_decl(&fcu, DeclKind::Trait, "Once");

    let ord_supers = fcu.pool.alloc_extra(ThreadId::MAIN, &[eq_trait.0]);
    fcu.decls.traits.publish(
        ord_trait.0,
        TraitHeaderData {
            self_param: TermId::TYPE,
            type_params: ExtraSlice::EMPTY,
            members: ExtraSlice::EMPTY,
            member_phases: ExtraSlice::EMPTY,
            super_capabilities: ord_supers,
        },
    );

    let impl_eq_u32 = alloc_decl(&fcu, DeclKind::Impl, "impl_eq_u32");
    fcu.decls.impls.publish(
        impl_eq_u32.0,
        ImplHeaderData {
            trait_decl: eq_trait,
            subject: TermId::U32,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index.publish_bucket(
        eq_trait,
        type_head_key(&fcu.pool, TermId::U32),
        vec![impl_eq_u32],
    );

    let custom_sym = fcu.pool.intern_sym(ThreadId::MAIN, "custom");
    let impl_eq_i32_named = alloc_decl(&fcu, DeclKind::Impl, "impl_eq_i32_named");
    fcu.decls.impls.publish(
        impl_eq_i32_named.0,
        ImplHeaderData {
            trait_decl: eq_trait,
            subject: TermId::I32,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: custom_sym.some(),
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index.publish_bucket(
        eq_trait,
        type_head_key(&fcu.pool, TermId::I32),
        vec![impl_eq_i32_named],
    );

    let once_param_decl = alloc_decl(&fcu, DeclKind::TypeAlias, "OnceT");
    let once_param = rigid_ty(&fcu, once_param_decl);
    let once_params = fcu.pool.alloc_extra(ThreadId::MAIN, &[once_param.0]);
    let impl_once_blanket = alloc_decl(&fcu, DeclKind::Impl, "impl_once_blanket");
    fcu.decls.impls.publish(
        impl_once_blanket.0,
        ImplHeaderData {
            trait_decl: once_trait,
            subject: once_param,
            type_params: once_params,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index
        .publish_blankets(once_trait, vec![impl_once_blanket]);

    let mut world = FcuPtcWorld::new(&fcu);
    let mut stack = LocalPtcStack::new();
    let budget = Budget::default();

    // ── Subtype positive rules ──
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(TermId::NEVER),
            TypeRef::from_closed(t),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(t),
            TypeRef::from_closed(opt_t),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(t),
            TypeRef::from_closed(opt_opt_t),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(pure_fn_ty),
            TypeRef::from_closed(fn_ty),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(t),
            TypeRef::from_closed(err_io_t),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(err_io_t),
            TypeRef::from_closed(err_both_t),
            budget
        ),
        QueryOutcome::Valid
    );

    // ── Subtype strict rejections (NO integer widening, NO covariance) ──
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(TermId::U8),
            TypeRef::from_closed(TermId::U32),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(opt_never),
            TypeRef::from_closed(opt_u32),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(ptr_never),
            TypeRef::from_closed(ptr_u32),
            budget
        ),
        QueryOutcome::Refuted
    );
    // Open rigid tail `T` could instantiate to `![ParseErr] i32`, so `![IoErr, ParseErr] T <: ![IoErr] T`
    // MUST stay `Unknown` (open row tails never imply label absence!), while closed `i32` tail refutes!
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(err_both_t),
            TypeRef::from_closed(err_io_t),
            budget
        ),
        QueryOutcome::Unknown
    );
    let err_io_i32 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[io_err],
            result: TermId::I32,
        },
    );
    let err_both_i32 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[io_err, parse_err],
            result: TermId::I32,
        },
    );
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(err_both_i32),
            TypeRef::from_closed(err_io_i32),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        prove_subtype(
            &stack,
            &mut world,
            TypeRef::from_closed(err_io_i32),
            TypeRef::from_closed(TermId::I32),
            budget
        ),
        QueryOutcome::Refuted
    );

    // ── Compatible: reflexive, symmetric, EUF-congruent, explicitly NOT transitive ──
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::compatible(
                CompatibilityDomain::Type,
                TypeRef::from_closed(TermId::U32),
                TypeRef::from_closed(TermId::BOOL)
            ),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::compatible(
                CompatibilityDomain::Type,
                TypeRef::from_closed(TermId::ANY_TYPE),
                TypeRef::from_closed(t)
            ),
            budget
        ),
        QueryOutcome::Valid
    );
    let cp = stack.checkpoint();
    stack.assume(Formula::compatible(
        CompatibilityDomain::Type,
        TypeRef::from_closed(a),
        TypeRef::from_closed(b),
    ));
    stack.assume(Formula::compatible(
        CompatibilityDomain::Type,
        TypeRef::from_closed(b),
        TypeRef::from_closed(c),
    ));
    // Symmetry holds:
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::compatible(
                CompatibilityDomain::Type,
                TypeRef::from_closed(b),
                TypeRef::from_closed(a)
            ),
            budget
        ),
        QueryOutcome::Valid
    );
    // Transitivity MUST NOT hold (`Unknown`, never `Valid`)!
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::compatible(
                CompatibilityDomain::Type,
                TypeRef::from_closed(a),
                TypeRef::from_closed(c)
            ),
            budget
        ),
        QueryOutcome::Unknown
    );
    stack.rollback(cp);

    // ── HasField + field-type unification ──
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_field(point_ty, sym_x, TermId::F64.some()),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_field(point_ty, sym_x, TermId::I32.some()),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_field(point_ty, sym_y, OptTermId::NONE),
            budget
        ),
        QueryOutcome::Refuted
    );
    let cp = stack.checkpoint();
    stack.assume(Formula::has_field(point_ty, sym_x, t.some()));
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(t),
            TypeRef::from_closed(TermId::F64),
            budget
        ),
        QueryOutcome::Valid
    );
    stack.rollback(cp);

    // ── NotSized ──
    assert_eq!(
        stack.entails(&mut world, &Formula::not_sized(point_ty), budget),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::not_sized(unsized_ty), budget),
        QueryOutcome::Valid
    );
    // Comptime-only `Type` has no runtime representation -> Unknown (never Valid or Refuted!).
    assert_eq!(
        stack.entails(&mut world, &Formula::not_sized(TermId::TYPE), budget),
        QueryOutcome::Unknown
    );

    // ── Matches ──
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::matches(MatchDomain::Type, point_ty, MatchPattern::Head(point_decl)),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::matches(
                MatchDomain::Type,
                point_ty,
                MatchPattern::Head(unsized_decl)
            ),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::matches(
                MatchDomain::Type,
                TermId::U32,
                MatchPattern::Or(vec![
                    MatchPattern::Exact(TermId::I32),
                    MatchPattern::Exact(TermId::U32),
                ])
            ),
            budget
        ),
        QueryOutcome::Valid
    );

    // ── HasTrait: world impl bucket, blanket impl, super-trait closure, named impl isolation ──
    assert_eq!(
        prove_trait_bound(
            &stack,
            &mut world,
            TermId::U32,
            eq_trait,
            ExtraSlice::EMPTY,
            budget
        ),
        QueryOutcome::Valid
    );
    // Named `impl:custom Eq for i32` MUST NOT satisfy global trait bound!
    assert_eq!(
        prove_trait_bound(
            &stack,
            &mut world,
            TermId::I32,
            eq_trait,
            ExtraSlice::EMPTY,
            budget
        ),
        QueryOutcome::Unknown
    );
    // Blanket `impl Once for T`:
    assert_eq!(
        prove_trait_bound(
            &stack,
            &mut world,
            point_ty,
            once_trait,
            ExtraSlice::EMPTY,
            budget
        ),
        QueryOutcome::Valid
    );
    // Super-trait implication: `T :- Ord => T :- Eq`.
    let cp = stack.checkpoint();
    stack.assume_trait(t, ord_trait, ExtraSlice::EMPTY);
    assert_eq!(
        prove_trait_bound(&stack, &mut world, t, eq_trait, ExtraSlice::EMPTY, budget),
        QueryOutcome::Valid
    );
    stack.rollback(cp);

    // EUF congruence into world impl lookup: `T == u32 => T :- Eq`.
    let cp = stack.checkpoint();
    stack.assume(Formula::term_eq(t, TermId::U32));
    assert_eq!(
        prove_trait_bound(&stack, &mut world, t, eq_trait, ExtraSlice::EMPTY, budget),
        QueryOutcome::Valid
    );
    stack.rollback(cp);

    // Verify `PlainPtcWorld` adapter works cleanly over any `semantic_pool::PtcWorld`.
    let mut plain = PlainPtcWorld(&mut world);
    assert_eq!(plain.nominal_kind(point_decl), Some(NominalKind::Struct));
    assert_eq!(
        stack.entails(
            &mut plain,
            &Formula::has_kind(point_ty, TypeKind::Nominal(NominalKind::Struct)),
            budget
        ),
        QueryOutcome::Valid
    );
}

// ── 8. CDCL Case Splitting, Conflict Learning & Deterministic BudgetExhausted ─

#[test]
fn cdcl_case_splitting_conflict_learning_and_budget_exhaustion() {
    let fcu = Fcu::new(1);
    let a = rigid_ty(&fcu, alloc_decl(&fcu, DeclKind::TypeAlias, "A"));
    let b = rigid_ty(&fcu, alloc_decl(&fcu, DeclKind::TypeAlias, "B"));

    let mut world = FcuPtcWorld::new(&fcu);
    let mut stack = LocalPtcStack::new();
    let budget = Budget::default();

    // Case split: `(A == u32 ∨ A == i32) => HasKind(A, Integer)` (Valid),
    // `HasKind(A, Boolean)` (Refuted), `HasKind(A, SignedInteger)` (Unknown).
    let cp = stack.checkpoint();
    stack.assume(Formula::or([
        Formula::term_eq(a, TermId::U32),
        Formula::term_eq(a, TermId::I32),
    ]));
    assert_eq!(
        stack.entails(&mut world, &Formula::has_kind(a, TypeKind::Integer), budget),
        QueryOutcome::Valid
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::has_kind(a, TypeKind::Boolean), budget),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(a, TypeKind::SignedInteger),
            budget
        ),
        QueryOutcome::Unknown
    );
    stack.rollback(cp);

    // Multi-variable CDCL(T) with backtracking + conflict clause learning:
    // `(A == u32 ∨ A == i32) ∧ (B == u32 ∨ B == bool) ∧ (A == B) => (A == u32 ∧ B == u32)`.
    let cp = stack.checkpoint();
    stack.assume(Formula::or([
        Formula::term_eq(a, TermId::U32),
        Formula::term_eq(a, TermId::I32),
    ]));
    stack.assume(Formula::or([
        Formula::term_eq(b, TermId::U32),
        Formula::term_eq(b, TermId::BOOL),
    ]));
    stack.assume(Formula::term_eq(a, b));
    let goal = Formula::and([
        Formula::term_eq(a, TermId::U32),
        Formula::term_eq(b, TermId::U32),
    ]);
    assert_eq!(
        stack.entails(&mut world, &goal, budget),
        QueryOutcome::Valid
    );

    // Deterministic `BudgetExhausted` on step limit (`steps = 1`).
    assert_eq!(
        stack.entails(&mut world, &goal, Budget::new(1, 64)),
        QueryOutcome::BudgetExhausted
    );
    stack.rollback(cp);

    // Deterministic `BudgetExhausted` on depth limit (`max_depth = 0`) for an open split.
    let open_or = Formula::or([
        Formula::term_eq(a, TermId::U32),
        Formula::term_eq(b, TermId::I32),
    ]);
    assert_eq!(
        stack.is_satisfiable(&mut world, &open_or, Budget::new(10_000, 0)),
        QueryOutcome::BudgetExhausted
    );

    // Deterministic S-expression display smoke check (no thread lanes or pointers).
    let atom = Atom::HasKind(TermId::U32, TypeKind::UnsignedInteger);
    assert_eq!(
        format!("{}", AtomDisplay(&fcu.pool, &atom)),
        "(has-kind (primitive u32) unsigned-integer)"
    );
    let f = Formula::implies(Formula::term_eq(a, TermId::U32), Formula::atom(atom));
    let rendered = format!("{}", FormulaDisplay(&fcu.pool, &f));
    assert!(rendered.starts_with("(implies (type-eq "));
    assert!(rendered.ends_with("(has-kind (primitive u32) unsigned-integer))"));
}

// ── 9. Edge Cases: IntCmp(Ne) Split, RuntimeEnv Subtype, Parameterized Traits, Record Fields ─

#[test]
fn edge_cases_int_ne_split_runtime_env_subtype_param_traits_and_records() {
    let fcu = Fcu::new(1);
    let x = rigid_val(&fcu, alloc_decl(&fcu, DeclKind::Const, "x"));
    let t = rigid_ty(&fcu, alloc_decl(&fcu, DeclKind::TypeAlias, "T"));
    let u = rigid_ty(&fcu, alloc_decl(&fcu, DeclKind::TypeAlias, "U"));
    let zero = int_val(&fcu, 0);
    let one = int_val(&fcu, 1);

    let vec_decl = alloc_decl(&fcu, DeclKind::Struct, "Vec");
    let hole0 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Hole {
            index: 0,
            sort: Sort::Runtime,
        },
    );
    let vec_core = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[TermId::U8, hole0],
        },
    );
    let env_a1 = fcu
        .pool
        .intern_env(ThreadId::MAIN, &[RuntimeAtom::local(2, 0)]);
    let env_a2 = fcu
        .pool
        .intern_env(ThreadId::MAIN, &[RuntimeAtom::local(2, 1)]);
    let vec_a1 = TypeRef {
        core: vec_core,
        env: env_a1,
    };
    let vec_a2 = TypeRef {
        core: vec_core,
        env: env_a2,
    };

    let sym_k = fcu.pool.intern_sym(ThreadId::MAIN, "k");
    let rec_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Record(&[(sym_k, TermId::STR)]));

    let conv_trait = alloc_decl(&fcu, DeclKind::Trait, "Into");
    let args_t = fcu.pool.alloc_term_slice(ThreadId::MAIN, &[t]);
    let args_u = fcu.pool.alloc_term_slice(ThreadId::MAIN, &[u]);

    let mut world = FcuPtcWorld::new(&fcu);
    let mut stack = LocalPtcStack::new();
    let budget = Budget::default();

    // `0 <= x <= 1 ∧ x != 0 => x == 1` (exercises CDCL splitting on `IntCmp::Ne`!).
    let cp = stack.checkpoint();
    stack.assume(Formula::int_cmp(CmpOp::Le, zero, x));
    stack.assume(Formula::int_cmp(CmpOp::Le, x, one));
    stack.assume(Formula::int_cmp(CmpOp::Ne, x, zero));
    assert_eq!(
        stack.entails(&mut world, &Formula::int_cmp(CmpOp::Eq, x, one), budget),
        QueryOutcome::Valid
    );
    stack.rollback(cp);

    // Same-core, different-env `Subtype` MUST be Refuted (`Vec<u8, a1> <: Vec<u8, a2>` is false!).
    assert_eq!(
        prove_subtype(&stack, &mut world, vec_a1, vec_a2, budget),
        QueryOutcome::Refuted
    );
    // Same-core, same-env `Subtype` is Valid.
    assert_eq!(
        prove_subtype(&stack, &mut world, vec_a1, vec_a1, budget),
        QueryOutcome::Valid
    );

    // Structural `Record` field type unification.
    let cp = stack.checkpoint();
    stack.assume(Formula::has_field(rec_ty, sym_k, t.some()));
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(t),
            TypeRef::from_closed(TermId::STR),
            budget
        ),
        QueryOutcome::Valid
    );
    stack.rollback(cp);

    // Parameterized trait EUF congruence: `T == U ∧ A :- Into<T> => A :- Into<U>`.
    let cp = stack.checkpoint();
    stack.assume(Formula::term_eq(t, u));
    stack.assume_trait(TermId::U32, conv_trait, args_t);
    assert_eq!(
        prove_trait_bound(&stack, &mut world, TermId::U32, conv_trait, args_u, budget),
        QueryOutcome::Valid
    );
    stack.rollback(cp);
}

// ── Wave 2A: Uniform NormalForm Occurs Check & User-Defined Tuple/List ───────

#[test]
fn wave2a_uniform_injective_nf_occurs_check_and_user_tuple_no_special_role() {
    let fcu = Fcu::new(1);
    let user_box_nf = alloc_decl(&fcu, DeclKind::NormalFormHead, "UserBox");
    let user_tuple_nf = alloc_decl(&fcu, DeclKind::NormalFormHead, "Tuple");
    let user_list_nf = alloc_decl(&fcu, DeclKind::NormalFormHead, "List");
    let opaque_nf = alloc_decl(&fcu, DeclKind::Function, "OpaqueFactory");
    let t_decl = alloc_decl(&fcu, DeclKind::Const, "T");

    let t = rigid_ty(&fcu, t_decl);
    let user_box_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: user_box_nf,
            sort: Sort::Type,
            args: &[t],
        },
    );
    let user_tuple_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: user_tuple_nf,
            sort: Sort::Type,
            args: &[t],
        },
    );
    let user_list_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: user_list_nf,
            sort: Sort::Type,
            args: &[t],
        },
    );
    let opaque_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: opaque_nf,
            sort: Sort::Type,
            args: &[t],
        },
    );

    let mut world = FcuPtcWorld::new(&fcu);
    world.register_injective_normal_form(user_box_nf);

    let stack = LocalPtcStack::new();
    let budget = Budget::default();

    // 1. Any injective declared NormalForm participates uniformly in finite inductive occurs check
    //    (NOT privileged to `NormalFormRole::Tuple`!): `T == UserBox<T>` is Refuted.
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(t),
            TypeRef::from_closed(user_box_t),
            budget
        ),
        QueryOutcome::Refuted
    );
    // Opaque non-declared NF still yields Unknown (no false cycle).
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(t),
            TypeRef::from_closed(opaque_t),
            budget
        ),
        QueryOutcome::Unknown
    );

    // 2. User-defined NF heads named "Tuple" or "List" (NOT registered as canonical
    //    `fcu.protocols.{tuple,list}_nf_decl`) receive `NormalFormRole::Other`, NEVER
    //    `TypeKind::Tuple` or `ComptimeOnly` `List` treatment!
    assert_eq!(
        world.normal_form_role(user_tuple_nf),
        Some(NormalFormRole::Other)
    );
    assert_eq!(
        world.normal_form_role(user_list_nf),
        Some(NormalFormRole::Other)
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::has_kind(user_tuple_t, TypeKind::Tuple),
            budget
        ),
        QueryOutcome::Unknown
    );
    assert_eq!(
        stack.entails(&mut world, &Formula::not_sized(user_list_t), budget),
        QueryOutcome::Unknown
    );
}

#[test]
fn proposal_0017_effect_row_layering_and_inequality_retraction() {
    let fcu = Fcu::new(1);
    let ask_op = alloc_decl(&fcu, DeclKind::EffectOp, "ask");
    let rigid_t_decl = alloc_decl(&fcu, DeclKind::TypeAlias, "T");
    let rigid_u_decl = alloc_decl(&fcu, DeclKind::TypeAlias, "U");
    let t = rigid_ty(&fcu, rigid_t_decl);
    let u = rigid_ty(&fcu, rigid_u_decl);
    let single_tu = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[
                EffectOpRef {
                    decl: ask_op,
                    args: &[t],
                },
                EffectOpRef {
                    decl: ask_op,
                    args: &[u],
                },
            ],
            result: TermId::I32,
        },
    );
    let single_ut = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[
                EffectOpRef {
                    decl: ask_op,
                    args: &[u],
                },
                EffectOpRef {
                    decl: ask_op,
                    args: &[t],
                },
            ],
            result: TermId::I32,
        },
    );
    let single_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[EffectOpRef {
                decl: ask_op,
                args: &[t],
            }],
            result: TermId::I32,
        },
    );
    let inner_u = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[EffectOpRef {
                decl: ask_op,
                args: &[u],
            }],
            result: TermId::I32,
        },
    );
    let stacked_tu = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[EffectOpRef {
                decl: ask_op,
                args: &[t],
            }],
            result: inner_u,
        },
    );

    let mut world = FcuPtcWorld::new(&fcu);
    let mut stack = LocalPtcStack::new();
    let budget = Budget::default();

    // Without assuming `T != U` or `T == U`, neither commutation nor collapsing is valid.
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(single_tu),
            TypeRef::from_closed(single_ut),
            budget
        ),
        QueryOutcome::Unknown
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(stacked_tu),
            TypeRef::from_closed(single_tu),
            budget
        ),
        QueryOutcome::Unknown
    );

    // Under `T != U`, provably distinct ops commute AND `#ask<T> #ask<U> == #[ask<T>, ask<U>]`.
    let cp = stack.checkpoint();
    stack.assume(Formula::type_neq(
        TypeRef::from_closed(t),
        TypeRef::from_closed(u),
    ));
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(single_tu),
            TypeRef::from_closed(single_ut),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(stacked_tu),
            TypeRef::from_closed(single_tu),
            budget
        ),
        QueryOutcome::Valid
    );
    // Retracting `T != U` MUST retract the permutation and equivalence that relied on it!
    stack.rollback(cp);
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(single_tu),
            TypeRef::from_closed(single_ut),
            budget
        ),
        QueryOutcome::Unknown
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(stacked_tu),
            TypeRef::from_closed(single_tu),
            budget
        ),
        QueryOutcome::Unknown
    );

    // Under `T == U`: `#[ask<T>, ask<U>] == #ask<T>`, while `#ask<T> #ask<U>` RETAINS two layers!
    let cp2 = stack.checkpoint();
    stack.assume(Formula::type_eq(
        TypeRef::from_closed(t),
        TypeRef::from_closed(u),
    ));
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(single_tu),
            TypeRef::from_closed(single_t),
            budget
        ),
        QueryOutcome::Valid
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(stacked_tu),
            TypeRef::from_closed(single_tu),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        prove_type_eq(
            &stack,
            &mut world,
            TypeRef::from_closed(stacked_tu),
            TypeRef::from_closed(single_t),
            budget
        ),
        QueryOutcome::Refuted
    );
    // Layered EffectRowSubset: under `T == U`, `#ask<T> #ask<U>` (2 layers) is NOT
    // a subset of `#ask<T>` (1 layer), while `#ask<T>` IS a subset of `#ask<T> #ask<U>`!
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_subset(stacked_tu, single_t),
            budget
        ),
        QueryOutcome::Refuted
    );
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_subset(single_t, stacked_tu),
            budget
        ),
        QueryOutcome::Valid
    );
    stack.rollback(cp2);

    // Without `T != U`, `#ask<T> #ask<U>` is NOT known to be a subset of `#[ask<T>, ask<U>]`;
    // under `T != U` it becomes Valid and retracts back to Unknown on rollback.
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_subset(stacked_tu, single_tu),
            budget
        ),
        QueryOutcome::Unknown
    );
    let cp3 = stack.checkpoint();
    stack.assume(Formula::type_neq(
        TypeRef::from_closed(t),
        TypeRef::from_closed(u),
    ));
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_subset(stacked_tu, single_tu),
            budget
        ),
        QueryOutcome::Valid
    );
    stack.rollback(cp3);
    assert_eq!(
        stack.entails(
            &mut world,
            &Formula::effect_row_subset(stacked_tu, single_tu),
            budget
        ),
        QueryOutcome::Unknown
    );
}
