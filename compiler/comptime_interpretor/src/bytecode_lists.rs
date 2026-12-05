//! List checks use the declaration and element domain, preserving effect order.
use super::*;
use nir::normal_forms::{Head, Kind, Parameter, Role};
use nir::program::{Literal, Place};
const SOURCE: SourceRange = SourceRange { start: 1, end: 2 };
fn id(local: u32) -> DeclarationId {
    DeclarationId { package: 1, local }
}
fn list(element: Primitive) -> Term {
    Term::NormalForm {
        head: id(2),
        sort: nir::Sort::Type,
        arguments: vec![Term::Primitive(element)],
    }
}
fn package() -> Package {
    Package {
        normal_forms: vec![Head {
            collector: None,
            role: Role::TypeList,
            declaration: id(2),
            requirements: vec![],
            parameters: vec![Parameter {
                declaration: id(3),
                binding: LocalId { owner: 2, index: 0 },
                kind: Kind::Type,
                ty: Term::Primitive(Primitive::Type),
            }],
        }]
        .into(),
        ..Default::default()
    }
}
fn expr(ty: Term, kind: K) -> Expr {
    Expr {
        source: SOURCE,
        ty,
        kind,
    }
}
fn run(
    vm: &mut Interpreter<'_>,
    body: &Expr,
    env: &mut Environment,
    compiled: bool,
) -> Result<Flow, Error> {
    if compiled {
        let code = Arc::new(comptime_compiler::compile(body, &mut 10000).unwrap());
        vm.execute_code(&code, env)
    } else {
        vm.eval(body, env)
    }
}

#[test]
fn admitted_flat_checkpoints_share_work_and_invalidate_on_change() {
    let package = package();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let ty = list(Primitive::Type);
    let primitive = Value::Type(Term::Primitive(Primitive::Bool));
    let mut long = Value::List {
        ty: ty.clone(),
        values: vec![primitive; 256].into(),
    };
    vm.validate_immutable_input(&long, &ty).unwrap();
    vm.budget.steps = 32;
    let snapshot = vm.checkpoint_representation(&long, SOURCE).unwrap();

    vm.budget.depth = 1;
    assert_eq!(
        vm.checkpoint_representation(&long, SOURCE)
            .unwrap_err()
            .kind,
        ErrorKind::DepthExhausted
    );
    vm.budget = Budget::default();
    let bad = Value::Type(Term::Bool(true));
    let suffix = Value::List {
        ty: ty.clone(),
        values: vec![bad.clone()].into(),
    };
    let result = memory::append_list_checked(&mut long, suffix, |combined, _| {
        vm.checkpoint_representation(combined, SOURCE)
            .map(drop)
            .map_err(|e| e.kind)
    });
    assert_eq!(result, Err(ErrorKind::Type));
    vm.budget.steps = 32;
    assert_eq!(
        vm.checkpoint_representation(&long, SOURCE).unwrap(),
        snapshot
    );

    let Value::List { values, .. } = &mut long else {
        unreachable!()
    };
    values[0] = bad;
    vm.budget = Budget::default();
    assert_eq!(
        vm.checkpoint_representation(&long, SOURCE)
            .unwrap_err()
            .kind,
        ErrorKind::Type
    );
    vm.budget.steps = 32;
    assert!(vm.checkpoint_representation(&snapshot, SOURCE).is_ok());
}

#[test]
fn list_identity_checks_precede_concat_suffix_and_length_reads() {
    let package = package();
    let input = LocalId { owner: 1, index: 0 };
    let trace = LocalId { owner: 1, index: 1 };
    let left = expr(list(Primitive::Bool), K::Local(input));
    let right = expr(
        list(Primitive::Bool),
        K::Block {
            statements: vec![expr(
                Term::Primitive(Primitive::Void),
                K::Assign {
                    place: Place {
                        root: trace,
                        fields: vec![],
                    },
                    value: Box::new(expr(
                        Term::Primitive(Primitive::Bool),
                        K::Literal(Literal::Bool(true)),
                    )),
                },
            )],
            result: Some(Box::new(expr(list(Primitive::Bool), K::TypeList(vec![])))),
        },
    );
    let concat = expr(
        list(Primitive::Bool),
        K::ListConcat(Box::new(left.clone()), Box::new(right)),
    );
    let length = expr(
        Term::Primitive(Primitive::Integer),
        K::ListLength(Box::new(left)),
    );
    for compiled in [false, true] {
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        for valid in [false, true] {
            let original = if valid {
                Value::List {
                    ty: list(Primitive::Bool),
                    values: vec![Value::Bool(false)].into(),
                }
            } else {
                Value::List {
                    ty: list(Primitive::Char),
                    values: vec![Value::Char('x')].into(),
                }
            };
            let mut env = Environment::new();
            env.insert(input, original.clone());
            env.insert(trace, Value::Bool(false));
            let result = run(&mut vm, &concat, &mut env, compiled);
            if valid {
                assert!(matches!(result.unwrap(), Flow::Value(Value::List { .. })));
            } else {
                assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
            }
            assert_eq!(env.get(&trace), Some(&Value::Bool(valid)));
            assert_eq!(env.get(&input), Some(&original));
            let result = run(&mut vm, &length, &mut env, compiled);
            if valid {
                assert!(matches!(result.unwrap(), Flow::Value(Value::Integer(_))));
            } else {
                assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
            }
        }
    }
}

#[test]
fn construction_keeps_type_conversion_and_aggregate_validation_boundaries() {
    let package = package();
    let input = LocalId { owner: 1, index: 0 };
    let trace = LocalId { owner: 1, index: 1 };
    for compiled in [false, true] {
        for element in [Primitive::Bool, Primitive::Type] {
            let ty = Term::Primitive(element);
            let second = expr(
                ty.clone(),
                K::Block {
                    statements: vec![expr(
                        Term::Primitive(Primitive::Void),
                        K::Assign {
                            place: Place {
                                root: trace,
                                fields: vec![],
                            },
                            value: Box::new(expr(
                                Term::Primitive(Primitive::Bool),
                                K::Literal(Literal::Bool(true)),
                            )),
                        },
                    )],
                    result: Some(Box::new(expr(
                        ty.clone(),
                        if element == Primitive::Type {
                            K::TypeValue(Term::Primitive(Primitive::Bool))
                        } else {
                            K::Literal(Literal::Bool(true))
                        },
                    ))),
                },
            );
            let body = expr(
                list(element),
                K::TypeList(vec![expr(ty, K::Local(input)), second]),
            );
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let mut env = Environment::new();
            env.insert(input, Value::Char('x'));
            env.insert(trace, Value::Bool(false));
            assert_eq!(
                run(&mut vm, &body, &mut env, compiled).unwrap_err().kind,
                ErrorKind::Type
            );
            assert_eq!(
                env.get(&trace),
                Some(&Value::Bool(element != Primitive::Type))
            );
            env.insert(
                input,
                if element == Primitive::Type {
                    Value::Type(Term::Primitive(Primitive::Bool))
                } else {
                    Value::Bool(false)
                },
            );
            assert!(matches!(
                run(&mut vm, &body, &mut env, compiled).unwrap(),
                Flow::Value(_)
            ));
        }
    }
}

#[test]
fn list_indices_read_sibling_references_after_releasing_receiver_locks() {
    let package = package();
    let receiver = LocalId { owner: 1, index: 0 };
    let index = LocalId { owner: 1, index: 1 };
    for element in [Primitive::Bool, Primitive::Type] {
        let value = if element == Primitive::Type {
            Value::List {
                ty: list(Primitive::Type),
                values: vec![Value::Type(Term::Primitive(Primitive::Bool))].into(),
            }
        } else {
            Value::List {
                ty: list(element),
                values: vec![Value::Bool(true)].into(),
            }
        };
        let storage = Storage::new(Value::AnonymousRecord(vec![
            ("list".into(), value),
            (
                "index".into(),
                Value::Integer(comptime_runtime::Integer::from_u128(0)),
            ),
        ]));
        let mut env = Environment::new();
        for (binding, field) in [(receiver, 0), (index, 1)] {
            let reference = value_reference::ValueReference::projected(
                storage.clone(),
                &[(nir::program::FieldOwner::Anonymous, field)],
                &mut 1000,
            )
            .unwrap();
            env.insert(binding, Value::ComptimeReference(reference));
        }
        let body = expr(
            Term::Primitive(element),
            K::TypeListIndex(
                Box::new(expr(list(element), K::Local(receiver))),
                Box::new(expr(Term::Primitive(Primitive::Integer), K::Local(index))),
            ),
        );
        for compiled in [false, true] {
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let Flow::Value(value) = run(&mut vm, &body, &mut env, compiled).unwrap() else {
                panic!("flow")
            };
            assert_eq!(
                value,
                if element == Primitive::Type {
                    Value::Type(Term::Primitive(Primitive::Bool))
                } else {
                    Value::Bool(true)
                }
            );
        }
    }
}

#[test]
fn indexed_list_domains_are_checked_before_computed_index_effects() {
    let package = package();
    let input = LocalId { owner: 1, index: 0 };
    let trace = LocalId { owner: 1, index: 1 };
    let index = expr(
        Term::Primitive(Primitive::Integer),
        K::Block {
            statements: vec![expr(
                Term::Primitive(Primitive::Void),
                K::Assign {
                    place: Place {
                        root: trace,
                        fields: vec![],
                    },
                    value: Box::new(expr(
                        Term::Primitive(Primitive::Bool),
                        K::Literal(Literal::Bool(true)),
                    )),
                },
            )],
            result: Some(Box::new(expr(
                Term::Primitive(Primitive::Integer),
                K::Literal(Literal::Integer("0".into())),
            ))),
        },
    );
    let body = expr(
        Term::Primitive(Primitive::Bool),
        K::TypeListIndex(
            Box::new(expr(list(Primitive::Bool), K::Local(input))),
            Box::new(index),
        ),
    );
    for compiled in [false, true] {
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let mut env = Environment::new();
        env.insert(
            input,
            Value::List {
                ty: list(Primitive::Char),
                values: vec![Value::Char('x')].into(),
            },
        );
        env.insert(trace, Value::Bool(false));
        assert_eq!(
            run(&mut vm, &body, &mut env, compiled).unwrap_err().kind,
            ErrorKind::Type
        );
        assert_eq!(env.get(&trace), Some(&Value::Bool(false)));
        env.insert(
            input,
            Value::List {
                ty: list(Primitive::Bool),
                values: vec![Value::Bool(true)].into(),
            },
        );
        assert!(matches!(
            run(&mut vm, &body, &mut env, compiled).unwrap(),
            Flow::Value(Value::Bool(true))
        ));
        assert_eq!(env.get(&trace), Some(&Value::Bool(true)));
    }
}

#[test]
fn fused_append_preserves_aliases_and_reuses_owned_buffers() {
    let package = package();
    let input = LocalId { owner: 1, index: 0 };
    let suffix = LocalId { owner: 1, index: 1 };
    for element in [Primitive::Bool, Primitive::Type] {
        let ty = list(element);
        for frozen in 0..3 {
            let right = if frozen == 1 {
                expr(
                    ty.clone(),
                    K::ComptimeValue(Term::NominalValue {
                        ty: Box::new(ty.clone()),
                        variant: None,
                        fields: vec![if element == Primitive::Type {
                            Term::Primitive(Primitive::Bool)
                        } else {
                            Term::Bool(true)
                        }],
                    }),
                )
            } else if frozen == 2 {
                let field = if element == Primitive::Type {
                    K::TypeValue(Term::Primitive(Primitive::Bool))
                } else {
                    K::ComptimeValue(Term::Bool(true))
                };
                expr(
                    ty.clone(),
                    K::TypeList(vec![expr(Term::Primitive(element), field)]),
                )
            } else {
                expr(ty.clone(), K::Local(suffix))
            };
            let body = expr(
                Term::Primitive(Primitive::Void),
                K::Assign {
                    place: Place {
                        root: input,
                        fields: vec![],
                    },
                    value: Box::new(expr(
                        ty.clone(),
                        K::ListConcat(Box::new(expr(ty.clone(), K::Local(input))), Box::new(right)),
                    )),
                },
            );
            let code = comptime_compiler::compile(&body, &mut 1000)
                .unwrap()
                .to_string();
            assert!(code.contains("(list-append "));
            assert_eq!(
                code,
                comptime_compiler::compile(&body, &mut 1000)
                    .unwrap()
                    .to_string()
            );
            for compiled in [false, true] {
                for carrier in 0..3 {
                    let item = if element == Primitive::Type {
                        Value::Type(Term::Primitive(Primitive::Bool))
                    } else {
                        Value::Bool(true)
                    };
                    let mut values = Vec::with_capacity(8);
                    values.push(item.clone());
                    let original = Value::List {
                        ty: ty.clone(),
                        values: values.into(),
                    };
                    let buffer = match &original {
                        Value::List { values, .. } => values.as_ptr() as usize,
                        _ => unreachable!(),
                    };
                    let mut env = Environment::new();
                    let storage = if carrier == 0 {
                        env.insert(suffix, original.clone());
                        env.insert(input, original);
                        None
                    } else {
                        let storage =
                            Storage::new(Value::AnonymousRecord(vec![("items".into(), original)]));
                        let reference = value_reference::ValueReference::projected(
                            storage.clone(),
                            &[(nir::program::FieldOwner::Anonymous, 0)],
                            &mut 1000,
                        )
                        .unwrap();
                        env.insert(input, Value::ComptimeReference(reference.clone()));
                        env.insert(suffix, Value::ComptimeReference(reference));
                        Some(storage)
                    };
                    // A root storage carrier uses the same append mechanism as a projected receiver.
                    if carrier == 2 {
                        let value = match &env[&input] {
                            Value::ComptimeReference(reference) => {
                                reference.borrow(&mut 1000).unwrap().value().clone()
                            }
                            _ => unreachable!(),
                        };
                        let root = Storage::new(value);
                        env.insert(input, Value::Storage(root.clone()));
                        env.insert(suffix, Value::Storage(root));
                    }
                    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
                    assert!(matches!(
                        run(&mut vm, &body, &mut env, compiled).unwrap(),
                        Flow::Value(Value::Unit)
                    ));
                    let actual = vm
                        .invocation_slot_value(&env[&input], Some(SOURCE))
                        .unwrap();
                    match actual {
                        Value::List { values, .. } => assert_eq!(values, vec![item; 2]),
                        _ => panic!("list expected"),
                    }
                    if carrier == 0 {
                        let after = match &env[&input] {
                            Value::List { values, .. } => {
                                values.first().unwrap() as *const Value as usize
                            }
                            _ => unreachable!(),
                        };
                        assert_eq!(
                            after, buffer,
                            "append must share the immutable prefix allocation"
                        );
                    }
                    drop(storage);
                }
            }
        }
    }
}

#[test]
fn fused_append_rolls_back_budget_failures_and_recovers() {
    for scoped in [false, true] {
        check_fused_append_rolls_back_budget_failures_and_recovers(scoped);
    }
}

fn check_fused_append_rolls_back_budget_failures_and_recovers(scoped: bool) {
    let package = package();
    let ty = list(Primitive::Bool);
    let original = Value::List {
        ty: ty.clone(),
        values: vec![Value::Bool(false)].into(),
    };
    let suffix = Value::List {
        ty: ty.clone(),
        values: vec![Value::Bool(true)].into(),
    };
    let mut failed = 0;
    let mut succeeded = 0;
    for steps in 0..100 {
        for shared in [false, true] {
            let mut target = if shared {
                Value::Storage(Storage::new(original.clone()))
            } else {
                original.clone()
            };
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            if scoped {
                vm.abstract_type_parameters.insert(id(91));
                vm.abstract_value_parameters
                    .insert(id(92), Term::Primitive(Primitive::Bool));
            }

            vm.budget.steps = steps;
            let result = vm.complete_list_append(&mut target, suffix.clone(), &ty, SOURCE);
            vm.budget = Budget::default();
            let actual = vm.invocation_slot_value(&target, Some(SOURCE)).unwrap();
            if let Err(error) = result {
                assert_eq!(error.kind, ErrorKind::StepsExhausted);
                failed += 1;
                assert_eq!(actual, original);
                vm.complete_list_append(&mut target, suffix.clone(), &ty, SOURCE)
                    .unwrap();
            } else {
                succeeded += 1;
            }
            assert_eq!(
                vm.invocation_slot_value(&target, Some(SOURCE)).unwrap(),
                Value::List {
                    ty: ty.clone(),
                    values: vec![Value::Bool(false), Value::Bool(true)].into(),
                }
            );
        }
    }
    assert!(failed > 0 && succeeded > 0);
}

#[test]
fn fused_append_rejects_invalid_suffix_without_replacing_receiver() {
    let package = package();
    let input = LocalId { owner: 1, index: 0 };
    let suffix = LocalId { owner: 1, index: 1 };
    let ty = list(Primitive::Bool);
    let original = Value::List {
        ty: ty.clone(),
        values: vec![Value::Bool(false)].into(),
    };
    let body = expr(
        Term::Primitive(Primitive::Void),
        K::Assign {
            place: Place {
                root: input,
                fields: vec![],
            },
            value: Box::new(expr(
                ty.clone(),
                K::ListConcat(
                    Box::new(expr(ty.clone(), K::Local(input))),
                    Box::new(expr(ty.clone(), K::Local(suffix))),
                ),
            )),
        },
    );
    for compiled in [false, true] {
        for malformed in [
            Value::List {
                ty: list(Primitive::Char),
                values: vec![Value::Char('x')].into(),
            },
            Value::List {
                ty: ty.clone(),
                values: vec![Value::Char('x')].into(),
            },
        ] {
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let mut env = Environment::from([(input, original.clone()), (suffix, malformed)]);
            assert_eq!(
                run(&mut vm, &body, &mut env, compiled).unwrap_err().kind,
                ErrorKind::Type
            );
            assert_eq!(env[&input], original);
            env.insert(suffix, original.clone());
            run(&mut vm, &body, &mut env, compiled).unwrap();
            assert_eq!(
                env[&input],
                Value::List {
                    ty: ty.clone(),
                    values: vec![Value::Bool(false); 2].into()
                }
            );
        }
    }
}

#[test]
fn frozen_append_checks_suffix_before_mutation_and_recovers_at_every_budget_boundary() {
    let package = package();
    let ty = list(Primitive::Bool);
    let input = LocalId { owner: 1, index: 0 };
    let original = Value::List {
        ty: ty.clone(),
        values: vec![Value::Bool(false)].into(),
    };
    let body = |fields| {
        expr(
            Term::Primitive(Primitive::Void),
            K::Assign {
                place: Place {
                    root: input,
                    fields: vec![],
                },
                value: Box::new(expr(
                    ty.clone(),
                    K::ListConcat(
                        Box::new(expr(ty.clone(), K::Local(input))),
                        Box::new(expr(
                            ty.clone(),
                            K::ComptimeValue(Term::NominalValue {
                                ty: Box::new(ty.clone()),
                                variant: None,
                                fields,
                            }),
                        )),
                    ),
                )),
            },
        )
    };
    let valid = body(vec![Term::Bool(true)]);
    let malformed = body(vec![Term::Char('x')]);
    for compiled in [false, true] {
        for shared in [false, true] {
            let mut failed = 0;
            let mut succeeded = 0;
            for steps in 0..500 {
                let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
                let target = if shared {
                    Value::Storage(Storage::new(original.clone()))
                } else {
                    original.clone()
                };
                let mut env = Environment::from([(input, target)]);
                assert_eq!(
                    run(&mut vm, &malformed, &mut env, compiled)
                        .unwrap_err()
                        .kind,
                    ErrorKind::Type
                );
                assert_eq!(
                    vm.invocation_slot_value(&env[&input], Some(SOURCE))
                        .unwrap(),
                    original
                );
                vm.budget.steps = steps;
                let result = run(&mut vm, &valid, &mut env, compiled);
                vm.budget = Budget::default();
                match result {
                    Err(error) => {
                        assert_eq!(error.kind, ErrorKind::StepsExhausted);
                        failed += 1;
                        let actual = vm
                            .invocation_slot_value(&env[&input], Some(SOURCE))
                            .unwrap();
                        let completed = Value::List {
                            ty: ty.clone(),
                            values: vec![Value::Bool(false), Value::Bool(true)].into(),
                        };
                        // Bytecode can exhaust its budget after committing the
                        // append, while producing the enclosing Unit result.
                        // The operation is atomic; the invocation is not a transaction.
                        assert!(actual == original || actual == completed);
                        env.insert(
                            input,
                            if shared {
                                Value::Storage(Storage::new(original.clone()))
                            } else {
                                original.clone()
                            },
                        );
                        run(&mut vm, &valid, &mut env, compiled).unwrap();
                    }
                    Ok(Flow::Value(Value::Unit)) => succeeded += 1,
                    other => panic!("unexpected append result: {other:?}"),
                }
                assert_eq!(
                    vm.invocation_slot_value(&env[&input], Some(SOURCE))
                        .unwrap(),
                    Value::List {
                        ty: ty.clone(),
                        values: vec![Value::Bool(false), Value::Bool(true)].into()
                    }
                );
            }
            assert!(failed > 0 && succeeded > 0);
        }
    }
}

#[test]
fn append_rejects_malformed_prefix_before_reading_suffix_for_every_carrier() {
    let package = package();
    let input = LocalId { owner: 1, index: 0 };
    let suffix = LocalId { owner: 1, index: 1 };
    let ty = list(Primitive::Bool);
    let body = expr(
        Term::Primitive(Primitive::Void),
        K::Assign {
            place: Place {
                root: input,
                fields: vec![],
            },
            value: Box::new(expr(
                ty.clone(),
                K::ListConcat(
                    Box::new(expr(ty.clone(), K::Local(input))),
                    Box::new(expr(ty.clone(), K::Local(suffix))),
                ),
            )),
        },
    );
    for compiled in [false, true] {
        for carrier in 0..3 {
            let wrap = |value| match carrier {
                0 => value,
                1 => Value::Storage(Storage::new(value)),
                _ => Value::ComptimeReference(
                    value_reference::ValueReference::projected(
                        Storage::new(Value::AnonymousRecord(vec![("items".into(), value)])),
                        &[(nir::program::FieldOwner::Anonymous, 0)],
                        &mut 1000,
                    )
                    .unwrap(),
                ),
            };
            let malformed = Value::List {
                ty: ty.clone(),
                values: vec![Value::Char('x')].into(),
            };
            // Structural evidence is not element admission: even a warm
            // malformed payload must be rejected before evaluating the suffix.
            malformed.immutable_copy_work().unwrap();
            let mut env = Environment::from([(input, wrap(malformed.clone()))]);
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            // The missing suffix binding would produce MissingBinding if read.
            assert_eq!(
                run(&mut vm, &body, &mut env, compiled).unwrap_err().kind,
                ErrorKind::Type
            );
            assert_eq!(
                vm.invocation_slot_value(&env[&input], Some(SOURCE))
                    .unwrap(),
                malformed
            );
            let valid = Value::List {
                ty: ty.clone(),
                values: vec![Value::Bool(true)].into(),
            };
            env.insert(input, wrap(valid.clone()));
            env.insert(suffix, valid);
            run(&mut vm, &body, &mut env, compiled).unwrap();
            assert_eq!(
                vm.invocation_slot_value(&env[&input], Some(SOURCE))
                    .unwrap(),
                Value::List {
                    ty: ty.clone(),
                    values: vec![Value::Bool(true); 2].into()
                }
            );
        }
    }
}

#[test]
fn warm_append_prefix_still_obeys_current_invocation_depth() {
    for scoped in [false, true] {
        check_warm_append_prefix_still_obeys_current_invocation_depth(scoped);
    }
}

fn check_warm_append_prefix_still_obeys_current_invocation_depth(scoped: bool) {
    let package = package();
    let ty = list(Primitive::Bool);
    let target = Value::List {
        ty: ty.clone(),
        values: vec![Value::Bool(true)].into(),
    };
    target.immutable_copy_work().unwrap();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    if scoped {
        vm.abstract_type_parameters.insert(id(91));
        vm.abstract_value_parameters
            .insert(id(92), Term::Primitive(Primitive::Bool));
    }

    vm.budget.depth = 2;
    vm.depth = 1;
    assert_eq!(
        vm.check_list_append(&target, &ty, SOURCE).unwrap_err().kind,
        ErrorKind::DepthExhausted
    );
    vm.depth = 0;
    vm.check_list_append(&target, &ty, SOURCE).unwrap();
    let mut changed = target;
    let Value::List { values, .. } = &mut changed else {
        unreachable!()
    };
    values[0] = Value::Char('x');
    assert_eq!(
        vm.check_list_append(&changed, &ty, SOURCE)
            .unwrap_err()
            .kind,
        ErrorKind::Type
    );
}

#[test]
fn warm_append_prefix_rechecks_embedded_type_proofs_and_recovers() {
    for scoped in [false, true] {
        check_warm_append_prefix_rechecks_embedded_type_proofs_and_recovers(scoped);
    }
}

fn check_warm_append_prefix_rechecks_embedded_type_proofs_and_recovers(scoped: bool) {
    use nir::program::{TraitRequirement, TypePredicate};
    use std::cell::Cell;
    let mut package = package();
    let obligation = TypePredicate::Trait(TraitRequirement {
        interface: id(90),
        interface_arguments: vec![],
        subject: Term::Primitive(Primitive::Bool),
    });
    package.normal_forms.push(Head {
        declaration: id(4),
        collector: None,
        role: Role::Opaque,
        requirements: vec![obligation.clone()],
        parameters: vec![],
    });
    let guarded = Term::NormalForm {
        head: id(4),
        sort: nir::Sort::Type,
        arguments: vec![],
    };
    let ty = list(Primitive::Type);
    let input = LocalId { owner: 1, index: 0 };
    let body = expr(
        Term::Primitive(Primitive::Void),
        K::Assign {
            place: Place {
                root: input,
                fields: vec![],
            },
            value: Box::new(expr(
                ty.clone(),
                K::ListConcat(
                    Box::new(expr(ty.clone(), K::Local(input))),
                    Box::new(expr(
                        ty.clone(),
                        K::TypeList(vec![expr(
                            Term::Primitive(Primitive::Type),
                            K::TypeValue(Term::Primitive(Primitive::Bool)),
                        )]),
                    )),
                ),
            )),
        },
    );
    for compiled in [false, true] {
        for shared in [false, true] {
            let value = Value::List {
                ty: ty.clone(),
                values: vec![Value::Type(guarded.clone())].into(),
            };
            value.immutable_copy_work().unwrap();
            let value = if shared {
                Value::Storage(Storage::new(value))
            } else {
                value
            };
            let mut env = Environment::from([(input, value)]);
            let state = Cell::new(ContractOutcome::Satisfied);
            let calls = Cell::new(0usize);
            let solver = |predicate: &TypePredicate| {
                assert_eq!(predicate, &obligation);
                calls.set(calls.get() + 1);
                state.get()
            };
            let mut vm = Interpreter::for_comptime(&package, Budget::default())
                .unwrap()
                .with_type_solver(&solver);
            if scoped {
                vm.abstract_type_parameters.insert(id(91));
                vm.abstract_value_parameters
                    .insert(id(92), Term::Primitive(Primitive::Bool));
            }

            for outcome in [
                ContractOutcome::Satisfied,
                ContractOutcome::Rejected,
                ContractOutcome::Unknown,
                ContractOutcome::Satisfied,
            ] {
                state.set(outcome);
                let before = vm
                    .invocation_slot_value(&env[&input], Some(SOURCE))
                    .unwrap();
                calls.set(0);
                let result = run(&mut vm, &body, &mut env, compiled);
                assert!(
                    calls.get() > 0,
                    "structural summary must not replace proof admission"
                );
                let after = vm
                    .invocation_slot_value(&env[&input], Some(SOURCE))
                    .unwrap();
                if outcome == ContractOutcome::Satisfied {
                    assert!(matches!(result.unwrap(), Flow::Value(Value::Unit)));
                    let (Value::List { values: old, .. }, Value::List { values: new, .. }) =
                        (before, after)
                    else {
                        unreachable!()
                    };
                    assert_eq!(&new[..old.len()], old.as_slice());
                    assert_eq!(
                        new.last(),
                        Some(&Value::Type(Term::Primitive(Primitive::Bool)))
                    );
                    assert_eq!(new.len(), old.len() + 1);
                } else {
                    assert_eq!(
                        result.unwrap_err().kind,
                        if outcome == ContractOutcome::Rejected {
                            ErrorKind::TypeContractRejected
                        } else {
                            ErrorKind::TypeContractUnresolved
                        }
                    );
                    assert_eq!(
                        after, before,
                        "denied admission must leave the receiver intact"
                    );
                }
            }
        }
    }
}

#[test]
fn immutable_list_admission_charges_inspection_and_rechecks_warm_domains() {
    let package = package();
    let ty = list(Primitive::Bool);
    let make = || Value::List {
        ty: ty.clone(),
        values: vec![Value::Bool(true); 512].into(),
    };
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let cold = make();
    let before = vm.budget.steps;
    vm.validate_immutable_input(&cold, &ty).unwrap();
    let cold_cost = before - vm.budget.steps;
    let before = vm.budget.steps;
    vm.validate_immutable_input(&cold, &ty).unwrap();
    let warm_cost = before - vm.budget.steps;
    assert!(cold_cost >= warm_cost + 512);
    assert!(
        warm_cost > 0 && warm_cost < 512,
        "scalar structure is reusable, domain admission is not free"
    );

    let wrong = Value::List {
        ty: ty.clone(),
        values: vec![Value::Type(Term::Primitive(Primitive::Bool)); 512].into(),
    };
    wrong.immutable_copy_work().unwrap();
    assert_eq!(
        vm.validate_immutable_input(&wrong, &ty).unwrap_err().kind,
        ErrorKind::Type
    );
    vm.validate_immutable_input(&cold, &ty).unwrap();
}

#[test]
fn retained_list_capacity_avoids_prefix_move_charges() {
    let package = package();
    let ty = list(Primitive::Bool);
    for shared in [false, true] {
        let mut costs = Vec::new();
        for count in [8, 512] {
            let mut values = Vec::with_capacity(count + 16);
            values.resize(count, Value::Bool(false));
            let prefix = Value::List {
                ty: ty.clone(),
                values: values.into(),
            };
            prefix.immutable_copy_work().unwrap();
            let mut target = if shared {
                Value::Storage(Storage::new(prefix))
            } else {
                prefix
            };
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let before = vm.budget.steps;
            vm.complete_list_append(
                &mut target,
                Value::List {
                    ty: ty.clone(),
                    values: vec![Value::Bool(true)].into(),
                },
                &ty,
                SOURCE,
            )
            .unwrap();
            costs.push(before - vm.budget.steps);
            let actual = vm.invocation_slot_value(&target, Some(SOURCE)).unwrap();
            let Value::List { values, .. } = actual else {
                unreachable!()
            };
            assert_eq!(values.len(), count + 1);
            assert!(
                values[..count]
                    .iter()
                    .all(|value| *value == Value::Bool(false))
            );
            assert_eq!(values[count], Value::Bool(true));
        }
        assert_eq!(
            costs[0], costs[1],
            "spare capacity must not charge a prefix move"
        );
    }
}

#[test]
fn list_growth_accounts_for_relocation_and_rolls_back_on_budget_failure() {
    let package = package();
    let ty = list(Primitive::Bool);
    let make = |spare: usize| {
        let mut values = Vec::with_capacity(512 + spare);
        values.resize(512, Value::Bool(false));
        if spare == 0 {
            // A boxed slice converted back to Vec has no spare capacity.
            values = values.into_boxed_slice().into_vec();
        }
        let value = Value::List {
            ty: ty.clone(),
            values: values.into(),
        };
        value.immutable_copy_work().unwrap();
        value
    };
    let suffix = || Value::List {
        ty: ty.clone(),
        values: vec![Value::Bool(true)].into(),
    };
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let before = vm.budget.steps;
    vm.complete_list_append(&mut make(16), suffix(), &ty, SOURCE)
        .unwrap();
    let in_place_cost = before - vm.budget.steps;
    let mut growing = make(0);
    // Keep the expected value independent: cloning now shares a persistent
    // payload and would select the non-relocating concatenation path.
    let original = make(0);
    vm.budget.steps = in_place_cost;
    let error = vm
        .complete_list_append(&mut growing, suffix(), &ty, SOURCE)
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::StepsExhausted);
    assert_eq!(growing, original);
    vm.budget = Budget::default();
    vm.complete_list_append(&mut growing, suffix(), &ty, SOURCE)
        .unwrap();
    let Value::List { values, .. } = growing else {
        unreachable!()
    };
    assert_eq!(values.len(), 513);
    assert_eq!(values[512], Value::Bool(true));
}

#[test]
fn scalar_summaries_recheck_head_contracts_and_reject_mixed_or_narrow_payloads() {
    use nir::program::{TraitRequirement, TypePredicate};
    use std::cell::Cell;
    let mut package = package();
    let obligation = TypePredicate::Trait(TraitRequirement {
        interface: id(90),
        interface_arguments: vec![],
        subject: Term::Primitive(Primitive::Bool),
    });
    package.normal_forms[0]
        .requirements
        .push(obligation.clone());
    let ty = list(Primitive::Bool);
    let value = Value::List {
        ty: ty.clone(),
        values: vec![Value::Bool(true); 512].into(),
    };
    value.immutable_copy_work().unwrap();
    let state = Cell::new(ContractOutcome::Satisfied);
    let calls = Cell::new(0);
    let solver = |predicate: &TypePredicate| {
        assert_eq!(predicate, &obligation);
        calls.set(calls.get() + 1);
        state.get()
    };
    let mut vm = Interpreter::for_comptime(&package, Budget::default())
        .unwrap()
        .with_type_solver(&solver);
    for outcome in [
        ContractOutcome::Satisfied,
        ContractOutcome::Rejected,
        ContractOutcome::Unknown,
        ContractOutcome::Satisfied,
    ] {
        state.set(outcome);
        calls.set(0);
        let result = vm.validate_immutable_input(&value, &ty);
        assert!(calls.get() > 0);
        match outcome {
            ContractOutcome::Satisfied => result.unwrap(),
            ContractOutcome::Rejected => {
                assert_eq!(result.unwrap_err().kind, ErrorKind::TypeContractRejected)
            }
            ContractOutcome::Unknown => {
                assert_eq!(result.unwrap_err().kind, ErrorKind::TypeContractUnresolved)
            }
        }
    }
    for (primitive, values) in [
        (Primitive::Bool, vec![Value::Bool(true), Value::Char('x')]),
        (
            Primitive::U8,
            vec![Value::UnsignedInteger(1), Value::UnsignedInteger(256)],
        ),
        (
            Primitive::I8,
            vec![Value::SignedInteger(1), Value::SignedInteger(128)],
        ),
    ] {
        let ty = list(primitive);
        let malformed = Value::List {
            ty: ty.clone(),
            values: values.into(),
        };
        malformed.immutable_copy_work().unwrap();
        assert_eq!(
            vm.validate_immutable_input(&malformed, &ty)
                .unwrap_err()
                .kind,
            ErrorKind::Type
        );
    }
    vm.validate_immutable_input(&value, &list(Primitive::Bool))
        .unwrap();
}

#[test]
fn associated_list_domains_are_prepared_before_elements_and_retained_at_completion() {
    let package = package();
    let projection = Term::AssociatedType {
        origin: Box::new(nir::AssociatedTypeOrigin {
            interface: id(80),
            member: id(81),
        }),
        arguments: vec![],
        subject: Box::new(Term::Primitive(Primitive::Bool)),
    };
    let contextual = Term::NormalForm {
        head: id(2),
        sort: nir::Sort::Type,
        arguments: vec![projection.clone()],
    };
    let resolver = |_: &Expr, fuel: &mut u64| {
        *fuel -= 1;
        Ok(AssociatedSelection::Initializer(
            nir::associated_initializers::AssociatedInitializer::new(
                expr(
                    Term::Primitive(Primitive::Type),
                    K::TypeValue(Term::Primitive(Primitive::Bool)),
                ),
                &mut 1000,
            )
            .unwrap(),
        ))
    };
    let input = LocalId {
        owner: 82,
        index: 0,
    };
    let trace = LocalId {
        owner: 81,
        index: 0,
    };
    let invalid = expr(
        contextual.clone(),
        K::TypeList(vec![expr(
            Term::Primitive(Primitive::Char),
            K::Block {
                statements: vec![expr(
                    Term::Primitive(Primitive::Void),
                    K::Assign {
                        place: Place {
                            root: trace,
                            fields: vec![],
                        },
                        value: Box::new(expr(
                            Term::Primitive(Primitive::Bool),
                            K::Literal(Literal::Bool(true)),
                        )),
                    },
                )],
                result: Some(Box::new(expr(
                    Term::Primitive(Primitive::Char),
                    K::Literal(Literal::Char('x')),
                ))),
            },
        )]),
    );
    for compiled in [false, true] {
        let mut vm = Interpreter::for_comptime(&package, Budget::default())
            .unwrap()
            .with_associated_resolver(&resolver);
        let mut environment =
            Environment::from([(trace, Value::Bool(false)), (input, Value::Bool(true))]);
        assert_eq!(
            run(&mut vm, &invalid, &mut environment, compiled)
                .unwrap_err()
                .kind,
            ErrorKind::Type
        );
        assert_eq!(environment[&trace], Value::Bool(false));
        for fields in [
            vec![],
            vec![expr(
                Term::Primitive(Primitive::Bool),
                K::Literal(Literal::Bool(true)),
            )],
            vec![expr(projection.clone(), K::Local(input))],
        ] {
            let count = fields.len();
            let body = expr(contextual.clone(), K::TypeList(fields));
            let Flow::Value(Value::List { ty, values }) =
                run(&mut vm, &body, &mut environment, compiled).unwrap()
            else {
                panic!()
            };
            assert_eq!(ty, list(Primitive::Bool));
            assert_eq!(values.len(), count);
            assert!(values.iter().all(|value| *value == Value::Bool(true)));
        }
        assert!(vm.active_associated_initializers.is_empty());
    }
}

#[test]
fn associated_list_operations_retain_domains_across_reads_and_writes() {
    let package = package();
    let projection = Term::AssociatedType {
        origin: Box::new(nir::AssociatedTypeOrigin {
            interface: id(80),
            member: id(81),
        }),
        arguments: vec![],
        subject: Box::new(Term::Primitive(Primitive::Bool)),
    };
    let contextual = Term::NormalForm {
        head: id(2),
        sort: nir::Sort::Type,
        arguments: vec![projection.clone()],
    };
    let resolver = |_: &Expr, fuel: &mut u64| {
        *fuel -= 1;
        Ok(AssociatedSelection::Initializer(
            nir::associated_initializers::AssociatedInitializer::new(
                expr(
                    Term::Primitive(Primitive::Type),
                    K::TypeValue(Term::Primitive(Primitive::Bool)),
                ),
                &mut 1000,
            )
            .unwrap(),
        ))
    };

    let input = LocalId {
        owner: 83,
        index: 0,
    };
    let local = expr(contextual.clone(), K::Local(input));
    let zero = expr(
        Term::Primitive(Primitive::Integer),
        K::Literal(Literal::Integer("0".into())),
    );
    let append = expr(
        Term::Primitive(Primitive::Void),
        K::Assign {
            place: Place {
                root: input,
                fields: vec![],
            },
            value: Box::new(expr(
                contextual.clone(),
                K::ListConcat(
                    Box::new(local.clone()),
                    Box::new(expr(
                        contextual.clone(),
                        K::TypeList(vec![expr(
                            Term::Primitive(Primitive::Bool),
                            K::Literal(Literal::Bool(false)),
                        )]),
                    )),
                ),
            )),
        },
    );
    for compiled in [false, true] {
        let mut vm = Interpreter::for_comptime(&package, Budget::default())
            .unwrap()
            .with_associated_resolver(&resolver);
        let original = Value::List {
            ty: list(Primitive::Bool),
            values: vec![Value::Bool(true)].into(),
        };
        let mut env = Environment::from([(input, original.clone())]);
        for wrapped in [false, true] {
            let receiver = if wrapped {
                expr(
                    contextual.clone(),
                    K::Block {
                        statements: vec![],
                        result: Some(Box::new(local.clone())),
                    },
                )
            } else {
                local.clone()
            };
            let index = expr(
                projection.clone(),
                K::TypeListIndex(Box::new(receiver.clone()), Box::new(zero.clone())),
            );
            assert!(matches!(
                run(&mut vm, &index, &mut env, compiled).unwrap(),
                Flow::Value(Value::Bool(true))
            ));
            let length = expr(
                Term::Primitive(Primitive::Integer),
                K::ListLength(Box::new(receiver.clone())),
            );
            let Flow::Value(Value::Integer(count)) =
                run(&mut vm, &length, &mut env, compiled).unwrap()
            else {
                panic!()
            };
            assert_eq!(count.to_u128().unwrap(), 1);
            let concat = expr(
                contextual.clone(),
                K::ListConcat(Box::new(receiver), Box::new(local.clone())),
            );
            let Flow::Value(Value::List { ty, values }) =
                run(&mut vm, &concat, &mut env, compiled).unwrap()
            else {
                panic!()
            };
            assert_eq!(ty, list(Primitive::Bool));
            assert_eq!(values.len(), 2);
            assert_eq!(env[&input], original);
        }
        // A rejected receiver does not poison preparation for a later invocation.
        env.insert(
            input,
            Value::List {
                ty: list(Primitive::Char),
                values: vec![Value::Char('x')].into(),
            },
        );
        let invalid = env[&input].clone();
        assert_eq!(
            run(&mut vm, &append, &mut env, compiled).unwrap_err().kind,
            ErrorKind::Type
        );
        assert_eq!(env[&input], invalid);
        env.insert(input, original);
        run(&mut vm, &append, &mut env, compiled).unwrap();
        let Value::List { ty, values } = &env[&input] else {
            panic!()
        };
        assert_eq!(*ty, list(Primitive::Bool));
        assert_eq!(
            values.iter().collect::<Vec<_>>(),
            vec![&Value::Bool(true), &Value::Bool(false)]
        );
        assert!(vm.active_associated_initializers.is_empty());
    }
}

#[test]
fn divergent_concat_operands_cannot_return_a_list_value() {
    let package = package();
    let input = LocalId {
        owner: 84,
        index: 0,
    };
    for compiled in [false, true] {
        for right_diverges in [false, true] {
            let ordinary = expr(list(Primitive::Bool), K::Local(input));
            let divergent = expr(Term::Primitive(Primitive::Never), K::Local(input));
            let (left, right) = if right_diverges {
                (ordinary, divergent)
            } else {
                (divergent, ordinary)
            };
            let body = expr(
                Term::Primitive(Primitive::Never),
                K::ListConcat(Box::new(left), Box::new(right)),
            );
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let original = Value::List {
                ty: list(Primitive::Bool),
                values: vec![Value::Bool(true)].into(),
            };
            let mut env = Environment::from([(input, original.clone())]);
            assert_eq!(
                run(&mut vm, &body, &mut env, compiled).unwrap_err().kind,
                ErrorKind::Type
            );
            assert_eq!(env[&input], original);
        }
    }
}

#[test]
fn machine_list_admission_keeps_signed_ranges_and_target_widths() {
    let warm = |element, fields: Vec<Value>| {
        let value = Value::List {
            ty: list(element),
            values: fields.into(),
        };
        value.immutable_copy_work().unwrap();
        value
    };
    let mut package = package();
    let native = warm(
        Primitive::Usize,
        vec![Value::UnsignedInteger(0), Value::UnsignedInteger(1 << 32)],
    );
    for (width, fits) in [(64, true), (32, false), (64, true)] {
        package.target = Some(nir::target::TargetData::new(width).unwrap());
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let result = vm.validate_immutable_input(&native, &list(Primitive::Usize));
        if fits {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
        }
    }
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    for (domain, edge, fits) in [
        (Primitive::I8, -128, true),
        (Primitive::I8, 127, true),
        (Primitive::I8, -129, false),
        (Primitive::I8, 128, false),
        (Primitive::I128, i128::MIN, true),
        (Primitive::I128, i128::MAX, true),
        (Primitive::U128, 1, false),
    ] {
        let value = warm(
            domain,
            vec![Value::SignedInteger(0), Value::SignedInteger(edge)],
        );
        let result = vm.validate_immutable_input(&value, &list(domain));
        if fits {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
        }
    }
    let ty = list(Primitive::U8);
    let mut prefix = warm(Primitive::U8, vec![Value::UnsignedInteger(0); 128]);
    let snapshot = prefix.clone();
    let suffix = warm(Primitive::U8, vec![Value::UnsignedInteger(u128::MAX)]);
    memory::append_list_checked(&mut prefix, suffix, |_, _| Ok(())).unwrap();
    assert_eq!(
        vm.validate_immutable_input(&prefix, &ty).unwrap_err().kind,
        ErrorKind::Type
    );
    vm.validate_immutable_input(&snapshot, &ty).unwrap();
    let Value::List { values, .. } = &mut prefix else {
        unreachable!()
    };
    values[128] = Value::UnsignedInteger(255);
    vm.validate_immutable_input(&prefix, &ty).unwrap();
}

#[test]
fn warmed_machine_list_admission_is_independent_of_prefix_length() {
    let package = package();
    let ty = list(Primitive::U64);
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let mut costs = Vec::new();
    for length in [16, 4096] {
        let value = Value::List {
            ty: ty.clone(),
            values: (0..length).map(Value::UnsignedInteger).collect(),
        };
        vm.validate_immutable_input(&value, &ty).unwrap();
        let before = vm.remaining_steps();
        vm.validate_immutable_input(&value, &ty).unwrap();
        costs.push(before - vm.remaining_steps());
    }
    assert_eq!(costs[0], costs[1]);
}
