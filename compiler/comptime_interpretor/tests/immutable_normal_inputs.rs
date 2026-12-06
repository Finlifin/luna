use comptime_interpretor::{Budget, ErrorKind, Event, Interpreter, Value};
use nir::program::{
    Expr, ExprKind as K, Function, FunctionPhase, Literal, LocalId, Package, SourceRange,
};
use nir::{DeclarationId, Primitive, Term};

fn id(local: u32) -> DeclarationId {
    DeclarationId { package: 5, local }
}

fn boolean() -> Term {
    Term::Primitive(Primitive::Bool)
}

fn function(local: u32, parameters: Vec<LocalId>, body: Expr) -> Function {
    Function {
        interface: nir::program::FunctionDeclaration {
            source: nir::program::SourceRange { start: 0, end: 0 },
            phase: FunctionPhase::Comptime,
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
            declaration: id(local),
            name: format!("f{local}"),
            signature: Term::Function {
                parameters: parameters
                    .iter()
                    .map(|_| nir::Parameter {
                        sort: nir::Sort::Runtime,
                        ty: body.ty.clone(),
                    })
                    .collect(),
                result: Box::new(body.ty.clone()),
            },
            parameters,
            env_parameters: vec![],
            defaults: vec![],
        },
        body,
        runtime_deliveries: Default::default(),
    }
}

fn callable() -> Term {
    Term::Function {
        parameters: vec![],
        result: Box::new(boolean()),
    }
    .with_comptime_phase(true)
}

fn world() -> Package {
    let source = SourceRange { start: 1, end: 2 };
    let binding = LocalId { owner: 2, index: 0 };
    Package {
        functions: vec![
            function(
                1,
                vec![],
                Expr {
                    source,
                    ty: callable(),
                    kind: K::Function(id(3)),
                },
            ),
            function(
                2,
                vec![binding],
                Expr {
                    source,
                    ty: callable(),
                    kind: K::Local(binding),
                },
            ),
            function(
                3,
                vec![],
                Expr {
                    source,
                    ty: boolean(),
                    kind: K::Literal(Literal::Bool(true)),
                },
            ),
        ]
        .into(),
        ..Default::default()
    }
}

#[test]
fn immutable_decode_never_runs_a_factory_even_when_nested() {
    let world = world();
    let mut vm = Interpreter::for_comptime(&world, Budget::default()).unwrap();
    let snapshot = Term::ClosureSnapshot {
        factory: id(1),
        arguments: vec![],
    };
    let optional = Term::Optional(Box::new(callable()));
    for (term, ty) in [
        (snapshot.clone(), callable()),
        (
            Term::FunctionValue {
                declaration: id(3),
                arguments: vec![],
            },
            callable(),
        ),
        (
            nir::objects::value(vec![nir::objects::entry(
                Some("callback"),
                callable(),
                snapshot.clone(),
            )]),
            Term::Primitive(Primitive::Object),
        ),
        (
            Term::TupleValue(vec![snapshot.clone()]),
            Term::Tuple(vec![callable()]),
        ),
        (
            Term::OptionalValue {
                ty: Box::new(optional.clone()),
                value: Some(Box::new(snapshot.clone())),
            },
            optional,
        ),
    ] {
        assert_eq!(
            vm.decode_immutable_input(&term, &ty).unwrap_err().kind,
            ErrorKind::Type
        );
        assert!(vm.events().is_empty());
    }
    // The ordinary invocation transport still reconstructs explicit snapshots.
    let value = vm
        .invoke_with_normal_arguments(id(2), vec![(callable(), snapshot)])
        .unwrap();
    assert!(matches!(value, Value::Function(_) | Value::Closure(_)));
    assert!(
        vm.events()
            .iter()
            .any(|event| matches!(event,Event::EnterFunction(declaration) if *declaration==id(1)))
    );
}

#[test]
fn immutable_decode_checks_scalar_domain_and_recovers_after_rejection() {
    let world = Package::default();
    let mut vm = Interpreter::for_comptime(&world, Budget::default()).unwrap();
    let int = |value| Term::Integer(comptime_runtime::Integer::from_u128(value));
    assert!(
        vm.decode_immutable_input(&int(256), &Term::Primitive(Primitive::U8))
            .is_err()
    );
    assert!(
        vm.decode_immutable_input(&Term::Symbol("wrong".into()), &boolean())
            .is_err()
    );
    assert_eq!(
        vm.decode_immutable_input(&Term::Bool(true), &boolean())
            .unwrap(),
        Value::Bool(true)
    );
    assert!(vm.events().is_empty());
}

#[test]
fn immutable_decode_requires_comptime_and_consumes_budget() {
    let world = Package::default();
    let mut runtime = Interpreter::new(&world, Budget::default()).unwrap();
    assert_eq!(
        runtime
            .decode_immutable_input(&Term::Bool(true), &boolean())
            .unwrap_err()
            .kind,
        ErrorKind::PhaseMismatch
    );
    let mut vm = Interpreter::for_comptime(&world, Budget::default()).unwrap();
    let before = vm.remaining_steps();
    vm.decode_immutable_input(&Term::Bool(true), &boolean())
        .unwrap();
    assert!(vm.remaining_steps() < before);
    let mut vm = Interpreter::for_comptime(&world, Budget::default()).unwrap();
    vm.charge_preparation(vm.remaining_steps() as usize)
        .unwrap();
    assert_eq!(
        vm.decode_immutable_input(&Term::Bool(true), &boolean())
            .unwrap_err()
            .kind,
        ErrorKind::StepsExhausted
    );
}

#[test]
fn metadata_lookup_evaluates_selector_once_and_admits_only_selected_input() {
    let source = SourceRange { start: 40, end: 50 };
    let string = Term::Primitive(Primitive::Str);
    let selector = function(
        10,
        vec![],
        Expr {
            source,
            ty: string.clone(),
            kind: K::Literal(Literal::String("dep".into())),
        },
    );
    let lookup = function(
        11,
        vec![],
        Expr {
            source,
            ty: boolean(),
            kind: K::BuildMetadata {
                owner: 5,
                selector: Box::new(Expr {
                    source,
                    ty: string.clone(),
                    kind: K::Call {
                        parameter_bindings: vec![],
                        arguments: vec![],
                        env_arguments: vec![],
                        callee: Box::new(Expr {
                            source,
                            ty: Term::Function {
                                parameters: vec![],
                                result: Box::new(string),
                            }
                            .with_comptime_phase(true),
                            kind: K::Function(id(10)),
                        }),
                    },
                }),
                entries: vec![
                    (
                        "unused".into(),
                        8,
                        Some(Term::ClosureSnapshot {
                            factory: id(1),
                            arguments: vec![],
                        }),
                    ),
                    ("dep".into(), 9, Some(Term::Bool(true))),
                ],
            },
        },
    );
    let mut package = world();
    package.functions.extend([selector, lookup]);
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert_eq!(vm.invoke(id(11), vec![]).unwrap(), Value::Bool(true));
    assert_eq!(
        vm.events()
            .iter()
            .filter(
                |event| matches!(event, Event::EnterFunction(declaration) if *declaration == id(10))
            )
            .count(),
        1
    );
    assert!(
        !vm.events().iter().any(
            |event| matches!(event, Event::EnterFunction(declaration) if *declaration == id(1))
        )
    );
}

#[test]
fn metadata_lookup_distinguishes_missing_alias_input_and_bad_value() {
    let source = SourceRange { start: 40, end: 50 };
    let mut package = Package::default();
    for (index, alias) in ["unknown", "missing", "invalid", "valid"]
        .into_iter()
        .enumerate()
    {
        package.functions.push(function(
            20 + index as u32,
            vec![],
            Expr {
                source,
                ty: boolean(),
                kind: K::BuildMetadata {
                    owner: 5,
                    selector: Box::new(Expr {
                        source,
                        ty: Term::Primitive(Primitive::Str),
                        kind: K::Literal(Literal::String(alias.into())),
                    }),
                    entries: vec![
                        ("missing".into(), 8, None),
                        ("invalid".into(), 9, Some(Term::Symbol("wrong".into()))),
                        ("valid".into(), 10, Some(Term::Bool(false))),
                    ],
                },
            },
        ));
    }
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    for (index, provider, alias) in [(20, None, "unknown"), (21, Some(8), "missing")] {
        let error = vm.invoke(id(index), vec![]).unwrap_err();
        assert_eq!(error.source, Some(source));
        assert_eq!(
            error.kind,
            ErrorKind::BuildMetadataUnavailable {
                owner: 5,
                provider,
                alias: alias.into()
            }
        );
    }
    assert_eq!(vm.invoke(id(22), vec![]).unwrap_err().kind, ErrorKind::Type);
    assert_eq!(vm.invoke(id(23), vec![]).unwrap(), Value::Bool(false));
}

#[test]
fn metadata_ir_checks_phase_aliases_and_escaped_dump() {
    let source = SourceRange { start: 40, end: 50 };
    let mut package = Package {
        functions: vec![function(
            30,
            vec![],
            Expr {
                source,
                ty: boolean(),
                kind: K::BuildMetadata {
                    owner: 5,
                    selector: Box::new(Expr {
                        source,
                        ty: Term::Primitive(Primitive::Str),
                        kind: K::Literal(Literal::String("a\\b".into())),
                    }),
                    entries: vec![("a\\b".into(), 9, Some(Term::Bool(true)))],
                },
            },
        )]
        .into(),
        ..Default::default()
    };
    nir::phases::validate(&package).unwrap();
    let dump = package.functions[0].body.to_string();
    assert!(dump.contains("(build-metadata (owner 5)"));
    assert!(dump.contains(r#"(alias "a\\b")"#));
    package.functions[0].phase = FunctionPhase::Runtime;
    assert!(nir::phases::validate(&package).is_err());
    package.functions[0].phase = FunctionPhase::Comptime;
    let K::BuildMetadata { entries, .. } = &mut package.functions[0].body.kind else {
        unreachable!()
    };
    entries.push(entries[0].clone());
    assert!(nir::phases::validate(&package).is_err());
}

fn callable_normal_form_world() -> Package {
    let mut package = world();
    package.normal_forms.push(nir::normal_forms::Head {
        declaration: id(20),
        collector: None,
        role: nir::normal_forms::Role::Opaque,
        parameters: vec![nir::normal_forms::Parameter {
            declaration: id(21),
            binding: LocalId {
                owner: 20,
                index: 0,
            },
            kind: nir::normal_forms::Kind::Value,
            ty: callable(),
        }],
        requirements: vec![],
    });
    package
}

fn callable_normal_form(declaration: DeclarationId, arguments: Vec<Term>) -> Term {
    Term::NormalForm {
        head: id(20),
        sort: nir::Sort::Type,
        arguments: vec![Term::FunctionValue {
            declaration,
            arguments,
        }],
    }
}

#[test]
fn frozen_callable_type_inputs_need_declaration_signature_evidence_without_execution() {
    let package = callable_normal_form_world();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let ty = Term::Primitive(Primitive::Type);
    let valid = callable_normal_form(id(3), vec![]);
    assert_eq!(
        vm.decode_immutable_input(&valid, &ty).unwrap(),
        Value::Type(valid.clone())
    );
    for invalid in [
        callable_normal_form(id(99), vec![]),
        callable_normal_form(id(1), vec![]),
        callable_normal_form(id(2), vec![]),
        callable_normal_form(id(3), vec![boolean()]),
    ] {
        assert!(
            vm.decode_immutable_input(&invalid, &ty).is_err(),
            "{invalid}"
        );
        assert!(vm.decode_immutable_input(&valid, &ty).is_ok());
    }
    assert!(vm.events().is_empty());
}

#[test]
fn frozen_callable_type_inputs_check_contracts_phase_and_safety() {
    for (phase, is_unsafe, requirement, expected) in [
        (FunctionPhase::Runtime, false, true, ErrorKind::Type),
        (FunctionPhase::Comptime, true, true, ErrorKind::Type),
        (
            FunctionPhase::Comptime,
            false,
            false,
            ErrorKind::TypeContractRejected,
        ),
    ] {
        let mut package = callable_normal_form_world();
        package.functions.drain(0..2);
        package.functions[0].phase = phase;
        package.functions[0].is_unsafe = is_unsafe;
        package.functions[0].requirements = vec![nir::program::TypePredicate::Bool(requirement)];
        if phase == FunctionPhase::Runtime {
            let runtime = package.functions.remove(0);
            package
                .runtime_function_identities
                .push(nir::program::RuntimeFunctionIdentity {
                    source: nir::program::SourceRange { start: 0, end: 0 },
                    requirements: vec![],
                    capabilities: vec![],
                    declaration: runtime.declaration,
                    type_parameters: runtime.interface.type_parameters,
                    signature: runtime.interface.signature,
                });
        }
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        assert_eq!(
            vm.decode_immutable_input(
                &callable_normal_form(id(3), vec![]),
                &Term::Primitive(Primitive::Type),
            )
            .unwrap_err()
            .kind,
            expected
        );
        assert!(vm.events().is_empty());
    }
}

#[test]
fn named_comptime_identity_resolves_in_receiving_vm_and_rechecks_contracts() {
    let mut package = world();
    let source = SourceRange { start: 1, end: 2 };
    let callback = LocalId { owner: 4, index: 0 };
    let mut consumer = function(
        4,
        vec![callback],
        Expr {
            source,
            ty: boolean(),
            kind: K::Call {
                callee: Box::new(Expr {
                    source,
                    ty: callable(),
                    kind: K::Local(callback),
                }),
                arguments: vec![],
                env_arguments: vec![],
                parameter_bindings: vec![],
            },
        },
    );
    consumer.signature = Term::Function {
        parameters: vec![nir::Parameter {
            sort: nir::Sort::Runtime,
            ty: callable(),
        }],
        result: Box::new(boolean()),
    };
    package.functions.push(consumer);
    package.functions[2].type_parameters = vec![id(30)];
    let descriptor = || Value::FunctionInstance {
        declaration: id(3),
        arguments: vec![boolean()],
    };
    let mut tree = Interpreter::new(&package, Budget::default()).unwrap();
    assert_eq!(
        tree.invoke(id(4), vec![descriptor()]).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(tree.bytecode_invocations(), 0);
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert_eq!(
        vm.invoke(id(4), vec![descriptor()]).unwrap(),
        Value::Bool(true)
    );
    assert!(vm.bytecode_invocations() > 0);
    assert!(
        vm.events()
            .iter()
            .any(|event| matches!(event, Event::EnterFunction(d) if *d == id(3)))
    );
    for arguments in [vec![], vec![Term::Bool(true)]] {
        assert!(
            vm.invoke(
                id(4),
                vec![Value::FunctionInstance {
                    declaration: id(3),
                    arguments
                }]
            )
            .is_err()
        );
    }
    assert_eq!(
        vm.invoke(id(4), vec![descriptor()]).unwrap(),
        Value::Bool(true)
    );
    drop(vm);

    // The same transported identity resolves against the new world, not a
    // specialized body retained from its producer or a previous VM.
    package.functions[2].body.kind = K::Literal(Literal::Bool(false));
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert_eq!(
        vm.invoke(id(4), vec![descriptor()]).unwrap(),
        Value::Bool(false)
    );
    drop(vm);
    package.functions[2]
        .requirements
        .push(nir::program::TypePredicate::Equal(
            boolean(),
            Term::Primitive(Primitive::Char),
        ));
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert!(vm.invoke(id(4), vec![descriptor()]).is_err());
    assert!(
        !vm.events()
            .iter()
            .any(|event| matches!(event, Event::EnterFunction(d) if *d == id(3)))
    );
}

#[test]
fn contextual_closure_snapshots_check_context_and_signature_dependencies() {
    use std::collections::BTreeSet;
    let signature = Term::Function {
        parameters: vec![],
        result: Box::new(Term::Primitive(nir::Primitive::Bool)),
    };
    let pending = Term::ContextualClosure {
        context: Box::new(Term::Rigid {
            declaration: nir::DeclarationId {
                package: 99,
                local: 1,
            },
            sort: nir::Sort::ComptimeValue,
        }),
        signature: Box::new(signature.clone()),
    };
    let check = |term: &Term| {
        comptime_interpretor::validate_snapshot_term(
            term,
            &mut comptime_runtime::Budget::default(),
            &BTreeSet::new(),
        )
    };
    assert!(check(&pending).is_err());
    let unavailable = Term::ContextualClosure {
        context: Box::new(Term::ClosureContextValue(vec![])),
        signature: Box::new(Term::Function {
            parameters: vec![],
            result: Box::new(Term::NormalForm {
                head: nir::DeclarationId {
                    package: 99,
                    local: 2,
                },
                sort: nir::Sort::Type,
                arguments: vec![Term::Runtime(nir::RuntimeId {
                    instance: 99,
                    local: 3,
                })],
            }),
        }),
    };
    assert!(check(&unavailable).is_err());
    let complete = Term::ContextualClosure {
        context: Box::new(Term::ClosureContextValue(vec![Term::Primitive(
            nir::Primitive::Bool,
        )])),
        signature: Box::new(signature),
    };
    check(&complete).unwrap();
    let quantified = Term::Function {
        parameters: vec![nir::Parameter {
            sort: nir::Sort::ComptimeValue,
            ty: Term::ClosureContextType,
        }],
        result: Box::new(Term::ContextualClosure {
            context: Box::new(Term::Bound {
                depth: 0,
                index: 0,
                sort: nir::Sort::ComptimeValue,
            }),
            signature: Box::new(Term::Function {
                parameters: vec![],
                result: Box::new(Term::Primitive(nir::Primitive::Bool)),
            }),
        }),
    };
    check(&quantified).unwrap();
}

#[test]
fn immutable_function_references_check_the_current_declaration_world() {
    let world = world();
    let value = Value::Tuple(vec![Value::Function(id(3))]);
    let ty = Term::Tuple(vec![callable()]);
    assert!(value.immutable_copy_work().is_some());
    let mut vm = Interpreter::for_comptime(&world, Budget::default()).unwrap();
    vm.validate_immutable_input(&value, &ty).unwrap();
    let empty = Package::default();
    let mut missing = Interpreter::for_comptime(&empty, Budget::default()).unwrap();
    assert!(missing.validate_immutable_input(&value, &ty).is_err());
    let mut changed = world.clone();
    changed.functions[2].phase = FunctionPhase::Runtime;
    changed
        .functions
        .retain(|function| function.declaration == id(3));
    let mut wrong_phase = Interpreter::for_comptime(&changed, Budget::default()).unwrap();
    assert!(wrong_phase.validate_immutable_input(&value, &ty).is_err());
    vm.validate_immutable_input(&value, &ty).unwrap();
}

#[test]
fn a_nested_named_callable_freezes_by_identity_and_keeps_its_live_handle_local() {
    let world = world();
    let key = |local| iir::InstanceKey {
        declaration: id(local),
        arguments: vec![].into(),
    };
    let graph = iir::Package {
        roots: vec![key(1)],
        functions: world
            .functions
            .iter()
            .cloned()
            .map(|function| iir::FunctionInstance::new(key(function.declaration.local), function))
            .collect(),
        ..Default::default()
    };
    for bytecode in [false, true] {
        let mut vm = if bytecode {
            Interpreter::from_iir_for_comptime(&graph, Budget::default())
        } else {
            Interpreter::from_iir_for_comptime_tree(&graph, Budget::default())
        }
        .unwrap();
        let value = vm.invoke_instance(&key(1), vec![]).unwrap();
        let value = Value::Tuple(vec![value]);
        let frozen = value
            .clone()
            .into_scoped_invocation_term(
                &mut comptime_runtime::Budget::default(),
                &Default::default(),
            )
            .unwrap();
        assert_eq!(
            frozen,
            Term::TupleValue(vec![Term::FunctionValue {
                declaration: id(3),
                arguments: vec![],
            }])
        );
        let ty = Term::Tuple(vec![callable()]);
        vm.validate_immutable_input(&value, &ty).unwrap();
        let mut foreign = Interpreter::from_iir_for_comptime(&graph, Budget::default()).unwrap();
        // Preparing the same declaration and signature does not transfer body
        // authority. Explicit normal-term transport remains a separate API.
        let own = Value::Tuple(vec![foreign.invoke_instance(&key(1), vec![]).unwrap()]);
        assert_eq!(
            foreign
                .validate_immutable_input(&value, &ty)
                .unwrap_err()
                .kind,
            ErrorKind::Type
        );
        foreign.validate_immutable_input(&own, &ty).unwrap();
        vm.charge_preparation(vm.remaining_steps() as usize)
            .unwrap();
        assert_eq!(
            vm.validate_immutable_input(&value, &ty).unwrap_err().kind,
            ErrorKind::StepsExhausted
        );
    }
}

#[test]
fn immutable_function_handles_recheck_formation_contracts() {
    for instance in [false, true] {
        let mut package = world();
        package
            .functions
            .retain(|function| function.declaration == id(3));
        package.functions[0].requirements = vec![nir::program::TypePredicate::Bool(false)];
        let value = Value::Tuple(vec![if instance {
            Value::FunctionInstance {
                declaration: id(3),
                arguments: vec![],
            }
        } else {
            Value::Function(id(3))
        }]);
        let ty = Term::Tuple(vec![callable()]);
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        assert_eq!(
            vm.validate_immutable_input(&value, &ty).unwrap_err().kind,
            ErrorKind::TypeContractRejected
        );
        assert!(vm.events().is_empty());
        package.functions[0].requirements = vec![nir::program::TypePredicate::Bool(true)];
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        vm.validate_immutable_input(&value, &ty).unwrap();
        assert!(vm.events().is_empty());
    }
}

#[test]
fn snapshot_validation_and_callable_export_preserve_observation_failures() {
    use std::collections::BTreeSet;
    let types = BTreeSet::new();
    let nested = |depth| (0..depth).fold(boolean(), |ty, _| Term::Optional(Box::new(ty)));
    let check = |argument: &Term, steps| {
        let mut budget = comptime_runtime::Budget {
            steps,
            ..Default::default()
        };
        let result = comptime_interpretor::validate_snapshot_term(argument, &mut budget, &types);
        (result, budget.steps)
    };
    let freeze = |argument: Term, steps| {
        let value = Value::FunctionInstance {
            declaration: id(8),
            arguments: vec![argument],
        };
        let mut budget = comptime_runtime::Budget {
            steps,
            ..Default::default()
        };
        let result = value.into_scoped_invocation_term(&mut budget, &types);
        (result, budget.steps)
    };
    let valid = nested(8);
    assert_eq!(check(&valid, 3), (Err(ErrorKind::StepsExhausted), 0));
    assert_eq!(
        freeze(valid.clone(), 4),
        (Err(ErrorKind::StepsExhausted), 0)
    );
    let (checked, remaining) = check(&valid, 100);
    checked.unwrap();
    let (term, exported_remaining) = freeze(valid.clone(), 101);
    assert_eq!(
        term.unwrap(),
        Term::FunctionValue {
            declaration: id(8),
            arguments: vec![valid]
        }
    );
    assert_eq!(exported_remaining, remaining);
    for (term, expected) in [
        (nested(129), ErrorKind::DepthExhausted),
        (
            Term::String("x".repeat(100_001).into()),
            ErrorKind::RepresentationSizeLimit,
        ),
        (
            Term::Bound {
                depth: 0,
                index: 0,
                sort: nir::Sort::Type,
            },
            ErrorKind::Type,
        ),
    ] {
        assert_eq!(check(&term, 1_000_000).0.unwrap_err(), expected);
        assert_eq!(freeze(term, 1_000_000).0.unwrap_err(), expected);
    }
}
