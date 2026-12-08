//! Tests for two-layer `TypeRef` equality/inequality, capture-avoiding substitution,
//! lazy `compose_env`, and `OpenInstanceKey` canonicalization (DefaultAllocator vs
//! custom ArenaAllocator vs aliasing equivalence classes).

use semantic_pool::*;

#[test]
fn type_ref_equality_strictly_respects_runtime_env() {
    let pool = SemanticPool::new();
    let tid = ThreadId::MAIN;

    let vec_decl = DeclId(100);
    let arena_decl = DeclId(200);
    let arena_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: arena_decl,
            args: &[],
        },
    );
    let hole0 = pool.intern_term(
        tid,
        &TermKey::Hole {
            index: 0,
            sort: Sort::Runtime,
        },
    );

    // Shared core: `Vec<u8, Arena, Hole(0)>`.
    let shared_core = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[TermId::U8, arena_ty, hole0],
        },
    );

    let env_a1 = pool.intern_env(tid, &[RuntimeAtom::local(1, 0)]);
    let env_a2 = pool.intern_env(tid, &[RuntimeAtom::local(1, 1)]);
    let env_a1_dup = pool.intern_env(tid, &[RuntimeAtom::local(1, 0)]);

    let vec_a1 = TypeRef::new(shared_core, env_a1);
    let vec_a2 = TypeRef::new(shared_core, env_a2);
    let vec_a1_again = TypeRef::new(shared_core, env_a1_dup);

    // Same core, different env -> MUST NOT be equal!
    assert_eq!(vec_a1.core, vec_a2.core);
    assert_ne!(vec_a1, vec_a2);
    // Same core, same env -> equal in O(1).
    assert_eq!(vec_a1, vec_a1_again);

    // Default allocator lives in core as `RuntimeGlobal`, so `env == EMPTY`.
    let default_alloc = pool.register_global_runtime(GlobalRuntimeDescriptor {
        owner: DeclId(1),
        field_path: vec![0],
        digest: content_sha256(b"std.mem.DefaultAllocator.default"),
        label: "std.mem.DefaultAllocator.default".into(),
    });
    let default_term = pool.intern_term(tid, &TermKey::RuntimeGlobal(default_alloc));
    let default_vec_core = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[TermId::U8, arena_ty, default_term],
        },
    );
    let default_vec = TypeRef::from_closed(default_vec_core);
    assert!(default_vec.is_closed());
    assert_ne!(default_vec, vec_a1);
}

#[test]
fn capture_avoiding_subst_term_and_lazy_compose_env() {
    let pool = SemanticPool::new();
    let tid = ThreadId::MAIN;

    // Build inner function `fn(Bound(depth=0, idx=0, Type)) -> Tuple(Bound(0, 0), Bound(1, 0))`
    // where Bound(1, 0) refers to an outer binder (depth 0 outside the function).
    let b0 = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let b1 = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 1,
            index: 0,
            sort: Sort::Type,
        },
    );
    let inner_body = pool.intern_term(tid, &TermKey::Tuple(&[b0, b1]));
    let fn_ty = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: TermId::TYPE,
                sort: Sort::Type,
            }],
            result: inner_body,
        },
    );

    // Substitute outer depth 0 with `Pointer(Bound(depth=0, idx=0))` (a free var at outer depth 0).
    // Capture avoidance MUST shift that replacement to `Pointer(Bound(depth=1, idx=0))`
    // inside `fn_ty` so it is NOT captured by `fn_ty`'s own binder!
    let repl = pool.intern_term(tid, &TermKey::Pointer(b0));
    let substituted = subst_term(&pool, tid, fn_ty, 0, &[repl]);

    let expected_shifted_repl = pool.intern_term(tid, &TermKey::Pointer(b1));
    let expected_body = pool.intern_term(tid, &TermKey::Tuple(&[b0, expected_shifted_repl]));
    let expected_fn = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: TermId::TYPE,
                sort: Sort::Type,
            }],
            result: expected_body,
        },
    );
    assert_eq!(substituted, expected_fn);

    // Lazy `compose_env` transforms `env` in O(|env|) without rewriting `core`.
    let env = pool.intern_env(tid, &[RuntimeAtom::bound(0, 0), RuntimeAtom::field(0, 3)]);
    let tr = TypeRef::new(b0, env);
    let composed = compose_type_ref_env(&pool, tid, tr, |atom| match atom.as_entry() {
        RuntimeAtomKind::Bound {
            depth: 0,
            param_index: 0,
        } => RuntimeAtom::local(99, 7),
        _ => atom,
    });
    assert_eq!(composed.core, tr.core);
    assert_eq!(
        pool.env_atoms(composed.env).as_slice(),
        &[RuntimeAtom::local(99, 7), RuntimeAtom::field(0, 3)]
    );
}

#[test]
fn open_instance_key_canonicalization_scenarios_a_b_c() {
    let pool = SemanticPool::new();
    let tid = ThreadId::MAIN;

    let push_decl = DeclId(1000);
    let transfer_decl = DeclId(1001);
    let vec_decl = DeclId(50);
    let default_alloc_ty_decl = DeclId(51);
    let arena_ty_decl = DeclId(52);

    let default_alloc_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: default_alloc_ty_decl,
            args: &[],
        },
    );
    let arena_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: arena_ty_decl,
            args: &[],
        },
    );
    let lift_ptr_arena = {
        let p = pool.intern_term(tid, &TermKey::Pointer(arena_ty));
        pool.intern_term(tid, &TermKey::Lift(p))
    };

    let default_alloc_id = pool.register_global_runtime(GlobalRuntimeDescriptor {
        owner: DeclId(1),
        field_path: vec![0],
        digest: content_sha256(b"std.mem.DefaultAllocator.default"),
        label: "std.mem.DefaultAllocator.default".into(),
    });
    let default_alloc_term = pool.intern_term(tid, &TermKey::RuntimeGlobal(default_alloc_id));

    // ── Scenario A: DefaultAllocator.default preserved verbatim (zero AllocErr!) ──
    let default_vec = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[TermId::U8, default_alloc_ty, default_alloc_term],
        },
    );
    let default_sig = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[
                ParamSpec {
                    ty: pool.intern_term(tid, &TermKey::Pointer(default_vec)),
                    sort: Sort::Runtime,
                },
                ParamSpec {
                    ty: TermId::U8,
                    sort: Sort::Runtime,
                },
            ],
            result: TermId::VOID,
        },
    );

    let res_a = OpenInstanceCanonicalizer::new(&pool, tid).canonicalize(
        push_decl,
        &[
            TypeRef::from_closed(TermId::U8),
            TypeRef::from_closed(default_alloc_ty),
            TypeRef::from_closed(default_alloc_term),
        ],
        &[None, None],
        TypeRef::from_closed(default_sig),
        |_| unreachable!("DefaultAllocator.default must NEVER be abstracted into a Hole"),
    );
    assert_eq!(res_a.call_site_env, RuntimeEnvId::EMPTY);
    assert!(res_a.key.hole_domains.is_empty());
    let decl_args_a = pool.term_slice(res_a.key.decl_inputs);
    assert_eq!(decl_args_a[2], default_alloc_term);

    // ── Scenario B: Custom Arena in 2 different functions -> IDENTICAL OpenInstanceKey ──
    let hole0 = pool.intern_term(
        tid,
        &TermKey::Hole {
            index: 0,
            sort: Sort::Runtime,
        },
    );
    let arena_vec_core = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[TermId::U8, arena_ty, hole0],
        },
    );
    let arena_sig_core = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[
                ParamSpec {
                    ty: pool.intern_term(tid, &TermKey::Pointer(arena_vec_core)),
                    sort: Sort::Runtime,
                },
                ParamSpec {
                    ty: TermId::U8,
                    sort: Sort::Runtime,
                },
            ],
            result: TermId::VOID,
        },
    );

    let env_foo = pool.intern_env(tid, &[RuntimeAtom::local(10, 0)]);
    let env_bar = pool.intern_env(tid, &[RuntimeAtom::local(20, 4)]);

    let res_foo = OpenInstanceCanonicalizer::new(&pool, tid).canonicalize(
        push_decl,
        &[
            TypeRef::from_closed(TermId::U8),
            TypeRef::from_closed(arena_ty),
            TypeRef::new(hole0, env_foo),
        ],
        &[None, None],
        TypeRef::new(arena_sig_core, env_foo),
        |_| TypeRef::from_closed(lift_ptr_arena),
    );
    let res_bar = OpenInstanceCanonicalizer::new(&pool, tid).canonicalize(
        push_decl,
        &[
            TypeRef::from_closed(TermId::U8),
            TypeRef::from_closed(arena_ty),
            TypeRef::new(hole0, env_bar),
        ],
        &[None, None],
        TypeRef::new(arena_sig_core, env_bar),
        |_| TypeRef::from_closed(lift_ptr_arena),
    );

    assert!(res_foo.key.semantic_eq(&res_bar.key, &pool));
    assert_eq!(
        res_foo.key.stable_hash(&pool),
        res_bar.key.stable_hash(&pool)
    );
    assert_eq!(
        pool.term_slice(res_foo.key.hole_domains).as_slice(),
        &[lift_ptr_arena]
    );
    assert_ne!(res_foo.call_site_env, res_bar.call_site_env);
    assert_eq!(
        pool.env_atoms(res_foo.call_site_env).as_slice(),
        &[RuntimeAtom::local(10, 0)]
    );
    assert_eq!(
        pool.env_atoms(res_bar.call_site_env).as_slice(),
        &[RuntimeAtom::local(20, 4)]
    );
    // Distinct from DefaultAllocator key!
    assert!(!res_foo.key.semantic_eq(&res_a.key, &pool));

    // ── Scenario C: Aliasing equivalence classes (a1 == a2 vs a1 != a2) ──
    let hole1 = pool.intern_term(
        tid,
        &TermKey::Hole {
            index: 1,
            sort: Sort::Runtime,
        },
    );
    let transfer_sig_core = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[
                ParamSpec {
                    ty: pool.intern_term(
                        tid,
                        &TermKey::Nominal {
                            decl: vec_decl,
                            args: &[TermId::U8, arena_ty, hole0],
                        },
                    ),
                    sort: Sort::Runtime,
                },
                ParamSpec {
                    ty: pool.intern_term(
                        tid,
                        &TermKey::Nominal {
                            decl: vec_decl,
                            args: &[TermId::U8, arena_ty, hole1],
                        },
                    ),
                    sort: Sort::Runtime,
                },
            ],
            result: TermId::VOID,
        },
    );

    let env_aliased = pool.intern_env(tid, &[RuntimeAtom::local(30, 1), RuntimeAtom::local(30, 1)]);
    let env_distinct =
        pool.intern_env(tid, &[RuntimeAtom::local(30, 1), RuntimeAtom::local(30, 2)]);

    let res_aliased = OpenInstanceCanonicalizer::new(&pool, tid).canonicalize(
        transfer_decl,
        &[],
        &[],
        TypeRef::new(transfer_sig_core, env_aliased),
        |_| TypeRef::from_closed(lift_ptr_arena),
    );
    let res_distinct = OpenInstanceCanonicalizer::new(&pool, tid).canonicalize(
        transfer_decl,
        &[],
        &[],
        TypeRef::new(transfer_sig_core, env_distinct),
        |_| TypeRef::from_closed(lift_ptr_arena),
    );

    assert!(!res_aliased.key.semantic_eq(&res_distinct.key, &pool));
    assert_eq!(pool.term_slice(res_aliased.key.hole_domains).len(), 1);
    assert_eq!(pool.term_slice(res_distinct.key.hole_domains).len(), 2);
    assert_eq!(pool.env_len(res_aliased.call_site_env), 1);
    assert_eq!(pool.env_len(res_distinct.call_site_env), 2);

    // ── Scenario D: Field chaining (ctx.0 & ctx.1 share single Hole(0) root) + caller RigidRuntime ──
    let hole2 = pool.intern_term(
        tid,
        &TermKey::Hole {
            index: 2,
            sort: Sort::Runtime,
        },
    );
    let pair_sig_core = pool.intern_term(
        tid,
        &TermKey::Tuple(&[
            pool.intern_term(
                tid,
                &TermKey::Nominal {
                    decl: vec_decl,
                    args: &[TermId::U8, arena_ty, hole1],
                },
            ),
            pool.intern_term(
                tid,
                &TermKey::Nominal {
                    decl: vec_decl,
                    args: &[TermId::U8, arena_ty, hole2],
                },
            ),
        ]),
    );
    let env_fields_1 = pool.intern_env(
        tid,
        &[
            RuntimeAtom::local(40, 0), // root ctx
            RuntimeAtom::field(0, 0),  // ctx.0
            RuntimeAtom::field(0, 1),  // ctx.1
        ],
    );
    let env_fields_2 = pool.intern_env(
        tid,
        &[
            RuntimeAtom::rigid(DeclId(777)), // caller's rigid runtime param
            RuntimeAtom::field(0, 0),        // param.0
            RuntimeAtom::field(0, 1),        // param.1
        ],
    );

    let res_f1 = OpenInstanceCanonicalizer::new(&pool, tid).canonicalize(
        transfer_decl,
        &[],
        &[],
        TypeRef::new(pair_sig_core, env_fields_1),
        |_| TypeRef::from_closed(lift_ptr_arena),
    );
    let res_f2 = OpenInstanceCanonicalizer::new(&pool, tid).canonicalize(
        transfer_decl,
        &[],
        &[],
        TypeRef::new(pair_sig_core, env_fields_2),
        |_| TypeRef::from_closed(lift_ptr_arena),
    );
    // Both field-derived call sites canonicalize to the EXACT SAME key with 1 root Hole(0)!
    assert!(res_f1.key.semantic_eq(&res_f2.key, &pool));
    assert_eq!(pool.env_len(res_f1.call_site_env), 1);
    assert_eq!(pool.env_len(res_f2.call_site_env), 1);
    assert_eq!(
        pool.env_atoms(res_f2.call_site_env).as_slice(),
        &[RuntimeAtom::rigid(DeclId(777))]
    );
}
