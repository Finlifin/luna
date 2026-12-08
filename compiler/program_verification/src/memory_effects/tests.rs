//! Unit tests for the two-graph verification engine, memory-view algebra,
//! conditional `outcomes`, strict interface visibility boundaries, `&r T`
//! reachability checking, `LayoutStable` enum invalidation, `Drop` cleanup
//! inclusion, and trait `impl` conformance.
use super::*;
use crate::Limits;
use nir::code_interfaces::MethodSignature;
use nir::program::{
    AtomicMemoryEffectKind, CallArgument, ContractBoundary, Enum, Expr, ExprKind as K, Function,
    FunctionDeclaration, FunctionPhase, Implementation, ImplementationPhases, Literal, LocalId,
    MatchArm, MethodContract, OutcomeCase, OutcomeContract, Package, Pattern, Place,
    ReachabilityTarget, SourceRange, Trait, TraitPhase, Variant, VariantShape,
};
use nir::{DeclarationId, Parameter, Primitive as P, Sort, Term};

fn sr(start: u32, end: u32) -> SourceRange {
    SourceRange { start, end }
}

fn decl(local: u32) -> DeclarationId {
    DeclarationId { package: 0, local }
}

fn loc(owner: u32, index: u32) -> LocalId {
    LocalId { owner, index }
}

fn expr(ty: Term, kind: K, source: SourceRange) -> Expr {
    Expr { ty, kind, source }
}

fn ptr_i32() -> Term {
    Term::Pointer(Box::new(Term::Primitive(P::I32)))
}

fn fn_sig(params: Vec<Term>, result: Term) -> Term {
    Term::Function {
        parameters: params
            .into_iter()
            .map(|ty| Parameter {
                sort: Sort::Runtime,
                ty,
            })
            .collect(),
        result: Box::new(result),
    }
}

fn base_function(
    id: DeclarationId,
    name: &str,
    signature: Term,
    parameters: Vec<LocalId>,
    body: Expr,
) -> Function {
    Function {
        interface: FunctionDeclaration {
            source: sr(1, 20),
            phase: FunctionPhase::Runtime,
            inline: false,
            pure: false,
            is_unsafe: false,
            preconditions: vec![],
            postconditions: vec![],
            outcomes: None,
            result_reachability: vec![],
            result_binding: None,
            result_type_binder: None,
            result_guarantees: vec![],
            entry_snapshots: vec![],
            capabilities: vec![],
            requirements: vec![],
            type_parameters: vec![],
            declaration: id,
            name: name.to_string(),
            signature,
            parameters,
            env_parameters: vec![],
            defaults: vec![],
        },
        body,
        runtime_deliveries: Default::default(),
    }
}

fn refcell_of_local(local: LocalId, ty: Term, source: SourceRange) -> Expr {
    expr(
        Term::Primitive(P::MemoryView),
        K::MemoryRefCellView {
            target: Box::new(expr(ty, K::Local(local), source)),
            range: None,
        },
        source,
    )
}

fn effect_atomic(kind: AtomicMemoryEffectKind, view: Option<Expr>, source: SourceRange) -> Expr {
    expr(
        Term::Primitive(P::MemoryEffect),
        K::MemoryEffectAtomic {
            kind,
            view: view.map(Box::new),
            target: None,
        },
        source,
    )
}

#[test]
fn view_algebra_handles_extensional_subset_disjoint_fields_and_intervals() {
    let mut facts = AlgebraFacts::default();
    let i = IndexTerm::Param(1);
    let j = IndexTerm::Param(2);
    let n = IndexTerm::Param(3);
    facts.add_relation(IntRelation::Le(IndexTerm::Const(0), i.clone()));
    facts.add_relation(IntRelation::Lt(i.clone(), n.clone()));
    facts.add_relation(IntRelation::Ne(i.clone(), j.clone()));

    let p0 = ResourceInstanceId::ParamPointee {
        param: 0,
        deref_depth: 1,
    };
    let p1 = ResourceInstanceId::ParamPointee {
        param: 1,
        deref_depth: 1,
    };
    let g1 = GenId(1);
    let g2 = GenId(2);

    // Distinct struct fields are separated; union fields remain Unknown!
    let f0 = ViewIdentity::Grounded {
        instance: p0.clone(),
        generation: g1,
        path: ViewPath::Fields(vec![FieldStep::StructField(0)]),
    };
    let f1 = ViewIdentity::Grounded {
        instance: p0.clone(),
        generation: g1,
        path: ViewPath::Fields(vec![FieldStep::StructField(1)]),
    };
    assert_eq!(view_separated(&f0, &f1, &facts), TriBool::True);
    assert_eq!(view_subset(&f0, &f1, &facts), TriBool::False);

    let u0 = ViewIdentity::Grounded {
        instance: p0.clone(),
        generation: g1,
        path: ViewPath::Fields(vec![FieldStep::UnionField(0)]),
    };
    let u1 = ViewIdentity::Grounded {
        instance: p0.clone(),
        generation: g1,
        path: ViewPath::Fields(vec![FieldStep::UnionField(1)]),
    };
    assert_eq!(view_separated(&u0, &u1, &facts), TriBool::Unknown);

    // Hard Boundary 4: distinct `*T` parameters are NEVER assumed disjoint without `separated`!
    let v_p0 = ViewIdentity::Grounded {
        instance: p0.clone(),
        generation: g1,
        path: ViewPath::Whole,
    };
    let v_p1 = ViewIdentity::Grounded {
        instance: p1.clone(),
        generation: g1,
        path: ViewPath::Whole,
    };
    assert_eq!(view_separated(&v_p0, &v_p1, &facts), TriBool::Unknown);
    facts.add_separated(v_p0.clone(), v_p1.clone());
    assert_eq!(view_separated(&v_p0, &v_p1, &facts), TriBool::True);
    // Subset monotonicity: f0 ⊆ v_p0 and v_p0 ⊥ v_p1 => f0 ⊥ v_p1.
    assert_eq!(view_separated(&f0, &v_p1, &facts), TriBool::True);

    // Element in half-open interval & distinct elements.
    let elem_i = ViewIdentity::Grounded {
        instance: p0.clone(),
        generation: g1,
        path: ViewPath::Element(i.clone()),
    };
    let elem_j = ViewIdentity::Grounded {
        instance: p0.clone(),
        generation: g1,
        path: ViewPath::Element(j.clone()),
    };
    let interval_0_n = ViewIdentity::Grounded {
        instance: p0.clone(),
        generation: g1,
        path: ViewPath::Interval {
            start: IndexTerm::Const(0),
            end: n.clone(),
            inclusive: false,
        },
    };
    assert_eq!(view_subset(&elem_i, &interval_0_n, &facts), TriBool::True);
    assert_eq!(view_separated(&elem_i, &elem_j, &facts), TriBool::True);

    // Distinct generations (`g1 != g2`) are separated and not subsets.
    let v_p0_g2 = ViewIdentity::Grounded {
        instance: p0,
        generation: g2,
        path: ViewPath::Whole,
    };
    assert_eq!(view_subset(&v_p0, &v_p0_g2, &facts), TriBool::False);
    assert_eq!(view_separated(&v_p0, &v_p0_g2, &facts), TriBool::True);

    // S-expression Display sanity check.
    let rendered = format!("{v_p0}");
    assert!(
        rendered.starts_with('(') && rendered.ends_with(')'),
        "{rendered}"
    );
}

#[test]
fn unconditional_outcomes_rejects_undeclared_write_and_accepts_declared_modify() {
    let p_local = loc(1, 0);
    let write_body = expr(
        Term::Primitive(P::Void),
        K::WritePointer {
            pointer: Box::new(expr(ptr_i32(), K::Local(p_local), sr(10, 16))),
            value: Box::new(expr(
                Term::Primitive(P::I32),
                K::Literal(Literal::SignedInteger(0)),
                sr(19, 20),
            )),
        },
        sr(10, 20),
    );

    // 1. Declaring only `read(target)` rejects actual write with E7301.
    let mut bad_fn = base_function(
        decl(1),
        "wrong_read_only",
        fn_sig(vec![ptr_i32()], Term::Primitive(P::Void)),
        vec![p_local],
        write_body.clone(),
    );
    bad_fn.interface.outcomes = Some(OutcomeContract::Unconditional {
        effect: effect_atomic(
            AtomicMemoryEffectKind::Read,
            Some(refcell_of_local(p_local, ptr_i32(), sr(5, 9))),
            sr(5, 9),
        ),
        source: sr(5, 9),
    });
    let mut pkg = Package::default();
    pkg.functions.push(bad_fn);
    pkg.contract_boundaries
        .insert(decl(1), ContractBoundary::Public);

    let err = verify_package(&pkg, &mut Limits::default()).unwrap_err();
    assert_eq!(err.error_code(), 7301, "expected E7301, got: {err}");

    // 2. Declaring `write(target)` accepts cleanly.
    pkg.functions[0].interface.outcomes = Some(OutcomeContract::Unconditional {
        effect: effect_atomic(
            AtomicMemoryEffectKind::Write,
            Some(refcell_of_local(p_local, ptr_i32(), sr(5, 9))),
            sr(5, 9),
        ),
        source: sr(5, 9),
    });
    let report = verify_package(&pkg, &mut Limits::default()).expect("declared write should pass");
    assert!(report.summaries[&decl(1)].is_precise);
    assert!(!report.summaries[&decl(1)].is_read_only);
}

#[test]
fn conditional_outcomes_selects_true_arm_and_rejects_kill_on_else_arm() {
    // Callee: `fn maybe_kill(p: *i32, keep: bool)`
    // outcomes:
    //   case:fast keep => read(p),
    //   case:slow else => kill(p)
    let p_param = loc(1, 0);
    let keep_param = loc(1, 1);
    let callee_body = expr(
        Term::Primitive(P::Void),
        K::If {
            condition: Box::new(expr(
                Term::Primitive(P::Bool),
                K::Local(keep_param),
                sr(10, 14),
            )),
            then_branch: Box::new(expr(
                Term::Primitive(P::Void),
                K::Discard(Box::new(expr(
                    Term::Primitive(P::I32),
                    K::ReadPointer(Box::new(expr(ptr_i32(), K::Local(p_param), sr(16, 18)))),
                    sr(16, 20),
                ))),
                sr(16, 20),
            )),
            else_branch: None,
        },
        sr(10, 22),
    );
    let mut callee = base_function(
        decl(1),
        "maybe_kill",
        fn_sig(
            vec![ptr_i32(), Term::Primitive(P::Bool)],
            Term::Primitive(P::Void),
        ),
        vec![p_param, keep_param],
        callee_body,
    );
    callee.interface.outcomes = Some(OutcomeContract::Conditional {
        cases: vec![
            OutcomeCase {
                label: Some("fast".into()),
                condition: Some(expr(
                    Term::Primitive(P::Bool),
                    K::Local(keep_param),
                    sr(2, 6),
                )),
                effect: effect_atomic(
                    AtomicMemoryEffectKind::Read,
                    Some(refcell_of_local(p_param, ptr_i32(), sr(7, 9))),
                    sr(7, 9),
                ),
                source: sr(2, 9),
            },
            OutcomeCase {
                label: Some("slow".into()),
                condition: None,
                effect: effect_atomic(
                    AtomicMemoryEffectKind::Kill,
                    Some(refcell_of_local(p_param, ptr_i32(), sr(10, 12))),
                    sr(10, 12),
                ),
                source: sr(10, 12),
            },
        ],
        source: sr(2, 12),
    });

    // Helper builder for a caller calling `maybe_kill(p, flag)` then reading `p.*`.
    let build_caller = |id: DeclarationId, name: &str, flag_expr: Expr| -> Function {
        let cp = loc(id.local, 0);
        let call = expr(
            Term::Primitive(P::Void),
            K::Call {
                callee: Box::new(expr(
                    callee.interface.signature.clone(),
                    K::Function(decl(1)),
                    sr(30, 40),
                )),
                arguments: vec![
                    CallArgument {
                        passing: Default::default(),
                        parameter: 0,
                        value: expr(ptr_i32(), K::Local(cp), sr(41, 42)),
                        is_default: false,
                    },
                    CallArgument {
                        passing: Default::default(),
                        parameter: 1,
                        value: flag_expr,
                        is_default: false,
                    },
                ],
                parameter_bindings: vec![p_param, keep_param],
                env_arguments: vec![],
            },
            sr(30, 46),
        );
        let read_after = expr(
            Term::Primitive(P::I32),
            K::ReadPointer(Box::new(expr(ptr_i32(), K::Local(cp), sr(50, 52)))),
            sr(50, 54),
        );
        let body = expr(
            Term::Primitive(P::I32),
            K::Block {
                statements: vec![call],
                result: Some(Box::new(read_after)),
            },
            sr(30, 55),
        );
        base_function(
            id,
            name,
            fn_sig(vec![ptr_i32()], Term::Primitive(P::I32)),
            vec![cp],
            body,
        )
    };

    // Caller A passes `true` -> selects `case:fast` (read only) -> read after succeeds!
    let caller_ok = build_caller(
        decl(2),
        "caller_fast",
        expr(
            Term::Primitive(P::Bool),
            K::Literal(Literal::Bool(true)),
            sr(43, 47),
        ),
    );
    let mut pkg = Package::default();
    pkg.functions.push(callee.clone());
    pkg.functions.push(caller_ok);
    pkg.contract_boundaries
        .insert(decl(1), ContractBoundary::Public);
    verify_package(&pkg, &mut Limits::default()).expect("fast arm should preserve pointer");

    // Caller B passes `false` -> selects `case:slow` (kill) -> read after rejected E7302 with `case:slow`!
    let caller_bad = build_caller(
        decl(3),
        "caller_slow",
        expr(
            Term::Primitive(P::Bool),
            K::Literal(Literal::Bool(false)),
            sr(43, 48),
        ),
    );
    pkg.functions.push(caller_bad);
    let err = verify_package(&pkg, &mut Limits::default()).unwrap_err();
    assert_eq!(
        err.error_code(),
        7302,
        "expected E7302 use-after-kill, got: {err}"
    );
    assert!(
        err.message.contains("case:slow"),
        "expected case:slow label in causal chain, got: {err}"
    );
}

#[test]
fn enum_overwrite_invalidates_layout_stable_payload_pointer_but_scalar_write_preserves_alive() {
    let enum_decl = decl(100);
    let enum_ty = Term::Nominal {
        declaration: enum_decl,
        arguments: vec![],
    };
    let mut pkg = Package::default();
    pkg.enums.push(Enum {
        is_intrinsic: false,
        parameter_types: vec![],
        capabilities: vec![],
        requirements: vec![],
        type_parameters: vec![],
        declaration: enum_decl,
        name: "Value".into(),
        groups: vec![],
        variants: vec![
            Variant {
                name: "num".into(),
                shape: VariantShape::Tuple,
                fields: vec![Term::Primitive(P::I32)],
            },
            Variant {
                name: "flag".into(),
                shape: VariantShape::Tuple,
                fields: vec![Term::Primitive(P::Bool)],
            },
        ],
        encoding: None,
        symbol_encoding: None,
    });

    // var v = Value.num(42);
    // let p = v match { .num(n) => n.ref, .flag(_) => return };
    // v = Value.flag(true);  // write(v'cell) invalidates LayoutStable p!
    // p.*                    // rejected E7303!
    let v_loc = loc(1, 0);
    let n_loc = loc(1, 1);
    let p_loc = loc(1, 2);

    let init_v = expr(
        Term::Primitive(P::Void),
        K::Let {
            binding: v_loc,
            value: Box::new(expr(
                enum_ty.clone(),
                K::Variant {
                    declaration: enum_decl,
                    index: 0,
                    fields: vec![expr(
                        Term::Primitive(P::I32),
                        K::Literal(Literal::SignedInteger(42)),
                        sr(10, 12),
                    )],
                },
                sr(5, 13),
            )),
        },
        sr(1, 14),
    );
    let match_p = expr(
        Term::Primitive(P::Void),
        K::Let {
            binding: p_loc,
            value: Box::new(expr(
                ptr_i32(),
                K::Match {
                    value: Box::new(expr(enum_ty.clone(), K::Local(v_loc), sr(20, 21))),
                    arms: vec![MatchArm {
                        pattern: Pattern::Variant {
                            declaration: enum_decl,
                            index: 0,
                            fields: vec![Pattern::Binding {
                                binding: n_loc,
                                inner: Box::new(Pattern::Wild),
                            }],
                        },
                        guard: None,
                        body: expr(
                            ptr_i32(),
                            K::AddressOf(Box::new(expr(
                                Term::Primitive(P::I32),
                                K::Local(n_loc),
                                sr(25, 26),
                            ))),
                            sr(25, 30),
                        ),
                    }],
                },
                sr(20, 35),
            )),
        },
        sr(18, 36),
    );
    let overwrite_v = expr(
        Term::Primitive(P::Void),
        K::Assign {
            place: Place {
                root: v_loc,
                fields: vec![],
            },
            value: Box::new(expr(
                enum_ty.clone(),
                K::Variant {
                    declaration: enum_decl,
                    index: 1,
                    fields: vec![expr(
                        Term::Primitive(P::Bool),
                        K::Literal(Literal::Bool(true)),
                        sr(45, 49),
                    )],
                },
                sr(40, 50),
            )),
        },
        sr(38, 51),
    );
    let deref_p = expr(
        Term::Primitive(P::I32),
        K::ReadPointer(Box::new(expr(ptr_i32(), K::Local(p_loc), sr(55, 56)))),
        sr(55, 58),
    );
    let body = expr(
        Term::Primitive(P::I32),
        K::Block {
            statements: vec![init_v, match_p, overwrite_v],
            result: Some(Box::new(deref_p)),
        },
        sr(1, 60),
    );
    pkg.functions.push(base_function(
        decl(1),
        "bad_enum_overwrite",
        fn_sig(vec![], Term::Primitive(P::I32)),
        vec![],
        body,
    ));

    let err = verify_package(&pkg, &mut Limits::default()).unwrap_err();
    assert_eq!(
        err.error_code(),
        7303,
        "expected E7303 LayoutInvalidated, got: {err}"
    );

    // Now test ordinary scalar overwrite: `var x = 42; let p = x.ref; x = 99; p.*` -> ACCEPTED!
    let x_loc = loc(2, 0);
    let sp_loc = loc(2, 1);
    let scalar_body = expr(
        Term::Primitive(P::I32),
        K::Block {
            statements: vec![
                expr(
                    Term::Primitive(P::Void),
                    K::Let {
                        binding: x_loc,
                        value: Box::new(expr(
                            Term::Primitive(P::I32),
                            K::Literal(Literal::SignedInteger(42)),
                            sr(1, 3),
                        )),
                    },
                    sr(1, 4),
                ),
                expr(
                    Term::Primitive(P::Void),
                    K::Let {
                        binding: sp_loc,
                        value: Box::new(expr(
                            ptr_i32(),
                            K::AddressOf(Box::new(expr(
                                Term::Primitive(P::I32),
                                K::Local(x_loc),
                                sr(5, 6),
                            ))),
                            sr(5, 10),
                        )),
                    },
                    sr(5, 11),
                ),
                expr(
                    Term::Primitive(P::Void),
                    K::Assign {
                        place: Place {
                            root: x_loc,
                            fields: vec![],
                        },
                        value: Box::new(expr(
                            Term::Primitive(P::I32),
                            K::Literal(Literal::SignedInteger(99)),
                            sr(12, 14),
                        )),
                    },
                    sr(12, 15),
                ),
            ],
            result: Some(Box::new(expr(
                Term::Primitive(P::I32),
                K::ReadPointer(Box::new(expr(ptr_i32(), K::Local(sp_loc), sr(16, 17)))),
                sr(16, 19),
            ))),
        },
        sr(1, 20),
    );
    let mut scalar_pkg = Package::default();
    scalar_pkg.functions.push(base_function(
        decl(2),
        "scalar_overwrite_ok",
        fn_sig(vec![], Term::Primitive(P::I32)),
        vec![],
        scalar_body,
    ));
    verify_package(&scalar_pkg, &mut Limits::default())
        .expect("ordinary scalar overwrite should preserve Alive pointer");
}

#[test]
fn strict_public_boundary_rejects_omitted_return_reachability_with_fix_it_while_private_infers() {
    // `fn pick(a: *i32, b: *i32, cond: bool) -> *i32 { if cond { a } else { b } }`
    let a = loc(1, 0);
    let b = loc(1, 1);
    let cond = loc(1, 2);
    let body = expr(
        ptr_i32(),
        K::If {
            condition: Box::new(expr(Term::Primitive(P::Bool), K::Local(cond), sr(10, 14))),
            then_branch: Box::new(expr(ptr_i32(), K::Local(a), sr(16, 17))),
            else_branch: Some(Box::new(expr(ptr_i32(), K::Local(b), sr(20, 21)))),
        },
        sr(10, 22),
    );
    let func = base_function(
        decl(1),
        "pick",
        fn_sig(
            vec![ptr_i32(), ptr_i32(), Term::Primitive(P::Bool)],
            ptr_i32(),
        ),
        vec![a, b, cond],
        body,
    );

    // 1. As `Private`: body-inferred return reachability succeeds automatically!
    let mut priv_pkg = Package::default();
    priv_pkg.functions.push(func.clone());
    let priv_rep =
        verify_package(&priv_pkg, &mut Limits::default()).expect("private fn should infer");
    assert_eq!(priv_rep.summaries[&decl(1)].return_deps.len(), 2);

    // 2. As `Public` WITHOUT `&a &b`: strictly rejected E7304 with actionable fix-it!
    let mut pub_pkg = Package::default();
    pub_pkg.functions.push(func.clone());
    pub_pkg
        .contract_boundaries
        .insert(decl(1), ContractBoundary::Public);
    let err = verify_package(&pub_pkg, &mut Limits::default()).unwrap_err();
    assert_eq!(err.error_code(), 7304, "expected E7304, got: {err}");
    let fix = err.fix_it.as_deref().unwrap_or("");
    assert!(
        fix.contains("&arg0") && fix.contains("&arg1"),
        "expected actionable fix-it mentioning both params, got: {fix}"
    );

    // 3. As `Public` WITH explicit `&a &b`: succeeds!
    pub_pkg.functions[0].interface.result_reachability = vec![
        ReachabilityTarget {
            view: refcell_of_local(a, ptr_i32(), sr(2, 4)),
            source: sr(2, 4),
        },
        ReachabilityTarget {
            view: refcell_of_local(b, ptr_i32(), sr(5, 7)),
            source: sr(5, 7),
        },
    ];
    verify_package(&pub_pkg, &mut Limits::default()).expect("explicit &a &b pub fn should pass");
}

#[test]
fn local_assert_reachability_and_local_escape_checks() {
    // 1. Local `let p: &a *i32 = b;` rejected with E7305.
    let a = loc(1, 0);
    let b = loc(1, 1);
    let p = loc(1, 2);
    let bad_local_reach = expr(
        Term::Primitive(P::Void),
        K::Block {
            statements: vec![expr(
                Term::Primitive(P::Void),
                K::Let {
                    binding: p,
                    value: Box::new(expr(
                        ptr_i32(),
                        K::AssertReachability {
                            value: Box::new(expr(ptr_i32(), K::Local(b), sr(10, 11))),
                            targets: vec![refcell_of_local(a, ptr_i32(), sr(6, 8))],
                        },
                        sr(5, 12),
                    )),
                },
                sr(5, 12),
            )],
            result: None,
        },
        sr(1, 15),
    );
    let mut pkg = Package::default();
    pkg.functions.push(base_function(
        decl(1),
        "bad_local_reach",
        fn_sig(vec![ptr_i32(), ptr_i32()], Term::Primitive(P::Void)),
        vec![a, b],
        bad_local_reach,
    ));
    let err = verify_package(&pkg, &mut Limits::default()).unwrap_err();
    assert_eq!(err.error_code(), 7305, "expected E7305, got: {err}");

    // 2. Returning `local.ref` rejected with E7306!
    let l = loc(2, 0);
    let escape_body = expr(
        ptr_i32(),
        K::Block {
            statements: vec![expr(
                Term::Primitive(P::Void),
                K::Let {
                    binding: l,
                    value: Box::new(expr(
                        Term::Primitive(P::I32),
                        K::Literal(Literal::SignedInteger(23)),
                        sr(1, 3),
                    )),
                },
                sr(1, 4),
            )],
            result: Some(Box::new(expr(
                ptr_i32(),
                K::AddressOf(Box::new(expr(
                    Term::Primitive(P::I32),
                    K::Local(l),
                    sr(5, 6),
                ))),
                sr(5, 10),
            ))),
        },
        sr(1, 12),
    );
    let mut esc_pkg = Package::default();
    esc_pkg.functions.push(base_function(
        decl(2),
        "escape_address",
        fn_sig(vec![], ptr_i32()),
        vec![],
        escape_body,
    ));
    let err = verify_package(&esc_pkg, &mut Limits::default()).unwrap_err();
    assert_eq!(
        err.error_code(),
        7306,
        "expected E7306 local escape, got: {err}"
    );
}

#[test]
fn implicit_drop_cleanup_effects_count_against_declared_outcomes() {
    // `struct Trace {}` with `impl Drop for Trace { fn drop(*self) where outcomes system() {} }`
    // `pub fn quiet_body() where outcomes empty_effect() { let v = Trace {}; }`
    // MUST be rejected E7301 because implicit `Drop` performs `system()`!
    let drop_trait_id = decl(10);
    let drop_method_id = decl(11);
    let trace_struct_id = decl(12);
    let drop_impl_fn_id = decl(13);
    let quiet_fn_id = decl(14);
    let trace_ty = Term::Nominal {
        declaration: trace_struct_id,
        arguments: vec![],
    };

    let mut pkg = Package::default();
    pkg.traits.push(Trait {
        parameter_types: vec![],
        capabilities: vec![],
        requirements: vec![],
        comptime_only: false,
        self_parameter: decl(90),
        type_parameters: vec![],
        declaration: drop_trait_id,
        name: "Drop".into(),
        associated: vec![],
        parents: vec![],
        methods: vec![MethodContract {
            source: sr(1, 5),
            phase: TraitPhase::Runtime,
            is_quote: false,
            is_optional: false,
            pure: false,
            is_unsafe: false,
            is_spec: false,
            type_arguments: vec![],
            type_parameters: vec![],
            capabilities: vec![],
            requirements: vec![],
            declaration: drop_method_id,
            name: "drop".into(),
            signature: MethodSignature::Callable(fn_sig(
                vec![Term::Pointer(Box::new(trace_ty.clone()))],
                Term::Primitive(P::Void),
            )),
            parameter_bindings: vec![loc(11, 0)],
            by_value_receiver: false,
            by_reference_receiver: true,
            program: Default::default(),
            default: None,
        }],
    });
    pkg.implementations.push(Implementation {
        phases: ImplementationPhases::default(),
        parameter_types: vec![],
        associated: vec![],
        associated_initializers: vec![],
        interface_arguments: vec![],
        capabilities: vec![],
        type_parameters: vec![],
        requirements: vec![],
        declaration: decl(15),
        subject: trace_ty.clone(),
        interface: Some(drop_trait_id),
        methods: vec![("drop".into(), drop_impl_fn_id)],
    });
    let mut drop_fn = base_function(
        drop_impl_fn_id,
        "drop",
        fn_sig(
            vec![Term::Pointer(Box::new(trace_ty.clone()))],
            Term::Primitive(P::Void),
        ),
        vec![loc(13, 0)],
        expr(Term::Primitive(P::Void), K::Unit, sr(20, 22)),
    );
    drop_fn.interface.outcomes = Some(OutcomeContract::Unconditional {
        effect: effect_atomic(AtomicMemoryEffectKind::System, None, sr(18, 20)),
        source: sr(18, 20),
    });

    let v_loc = loc(14, 0);
    let quiet_body = expr(
        Term::Primitive(P::Void),
        K::Block {
            statements: vec![expr(
                Term::Primitive(P::Void),
                K::Let {
                    binding: v_loc,
                    value: Box::new(expr(
                        trace_ty,
                        K::Record {
                            declaration: trace_struct_id,
                            fields: vec![],
                        },
                        sr(30, 38),
                    )),
                },
                sr(28, 39),
            )],
            result: None,
        },
        sr(26, 42),
    );
    let mut quiet_fn = base_function(
        quiet_fn_id,
        "quiet_body",
        fn_sig(vec![], Term::Primitive(P::Void)),
        vec![],
        quiet_body,
    );
    quiet_fn.interface.outcomes = Some(OutcomeContract::Unconditional {
        effect: effect_atomic(AtomicMemoryEffectKind::Empty, None, sr(25, 27)),
        source: sr(25, 27),
    });
    pkg.functions.push(drop_fn);
    pkg.functions.push(quiet_fn);
    pkg.contract_boundaries
        .insert(quiet_fn_id, ContractBoundary::Public);

    let err = verify_package(&pkg, &mut Limits::default()).unwrap_err();
    assert_eq!(
        err.error_code(),
        7301,
        "expected E7301 from implicit Drop system(), got: {err}"
    );
    assert!(err.message.contains("Drop"), "{err}");
}

#[test]
fn trait_impl_exceeding_trait_outcomes_is_rejected_e7308() {
    let tr_id = decl(20);
    let m_id = decl(21);
    let impl_fn_id = decl(22);
    let s_id = decl(23);
    let s_ty = Term::Nominal {
        declaration: s_id,
        arguments: vec![],
    };
    let trait_p = loc(21, 0);
    let impl_p = loc(22, 0);

    let mut tr_program = nir::contracts::ProgramContract::default();
    tr_program.outcomes = Some(OutcomeContract::Unconditional {
        effect: effect_atomic(
            AtomicMemoryEffectKind::Read,
            Some(refcell_of_local(trait_p, ptr_i32(), sr(2, 4))),
            sr(2, 4),
        ),
        source: sr(2, 4),
    });

    let mut pkg = Package::default();
    pkg.traits.push(Trait {
        parameter_types: vec![],
        capabilities: vec![],
        requirements: vec![],
        comptime_only: false,
        self_parameter: decl(91),
        type_parameters: vec![],
        declaration: tr_id,
        name: "Reader".into(),
        associated: vec![],
        parents: vec![],
        methods: vec![MethodContract {
            source: sr(1, 6),
            phase: TraitPhase::Runtime,
            is_quote: false,
            is_optional: false,
            pure: false,
            is_unsafe: false,
            is_spec: false,
            type_arguments: vec![],
            type_parameters: vec![],
            capabilities: vec![],
            requirements: vec![],
            declaration: m_id,
            name: "inspect".into(),
            signature: MethodSignature::Callable(fn_sig(vec![ptr_i32()], Term::Primitive(P::Void))),
            parameter_bindings: vec![trait_p],
            by_value_receiver: false,
            by_reference_receiver: false,
            program: tr_program,
            default: None,
        }],
    });
    pkg.implementations.push(Implementation {
        phases: ImplementationPhases::default(),
        parameter_types: vec![],
        associated: vec![],
        associated_initializers: vec![],
        interface_arguments: vec![],
        capabilities: vec![],
        type_parameters: vec![],
        requirements: vec![],
        declaration: decl(24),
        subject: s_ty,
        interface: Some(tr_id),
        methods: vec![("inspect".into(), impl_fn_id)],
    });

    // Impl declares `write(p)` which exceeds trait's `read(p)`!
    let mut impl_fn = base_function(
        impl_fn_id,
        "inspect",
        fn_sig(vec![ptr_i32()], Term::Primitive(P::Void)),
        vec![impl_p],
        expr(Term::Primitive(P::Void), K::Unit, sr(15, 17)),
    );
    impl_fn.interface.outcomes = Some(OutcomeContract::Unconditional {
        effect: effect_atomic(
            AtomicMemoryEffectKind::Write,
            Some(refcell_of_local(impl_p, ptr_i32(), sr(12, 14))),
            sr(12, 14),
        ),
        source: sr(12, 14),
    });
    pkg.functions.push(impl_fn);
    pkg.contract_boundaries
        .insert(impl_fn_id, ContractBoundary::TraitMethod);

    let err = verify_package(&pkg, &mut Limits::default()).unwrap_err();
    assert_eq!(
        err.error_code(),
        7308,
        "expected E7308 trait violation, got: {err}"
    );
}

#[test]
fn move_preserves_owned_heap_while_kill_invalidates_g0_and_loop_recency_stabilizes() {
    let mut gr = two_graph::ResourceGraph::default();
    let v1 = ResourceInstanceId::LocalSlot(loc(1, 0));
    let v2 = ResourceInstanceId::LocalSlot(loc(1, 1));
    let heap = ResourceInstanceId::AllocSite {
        site: sr(10, 20),
        recency: Recency::Current,
    };
    let g_heap = gr.insert_alive(
        heap.clone(),
        nir::program::MemoryRootKind::Heap,
        Cardinality::Singleton,
        false,
        sr(10, 20),
        "vec.buffer()",
    );
    gr.insert_alive(
        v1.clone(),
        nir::program::MemoryRootKind::Local,
        Cardinality::Singleton,
        false,
        sr(10, 20),
        "v1",
    );
    gr.insert_alive(
        v2.clone(),
        nir::program::MemoryRootKind::Local,
        Cardinality::Singleton,
        false,
        sr(22, 30),
        "v2",
    );
    gr.nodes.get_mut(&v1).unwrap().owns.insert(heap.clone());

    // 1. Move `v1 -> v2`: transfers `owns` without killing heap (`g_heap` stays Alive!).
    gr.move_ownership(&v1, Some(&v2), sr(22, 30));
    assert!(gr.nodes[&heap].liveness.is_alive());
    assert!(gr.nodes[&v2].owns.contains(&heap));
    assert!(!gr.nodes[&v1].owns.contains(&heap));

    // 2. Kill `heap` (e.g. realloc): kills `g_heap`, then allocates next gen `g1 != g_heap`!
    let killed = gr.kill_subtree(
        &heap,
        KillProvenance::new(sr(40, 50), "realloc", Some("need_realloc".into())),
    );
    assert_eq!(killed, vec![(heap.clone(), g_heap)]);
    assert!(!gr.nodes[&heap].liveness.is_alive());
    let g1 = gr.allocate_next_gen(&heap);
    assert_ne!(g1, g_heap);
    assert!(gr.nodes[&heap].liveness.is_alive());

    // 3. Loop 1-step recency abstraction converges cleanly without error.
    let loop_body = expr(
        Term::Primitive(P::Void),
        K::Loop {
            identity: loc(5, 0),
            body: Box::new(expr(Term::Primitive(P::Void), K::Unit, sr(60, 62))),
        },
        sr(58, 65),
    );
    let mut pkg = Package::default();
    pkg.functions.push(base_function(
        decl(50),
        "bounded_loop",
        fn_sig(vec![], Term::Primitive(P::Void)),
        vec![],
        loop_body,
    ));
    verify_package(&pkg, &mut Limits::default()).expect("loop recency should converge cleanly");
}

#[test]
fn undeclared_connects_effect_is_rejected_e7301() {
    // Helper declares `connect(a'refcell, b'refcell)`, while caller declares only `empty()`.
    let helper_id = decl(60);
    let caller_id = decl(61);
    let hp0 = loc(60, 0);
    let hp1 = loc(60, 1);
    let cp0 = loc(61, 0);
    let cp1 = loc(61, 1);

    let mut helper = base_function(
        helper_id,
        "link_nodes",
        fn_sig(vec![ptr_i32(), ptr_i32()], Term::Primitive(P::Void)),
        vec![hp0, hp1],
        expr(Term::Primitive(P::Void), K::Unit, sr(5, 7)),
    );
    helper.interface.outcomes = Some(OutcomeContract::Unconditional {
        effect: expr(
            Term::Primitive(P::MemoryEffect),
            K::MemoryEffectAtomic {
                kind: AtomicMemoryEffectKind::Connect,
                view: Some(Box::new(refcell_of_local(hp0, ptr_i32(), sr(2, 4)))),
                target: Some(Box::new(refcell_of_local(hp1, ptr_i32(), sr(2, 4)))),
            },
            sr(2, 4),
        ),
        source: sr(2, 4),
    });

    let call_helper = expr(
        Term::Primitive(P::Void),
        K::Call {
            callee: Box::new(expr(
                helper.interface.signature.clone(),
                K::Function(helper_id),
                sr(15, 20),
            )),
            arguments: vec![
                CallArgument {
                    passing: Default::default(),
                    parameter: 0,
                    value: expr(ptr_i32(), K::Local(cp0), sr(21, 22)),
                    is_default: false,
                },
                CallArgument {
                    passing: Default::default(),
                    parameter: 1,
                    value: expr(ptr_i32(), K::Local(cp1), sr(23, 24)),
                    is_default: false,
                },
            ],
            env_arguments: vec![],
            parameter_bindings: vec![],
        },
        sr(15, 25),
    );
    let mut caller = base_function(
        caller_id,
        "caller_hides_connect",
        fn_sig(vec![ptr_i32(), ptr_i32()], Term::Primitive(P::Void)),
        vec![cp0, cp1],
        call_helper,
    );
    caller.interface.outcomes = Some(OutcomeContract::Unconditional {
        effect: effect_atomic(AtomicMemoryEffectKind::Empty, None, sr(12, 14)),
        source: sr(12, 14),
    });

    let mut pkg = Package::default();
    pkg.functions.push(helper);
    pkg.functions.push(caller);
    pkg.contract_boundaries
        .insert(helper_id, ContractBoundary::Public);
    pkg.contract_boundaries
        .insert(caller_id, ContractBoundary::Public);

    let err = verify_package(&pkg, &mut Limits::default()).unwrap_err();
    assert_eq!(
        err.error_code(),
        7301,
        "expected E7301 for undeclared connect effect, got: {err}"
    );
    assert!(
        err.message.contains("connect"),
        "expected connect diagnostic, got: {err}"
    );
}

#[test]
fn conditional_trait_outcomes_and_omitted_impl_outcomes_are_checked_e7308() {
    let tr_id = decl(70);
    let m_id = decl(71);
    let impl_fn_id = decl(72);
    let s_id = decl(73);
    let s_ty = Term::Nominal {
        declaration: s_id,
        arguments: vec![],
    };
    let trait_p = loc(71, 0);
    let impl_p = loc(72, 0);

    // Trait declares conditional `outcomes`: `case:ok -> read(p'refcell)`.
    let mut tr_program = nir::contracts::ProgramContract::default();
    tr_program.outcomes = Some(OutcomeContract::Conditional {
        cases: vec![OutcomeCase {
            label: Some("ok".into()),
            condition: Some(expr(
                Term::Primitive(P::Bool),
                K::Literal(Literal::Bool(true)),
                sr(2, 4),
            )),
            effect: effect_atomic(
                AtomicMemoryEffectKind::Read,
                Some(refcell_of_local(trait_p, ptr_i32(), sr(2, 4))),
                sr(2, 4),
            ),
            source: sr(2, 4),
        }],
        source: sr(2, 4),
    });

    let mut pkg = Package::default();
    pkg.traits.push(Trait {
        parameter_types: vec![],
        capabilities: vec![],
        requirements: vec![],
        comptime_only: false,
        self_parameter: decl(92),
        type_parameters: vec![],
        declaration: tr_id,
        name: "CondReader".into(),
        associated: vec![],
        parents: vec![],
        methods: vec![MethodContract {
            source: sr(1, 6),
            phase: TraitPhase::Runtime,
            is_quote: false,
            is_optional: false,
            pure: false,
            is_unsafe: false,
            is_spec: false,
            type_arguments: vec![],
            type_parameters: vec![],
            capabilities: vec![],
            requirements: vec![],
            declaration: m_id,
            name: "peek".into(),
            signature: MethodSignature::Callable(fn_sig(vec![ptr_i32()], Term::Primitive(P::Void))),
            parameter_bindings: vec![trait_p],
            by_value_receiver: false,
            by_reference_receiver: false,
            program: tr_program,
            default: None,
        }],
    });
    pkg.implementations.push(Implementation {
        phases: ImplementationPhases::default(),
        parameter_types: vec![],
        associated: vec![],
        associated_initializers: vec![],
        interface_arguments: vec![],
        capabilities: vec![],
        type_parameters: vec![],
        requirements: vec![],
        declaration: decl(74),
        subject: s_ty,
        interface: Some(tr_id),
        methods: vec![("peek".into(), impl_fn_id)],
    });

    // Impl omits `outcomes` entirely, yet writes through `*p` in its body!
    let write_body = expr(
        Term::Primitive(P::Void),
        K::WritePointer {
            pointer: Box::new(expr(ptr_i32(), K::Local(impl_p), sr(15, 16))),
            value: Box::new(expr(
                Term::Primitive(P::I32),
                K::Literal(Literal::Integer("7".into())),
                sr(17, 18),
            )),
        },
        sr(15, 18),
    );
    let impl_fn = base_function(
        impl_fn_id,
        "peek",
        fn_sig(vec![ptr_i32()], Term::Primitive(P::Void)),
        vec![impl_p],
        write_body,
    );
    pkg.functions.push(impl_fn);
    pkg.contract_boundaries
        .insert(impl_fn_id, ContractBoundary::TraitMethod);

    let err = verify_package(&pkg, &mut Limits::default()).unwrap_err();
    assert_eq!(
        err.error_code(),
        7308,
        "expected E7308 when omitted-outcomes impl writes beyond conditional trait outcomes, got: {err}"
    );
}

#[test]
fn max_eval_depth_propagates_budget_exceeded_instead_of_silent_skip() {
    let mut deep_expr = expr(Term::Primitive(P::Void), K::Unit, sr(50, 52));
    for _ in 0..60 {
        deep_expr = expr(
            Term::Primitive(P::Void),
            K::UnsafeScope(Box::new(deep_expr)),
            sr(50, 52),
        );
    }
    let mut pkg = Package::default();
    pkg.functions.push(base_function(
        decl(80),
        "deeply_nested",
        fn_sig(vec![], Term::Primitive(P::Void)),
        vec![],
        deep_expr,
    ));
    let err = verify_package(&pkg, &mut Limits::default()).unwrap_err();
    assert_eq!(
        err.error_code(),
        7309,
        "expected E7309 BudgetExceeded beyond MAX_EVAL_DEPTH, got: {err}"
    );
}

#[test]
fn parallel_package_verification_preserves_deterministic_lowest_index_error() {
    let mut pkg = Package::default();
    for i in 0u32..16 {
        let p = loc(1, i + 1);
        let is_bad = i == 4 || i == 12;
        let body = if is_bad {
            expr(
                Term::Primitive(P::Void),
                K::WritePointer {
                    pointer: Box::new(expr(ptr_i32(), K::Local(p), sr(i * 10 + 1, i * 10 + 2))),
                    value: Box::new(expr(
                        Term::Primitive(P::I32),
                        K::Literal(Literal::Integer("1".into())),
                        sr(i * 10 + 3, i * 10 + 4),
                    )),
                },
                sr(i * 10 + 1, i * 10 + 5),
            )
        } else {
            expr(Term::Primitive(P::Void), K::Unit, sr(i * 10, i * 10 + 1))
        };
        let mut f = base_function(
            decl(100 + i),
            &format!("fn_{i}"),
            fn_sig(vec![ptr_i32()], Term::Primitive(P::Void)),
            vec![p],
            body,
        );
        f.interface.pure = true;
        pkg.functions.push(f);
    }

    for _ in 0..4 {
        let mut limits = Limits::default();
        limits.arithmetic.steps = 2_000_000;
        let err = verify_package(&pkg, &mut limits).unwrap_err();
        assert!(
            err.message.contains("fn_4"),
            "parallel verification must deterministically report lowest-index error (fn_4), got: {}",
            err.message
        );
    }

    // Clear the two pure violations and verify parallel verification succeeds with all 16 summaries.
    for idx in [4usize, 12] {
        pkg.functions[idx].interface.pure = false;
    }
    let mut limits = Limits::default();
    limits.arithmetic.steps = 2_000_000;
    let report = verify_package(&pkg, &mut limits).expect("clean package must pass in parallel");
    assert_eq!(report.summaries.len(), 16);
}

#[test]
fn package_verification_budget_is_per_function_not_cumulative() {
    let mut pkg = Package::default();
    for i in 0u32..40 {
        let p = loc(1, i + 1);
        let body = expr(Term::Primitive(P::Void), K::Unit, sr(i * 10, i * 10 + 1));
        let mut f = base_function(
            decl(200 + i),
            &format!("tiny_{i}"),
            fn_sig(vec![ptr_i32()], Term::Primitive(P::Void)),
            vec![p],
            body,
        );
        f.interface.pure = true;
        pkg.functions.push(f);
    }

    // A tight per-function step budget (enough for any single tiny function, but
    // well below 40 * per-function cost) must still verify all 40 functions
    // without exhausting a shared cumulative counter.
    let mut limits = Limits::default();
    limits.arithmetic.steps = 16;
    let report = verify_package(&pkg, &mut limits)
        .expect("per-function budget must not starve later functions in large packages");
    assert_eq!(report.summaries.len(), 40);
}
