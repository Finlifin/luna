use comptime_interpretor::{Budget, ErrorKind, Interpreter, Value};
use nir::program::{
    Expr, ExprKind as K, Function, FunctionPhase, Package, RuntimeFunctionIdentity, SourceRange,
};
use nir::{DeclarationId, Primitive, Sort, Term};

fn id(local: u32) -> DeclarationId {
    DeclarationId { package: 1, local }
}

fn signature(result: Term) -> Term {
    Term::Function {
        parameters: vec![],
        result: Box::new(result),
    }
}

fn package() -> Package {
    let callable = signature(Term::Primitive(Primitive::Bool));
    Package {
        runtime_function_identities: vec![RuntimeFunctionIdentity {
            source: nir::program::SourceRange { start: 0, end: 0 },
            requirements: vec![],
            capabilities: vec![],
            declaration: id(2),
            type_parameters: vec![id(3)],
            signature: signature(Term::Rigid {
                declaration: id(3),
                sort: Sort::Type,
            }),
        }],
        functions: vec![Function {
            interface: nir::program::FunctionDeclaration {
                source: nir::program::SourceRange { start: 0, end: 0 },
                declaration: id(1),
                name: "obtain".into(),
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
                signature: signature(callable.clone()),
                parameters: vec![],
                env_parameters: vec![],
                defaults: vec![],
            },
            body: Expr {
                source: SourceRange { start: 1, end: 2 },
                ty: callable,
                kind: K::FunctionInstance {
                    declaration: id(2),
                    arguments: vec![Term::Primitive(Primitive::Bool)],
                },
            },
            runtime_deliveries: Default::default(),
        }]
        .into(),
        ..Default::default()
    }
}

#[test]
fn runtime_identity_is_typed_transport_without_a_body() {
    let package = package();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let value = vm.invoke(id(1), vec![]).unwrap();
    assert_eq!(
        value,
        Value::FunctionInstance {
            declaration: id(2),
            arguments: vec![Term::Primitive(Primitive::Bool)]
        }
    );
    assert!(format!("{package}").contains("(runtime-function-identity"));
    assert!(format!("{value}").starts_with("(function-instance "));
    assert_eq!(
        vm.invoke(id(2), vec![]).unwrap_err().kind,
        ErrorKind::PhaseMismatch
    );
}

#[test]
fn receiving_world_rechecks_projected_function_obligations() {
    use comptime_interpretor::ContractOutcome;
    use nir::program::{TraitRequirement, TypePredicate};
    use std::cell::Cell;

    let mut package = package();
    let parameter = Term::Rigid {
        declaration: id(3),
        sort: Sort::Type,
    };
    let boolean = Term::Primitive(Primitive::Bool);
    let identity = &mut package.runtime_function_identities[0];
    identity
        .requirements
        .push(TypePredicate::Equal(parameter.clone(), boolean.clone()));
    identity.capabilities.push(TraitRequirement {
        subject: parameter,
        interface: id(9),
        interface_arguments: vec![],
    });
    let answer = Cell::new(ContractOutcome::Satisfied);
    let solver = |predicate: &TypePredicate, _: &mut u64| match predicate {
        TypePredicate::Equal(left, right) => {
            assert_eq!(right, &boolean);
            Ok(if left == right {
                ContractOutcome::Satisfied
            } else {
                ContractOutcome::Rejected
            })
        }
        TypePredicate::Trait(requirement) => {
            assert_eq!(requirement.subject, boolean);
            assert_eq!(requirement.interface, id(9));
            Ok(answer.get())
        }
        unexpected => panic!("unexpected formation obligation {unexpected}"),
    };
    let mut vm = Interpreter::for_comptime(&package, Budget::default())
        .unwrap()
        .with_budgeted_type_solver(&solver);
    let value = vm.invoke(id(1), vec![]).unwrap();
    for (outcome, expected) in [
        (ContractOutcome::Unknown, ErrorKind::TypeContractUnresolved),
        (ContractOutcome::Rejected, ErrorKind::TypeContractRejected),
    ] {
        answer.set(outcome);
        assert_eq!(vm.invoke(id(1), vec![]).unwrap_err().kind, expected);
        assert_eq!(
            vm.validate_immutable_input(&value, &signature(boolean.clone()))
                .unwrap_err()
                .kind,
            expected
        );
    }
    answer.set(ContractOutcome::Satisfied);
    vm.validate_immutable_input(&value, &signature(boolean.clone()))
        .unwrap();
    let byte = Term::Primitive(Primitive::U8);
    let wrong = Value::FunctionInstance {
        declaration: id(2),
        arguments: vec![byte.clone()],
    };
    assert!(
        vm.validate_immutable_input(&wrong, &signature(byte))
            .is_err()
    );
}

#[test]
fn runtime_identity_snapshots_validate_scope_and_recover_after_budget_failure() {
    let value = Value::FunctionInstance {
        declaration: id(2),
        arguments: vec![Term::Rigid {
            declaration: id(3),
            sort: Sort::Type,
        }],
    };
    let scope = std::collections::BTreeSet::from([id(3)]);
    let original = value.clone();
    assert_eq!(
        value.validate_callable_identity_snapshot(
            &mut comptime_runtime::Budget::default(),
            &Default::default()
        ),
        Err(ErrorKind::Type)
    );
    assert_eq!(
        value.validate_callable_identity_snapshot(
            &mut comptime_runtime::Budget {
                steps: 0,
                max_limbs: 4096
            },
            &scope
        ),
        Err(ErrorKind::StepsExhausted)
    );
    value
        .validate_callable_identity_snapshot(&mut comptime_runtime::Budget::default(), &scope)
        .unwrap();
    assert_eq!(value, original);
    for argument in [
        Term::Rigid {
            declaration: id(3),
            sort: Sort::ComptimeValue,
        },
        Term::ListConcat {
            ty: Box::new(Term::NormalForm {
                head: nir::DeclarationId {
                    package: 91,
                    local: 9,
                },
                sort: nir::Sort::Type,
                arguments: vec![Term::Primitive(nir::Primitive::Type)],
            }),
            parts: vec![Term::TupleValue(vec![])],
        },
    ] {
        let unresolved = Value::FunctionInstance {
            declaration: id(2),
            arguments: vec![argument],
        };
        assert_eq!(
            unresolved.validate_callable_identity_snapshot(
                &mut comptime_runtime::Budget::default(),
                &scope
            ),
            Err(ErrorKind::Type)
        );
    }
}

#[test]
fn malformed_identity_catalogs_and_instances_are_rejected() {
    let mut duplicate = package();
    duplicate
        .runtime_function_identities
        .push(duplicate.runtime_function_identities[0].clone());
    assert!(nir::phases::validate(&duplicate).is_err());
    assert!(Interpreter::new(&duplicate, Budget::default()).is_err());
    let mut collision = package();
    collision.runtime_function_identities[0].declaration = id(1);
    assert!(Interpreter::for_comptime(&collision, Budget::default()).is_err());
    let mut wrong_arity = package();
    if let K::FunctionInstance { arguments, .. } = &mut wrong_arity.functions[0].body.kind {
        arguments.clear();
    }
    let mut vm = Interpreter::for_comptime(&wrong_arity, Budget::default()).unwrap();
    assert_eq!(vm.invoke(id(1), vec![]).unwrap_err().kind, ErrorKind::Type);
}

#[test]
fn an_identity_cannot_be_called_even_without_the_comptime_entry_gate() {
    let mut package = package();
    let callee = package.functions[0].body.clone();
    package.functions[0].signature = signature(Term::Primitive(Primitive::Bool));
    package.functions[0].body = Expr {
        source: callee.source,
        ty: Term::Primitive(Primitive::Bool),
        kind: K::Call {
            callee: Box::new(callee),
            arguments: vec![],
            env_arguments: vec![],
            parameter_bindings: vec![],
        },
    };
    assert!(Interpreter::for_comptime(&package, Budget::default()).is_err());
    let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
    assert_eq!(
        vm.invoke(id(1), vec![]).unwrap_err().kind,
        ErrorKind::PhaseMismatch
    );
}

fn trait_package() -> Package {
    let mut package = package();
    package.traits.push(nir::program::Trait {
        comptime_only: false,
        parameter_types: Vec::new(),
        associated: vec![],
        requirements: vec![],
        capabilities: vec![],
        type_parameters: vec![],
        declaration: id(4),
        parents: vec![],
        self_parameter: id(4),
        name: "Factory".into(),
        methods: vec![nir::program::MethodContract {
            source: nir::program::SourceRange { start: 0, end: 0 },
            phase: Default::default(),
            is_quote: false,
            is_optional: false,
            pure: false,
            is_unsafe: false,
            is_spec: false,
            type_arguments: vec![],
            type_parameters: vec![id(3)],
            capabilities: vec![],
            program: Default::default(),
            parameter_bindings: vec![],
            by_value_receiver: false,
            by_reference_receiver: false,
            declaration: id(5),
            name: "make".into(),
            signature: package.runtime_function_identities[0]
                .signature
                .clone()
                .into(),
            requirements: vec![],
            default: None,
        }],
    });
    package.implementations.push(nir::program::Implementation {
        phases: Default::default(),
        associated_initializers: vec![],
        parameter_types: vec![],
        associated: vec![],
        interface_arguments: vec![],
        capabilities: vec![],
        type_parameters: vec![],
        requirements: vec![],
        declaration: id(6),
        subject: Term::Primitive(Primitive::Bool),
        interface: Some(id(4)),
        methods: vec![("make".into(), id(2))],
    });
    package.functions[0].body.kind = K::TraitMethod {
        interface: id(4),
        interface_arguments: vec![],
        subject: Term::Primitive(Primitive::Bool),
        member: id(5),
        method_arguments: vec![Term::Primitive(Primitive::Bool)],
    };
    package
}

#[test]
fn body_free_trait_method_retains_the_interface_origin() {
    let package = trait_package();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let value = vm.invoke(id(1), vec![]).unwrap();
    assert_eq!(
        value,
        Value::RuntimeTraitMethod(Box::new(comptime_interpretor::TraitMethodIdentity {
            interface: id(4).into(),
            subject: Term::Primitive(Primitive::Bool),
            member: id(5),
            method_arguments: vec![Term::Primitive(Primitive::Bool)],
        }))
    );
    assert!(format!("{value}").starts_with("(runtime-trait-method "));
}

#[test]
fn runtime_method_transport_uses_the_completed_member_domain() {
    let mut package = trait_package();
    let ty = Term::Primitive(Primitive::Type);
    let boolean = Term::Primitive(Primitive::Bool);
    let domain = Term::Rigid {
        declaration: id(3),
        sort: Sort::Type,
    };
    let params = vec![id(3), id(70)];
    let method = &mut package.traits[0].methods[0];
    method.type_parameters = params.clone();
    method.signature = signature(boolean.clone()).into();
    method.requirements.push(nir::program::TypePredicate::Equal(
        domain.clone(),
        ty.clone(),
    ));
    let identity = &mut package.runtime_function_identities[0];
    identity.type_parameters = params.clone();
    identity.signature = signature(boolean.clone());
    package
        .function_parameters
        .push(nir::function_parameters::Declaration {
            declaration: id(2),
            parameters: params,
            domains: vec![ty.clone(), domain],
        });
    let K::TraitMethod {
        method_arguments, ..
    } = &mut package.functions[0].body.kind
    else {
        unreachable!()
    };
    *method_arguments = vec![ty.clone(), boolean.clone()];
    let expected = nir::TraitMethodIdentity {
        interface: id(4).into(),
        subject: boolean.clone(),
        member: id(5),
        method_arguments: method_arguments.clone(),
    };
    for engine in [Interpreter::for_comptime, Interpreter::for_comptime_tree] {
        let mut vm = engine(&package, Budget::default()).unwrap();
        let obtained = vm.invoke(id(1), vec![]).unwrap();
        assert_eq!(
            obtained,
            Value::RuntimeTraitMethod(Box::new(expected.clone()))
        );
        vm.validate_immutable_input(&obtained, &signature(boolean.clone()))
            .unwrap();
        let mut invalid = expected.clone();
        invalid.method_arguments[0] = boolean.clone();
        assert!(
            vm.validate_immutable_input(
                &Value::RuntimeTraitMethod(Box::new(invalid)),
                &signature(boolean.clone())
            )
            .is_err()
        );
        vm.validate_immutable_input(&obtained, &signature(boolean.clone()))
            .unwrap();
    }
}

#[test]
fn body_free_trait_method_cannot_execute_or_erase_a_precondition() {
    let mut package = trait_package();
    let callee = package.functions[0].body.clone();
    package.functions[0].signature = signature(Term::Primitive(Primitive::Bool));
    package.functions[0].body = Expr {
        source: callee.source,
        ty: Term::Primitive(Primitive::Bool),
        kind: K::Call {
            callee: Box::new(callee),
            arguments: vec![],
            env_arguments: vec![],
            parameter_bindings: vec![],
        },
    };
    assert!(Interpreter::for_comptime(&package, Budget::default()).is_err());
    let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
    assert_eq!(
        vm.invoke(id(1), vec![]).unwrap_err().kind,
        ErrorKind::PhaseMismatch
    );
    let mut package = trait_package();
    package.traits[0].methods[0]
        .program
        .preconditions
        .push(Expr {
            source: SourceRange { start: 1, end: 2 },
            ty: Term::Primitive(Primitive::Bool),
            kind: K::Literal(nir::program::Literal::Bool(true)),
        });
    assert!(Interpreter::for_comptime(&package, Budget::default()).is_err());
    let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
    // Reject storing the contracted interface value before attempting to
    // resolve an executable body; its precondition cannot be erased.
    assert_eq!(
        vm.invoke(id(1), vec![]).unwrap_err().kind,
        ErrorKind::Unsupported
    );
}

#[test]
fn generator_method_contract_cannot_enter_ordinary_interpreter_dispatch() {
    let mut package = package();
    Interpreter::new(&package, Budget::default()).unwrap();
    package.traits.push(nir::program::Trait {
        comptime_only: false,
        parameter_types: vec![],
        associated: vec![],
        requirements: vec![],
        capabilities: vec![],
        type_parameters: vec![],
        declaration: id(40),
        parents: vec![],
        self_parameter: id(40),
        name: "Generator".into(),
        methods: vec![nir::program::MethodContract {
            source: nir::program::SourceRange { start: 0, end: 0 },
            phase: Default::default(),
            is_quote: false,
            is_optional: false,
            pure: false,
            is_unsafe: false,
            is_spec: false,
            type_arguments: vec![],
            type_parameters: vec![],
            capabilities: vec![],
            program: Default::default(),
            parameter_bindings: vec![],
            by_value_receiver: false,
            by_reference_receiver: false,
            declaration: id(41),
            name: "build".into(),
            signature: nir::code_interfaces::MethodSignature::Generator(
                nir::code_interfaces::CodeFunctionSignature {
                    input_binders: Default::default(),
                    clause_domains: vec![],
                    inputs: vec![],
                    output: nir::code_interfaces::ExpressionCodeInterface {
                        infer_context: false,
                        context: Default::default(),
                        ports: Default::default(),
                        defaults: Default::default(),
                        result: Term::Primitive(Primitive::Bool),
                    },
                },
            ),
            requirements: vec![],
            default: None,
        }],
    });
    assert!(
        matches!(Interpreter::new(&package,Budget::default()),Err(error) if error.kind == ErrorKind::InvalidCallPlan)
    );
    package.traits[0].methods[0].signature = nir::code_interfaces::MethodSignature::DataConsumer(
        nir::code_interfaces::DataFunctionSignature {
            input_binders: Default::default(),
            clause_domains: vec![],
            inputs: vec![],
            output: Term::Primitive(Primitive::Type),
        },
    );
    assert!(
        matches!(Interpreter::new(&package,Budget::default()),Err(error) if error.kind == ErrorKind::InvalidCallPlan)
    );
    package.traits.clear();
    Interpreter::new(&package, Budget::default()).unwrap();
}

#[test]
fn body_free_runtime_identity_checks_unused_value_parameter_domains() {
    let mut package = package();
    package.structs.push(nir::program::Struct {
        declaration: id(90),
        name: "Holder".into(),
        type_parameters: vec![id(3)],
        parameter_types: vec![Term::Primitive(Primitive::Bool)],
        fields: vec![],
        requirements: vec![],
        capabilities: vec![],
        packed: nir::program::PackedMode::None,
    });
    package.runtime_function_identities[0].signature = signature(Term::Primitive(Primitive::Bool));
    for value in [Term::Char('x'), Term::Bool(true), Term::Bool(false)] {
        let K::FunctionInstance { arguments, .. } = &mut package.functions[0].body.kind else {
            unreachable!()
        };
        *arguments = vec![value.clone()];
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let result = vm.invoke(id(1), vec![]);
        if matches!(value, Term::Bool(_)) {
            assert_eq!(
                result.unwrap(),
                Value::FunctionInstance {
                    declaration: id(2),
                    arguments: vec![value]
                }
            );
        } else {
            let ErrorKind::FunctionInputRejected(rejection) = result.unwrap_err().kind else {
                panic!("expected a declaration input rejection");
            };
            assert_eq!(rejection.parameter, id(3));
            assert_eq!(rejection.index, 0);
            assert_eq!(
                rejection.stage,
                comptime_interpretor::InputAdmissionStage::Value
            );
            assert!(!rejection.reason.is_empty());
        }
    }
}

#[test]
fn runtime_identity_admission_checks_structured_value_layouts() {
    let mut package = package();
    let config = Term::Nominal {
        declaration: id(90),
        arguments: vec![],
    };
    package.structs.push(nir::program::Struct {
        declaration: id(90),
        name: "Config".into(),
        type_parameters: vec![],
        parameter_types: vec![],
        fields: vec![("enabled".into(), Term::Primitive(Primitive::Bool))],
        requirements: vec![],
        capabilities: vec![],
        packed: nir::program::PackedMode::None,
    });
    package
        .function_parameters
        .push(nir::function_parameters::Declaration {
            declaration: id(2),
            parameters: vec![id(3)],
            domains: vec![config.clone()],
        });
    package.runtime_function_identities[0].signature = signature(Term::Primitive(Primitive::Bool));
    for fields in [
        vec![Term::Bool(true)],
        vec![Term::Char('x')],
        vec![],
        vec![Term::Bool(true), Term::Bool(false)],
        vec![Term::Bool(false)],
    ] {
        let valid = matches!(fields.as_slice(), [Term::Bool(_)]);
        let argument = Term::NominalValue {
            ty: Box::new(config.clone()),
            variant: None,
            fields,
        };
        let K::FunctionInstance { arguments, .. } = &mut package.functions[0].body.kind else {
            unreachable!()
        };
        *arguments = vec![argument.clone()];
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let result = vm.invoke(id(1), vec![]);
        if valid {
            assert_eq!(
                result.unwrap(),
                Value::FunctionInstance {
                    declaration: id(2),
                    arguments: vec![argument],
                }
            );
        } else {
            let ErrorKind::FunctionInputRejected(rejection) = result.unwrap_err().kind else {
                panic!("expected a declaration input rejection");
            };
            assert_eq!(rejection.parameter, id(3));
            assert_eq!(rejection.index, 0);
            assert_eq!(
                rejection.stage,
                comptime_interpretor::InputAdmissionStage::Value
            );
            assert!(!rejection.reason.is_empty());
        }
    }
}

#[test]
fn host_runtime_identity_cannot_hide_an_invalid_unused_value_argument() {
    let mut package = package();
    package.runtime_function_identities[0].signature = signature(Term::Primitive(Primitive::Bool));
    package
        .function_parameters
        .push(nir::function_parameters::Declaration {
            declaration: id(2),
            parameters: vec![id(3)],
            domains: vec![Term::Primitive(Primitive::Bool)],
        });
    package.functions[0].signature = Term::Function {
        parameters: vec![nir::Parameter {
            sort: Sort::Runtime,
            ty: signature(Term::Primitive(Primitive::Bool)),
        }],
        result: Box::new(Term::Primitive(Primitive::Bool)),
    };
    package.functions[0].parameters = vec![nir::program::LocalId { owner: 1, index: 0 }];
    package.functions[0].body = Expr {
        ty: Term::Primitive(Primitive::Bool),
        source: SourceRange { start: 1, end: 2 },
        kind: K::Literal(nir::program::Literal::Bool(true)),
    };
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    for argument in [Term::Char('x'), Term::Bool(true), Term::Bool(false)] {
        let valid = matches!(argument, Term::Bool(_));
        let result = vm.invoke(
            id(1),
            vec![Value::FunctionInstance {
                declaration: id(2),
                arguments: vec![argument],
            }],
        );
        if valid {
            assert_eq!(result.unwrap(), Value::Bool(true));
        } else {
            assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
        }
    }
    drop(vm);
    package.function_parameters.clear();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let opaque = Value::FunctionInstance {
        declaration: id(2),
        arguments: vec![Term::Rigid {
            declaration: id(99),
            sort: Sort::Type,
        }],
    };
    assert!(vm.invoke(id(1), vec![opaque.clone()]).is_err());
    vm.authorize_abstract_type_parameters(&[id(99)]).unwrap();
    assert_eq!(vm.invoke(id(1), vec![opaque]).unwrap(), Value::Bool(true));
}

#[test]
fn host_trait_method_identity_checks_unused_value_parameters() {
    let mut package = trait_package();
    let callable = signature(Term::Primitive(Primitive::Bool));
    package.runtime_function_identities[0].signature = callable.clone();
    package.traits[0].methods[0].signature = callable.clone().into();
    package
        .function_parameters
        .push(nir::function_parameters::Declaration {
            declaration: id(2),
            parameters: vec![id(3)],
            domains: vec![Term::Primitive(Primitive::Bool)],
        });
    package.functions[0].signature = Term::Function {
        parameters: vec![nir::Parameter {
            sort: Sort::Runtime,
            ty: callable,
        }],
        result: Box::new(Term::Primitive(Primitive::Bool)),
    };
    package.functions[0].parameters = vec![nir::program::LocalId { owner: 1, index: 0 }];
    package.functions[0].body = Expr {
        ty: Term::Primitive(Primitive::Bool),
        source: SourceRange { start: 1, end: 2 },
        kind: K::Literal(nir::program::Literal::Bool(true)),
    };
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    for arguments in [vec![Term::Char('x')], vec![], vec![Term::Bool(true)]] {
        let valid = matches!(arguments.as_slice(), [Term::Bool(_)]);
        let identity =
            Value::RuntimeTraitMethod(Box::new(comptime_interpretor::TraitMethodIdentity {
                interface: id(4).into(),
                subject: Term::Primitive(Primitive::Bool),
                member: id(5),
                method_arguments: arguments,
            }));
        let result = vm.invoke(id(1), vec![identity]);
        if valid {
            assert_eq!(result.unwrap(), Value::Bool(true));
        } else {
            assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
        }
    }
}

#[test]
fn host_runtime_identity_checks_dependent_domains_inside_aggregates() {
    let mut package = package();
    let callable = signature(Term::Primitive(Primitive::Bool));
    package.runtime_function_identities[0].signature = callable.clone();
    package.runtime_function_identities[0].type_parameters = vec![id(3), id(7)];
    package
        .function_parameters
        .push(nir::function_parameters::Declaration {
            declaration: id(2),
            parameters: vec![id(3), id(7)],
            domains: vec![
                Term::Primitive(Primitive::Type),
                Term::Rigid {
                    declaration: id(3),
                    sort: Sort::Type,
                },
            ],
        });
    package.functions[0].signature = Term::Function {
        parameters: vec![nir::Parameter {
            sort: Sort::Runtime,
            ty: Term::Tuple(vec![callable]),
        }],
        result: Box::new(Term::Primitive(Primitive::Bool)),
    };
    package.functions[0].parameters = vec![nir::program::LocalId { owner: 1, index: 0 }];
    package.functions[0].body = Expr {
        ty: Term::Primitive(Primitive::Bool),
        source: SourceRange { start: 1, end: 2 },
        kind: K::Literal(nir::program::Literal::Bool(true)),
    };
    let config = Term::Nominal {
        declaration: id(90),
        arguments: vec![],
    };
    package.structs.push(nir::program::Struct {
        declaration: id(90),
        name: "Config".into(),
        type_parameters: vec![],
        parameter_types: vec![],
        fields: vec![("enabled".into(), Term::Primitive(Primitive::Bool))],
        requirements: vec![],
        capabilities: vec![],
        packed: nir::program::PackedMode::None,
    });
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    for (domain, value, valid) in [
        (Term::Primitive(Primitive::Bool), Term::Char('x'), false),
        (Term::Primitive(Primitive::Bool), Term::Bool(true), true),
        (
            config.clone(),
            Term::NominalValue {
                ty: Box::new(config.clone()),
                variant: None,
                fields: vec![Term::Char('x')],
            },
            false,
        ),
        (
            config.clone(),
            Term::NominalValue {
                ty: Box::new(config),
                variant: None,
                fields: vec![Term::Bool(false)],
            },
            true,
        ),
    ] {
        let identity = Value::FunctionInstance {
            declaration: id(2),
            arguments: vec![domain, value],
        };
        let result = vm.invoke(id(1), vec![Value::Tuple(vec![identity])]);
        if valid {
            assert_eq!(result.unwrap(), Value::Bool(true));
        } else {
            assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
        }
    }
}

#[test]
fn available_runtime_body_does_not_erase_transported_trait_origin() {
    let mut package = trait_package();
    package.runtime_function_identities.clear();
    let method = &mut package.traits[0].methods[0];
    method.type_parameters.clear();
    method.signature = signature(Term::Primitive(Primitive::Bool)).into();
    let K::TraitMethod {
        method_arguments, ..
    } = &mut package.functions[0].body.kind
    else {
        unreachable!()
    };
    method_arguments.clear();
    let mut body = package.functions[0].clone();
    body.declaration = id(2);
    body.name = "runtime_body".into();
    body.phase = FunctionPhase::Runtime;
    body.signature = signature(Term::Primitive(Primitive::Bool));
    body.body = Expr {
        ty: Term::Primitive(Primitive::Bool),
        source: SourceRange { start: 3, end: 4 },
        kind: K::Literal(nir::program::Literal::Bool(true)),
    };
    package.functions.push(body);
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert_eq!(
        vm.invoke(id(1), vec![]).unwrap(),
        Value::RuntimeTraitMethod(Box::new(comptime_interpretor::TraitMethodIdentity {
            interface: id(4).into(),
            subject: Term::Primitive(Primitive::Bool),
            member: id(5),
            method_arguments: vec![],
        }))
    );
    let predicate = package.functions[1].body.clone();
    package.traits[0].methods[0]
        .program
        .preconditions
        .push(predicate);
    assert!(Interpreter::for_comptime(&package, Budget::default()).is_err());
}

#[test]
fn frozen_runtime_identity_round_trips_without_changing_phase_or_responsibility() {
    use nir::{Parameter, program::LocalId};
    for unsafe_call in [false, true] {
        let mut package = package();
        let callable =
            signature(Term::Primitive(Primitive::Bool)).with_unsafe_call_requirement(unsafe_call);
        package.runtime_function_identities[0].signature = package.runtime_function_identities[0]
            .signature
            .clone()
            .with_unsafe_call_requirement(unsafe_call);
        package.functions[0].signature = signature(callable.clone());
        package.functions[0].body.ty = callable.clone();
        let binding = LocalId { owner: 4, index: 0 };
        let mut accept = package.functions[0].clone();
        accept.declaration = id(4);
        accept.name = "accept".into();
        accept.signature = Term::Function {
            parameters: vec![Parameter {
                sort: Sort::ComptimeValue,
                ty: callable.clone(),
            }],
            result: Box::new(callable.clone()),
        };
        accept.parameters = vec![binding];
        accept.body = Expr {
            source: SourceRange { start: 3, end: 4 },
            ty: callable.clone(),
            kind: K::Local(binding),
        };
        package.functions.push(accept);
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let value = vm.invoke(id(1), vec![]).unwrap();
        assert_eq!(
            value.clone().into_normal_term(&mut Default::default()),
            Err(ErrorKind::Unsupported)
        );
        let frozen = value
            .clone()
            .into_scoped_invocation_term(&mut Default::default(), &Default::default())
            .unwrap();
        assert_eq!(
            frozen,
            Term::FunctionValue {
                declaration: id(2),
                arguments: vec![Term::Primitive(Primitive::Bool)]
            }
        );
        assert_eq!(
            vm.invoke_with_normal_arguments(id(4), vec![(callable.clone(), frozen.clone())])
                .unwrap(),
            value
        );
        for (domain, term) in [
            (callable.clone().with_comptime_phase(true), frozen.clone()),
            (
                signature(Term::Primitive(Primitive::Bool))
                    .with_unsafe_call_requirement(!unsafe_call),
                frozen.clone(),
            ),
            (
                callable.clone(),
                Term::FunctionValue {
                    declaration: id(99),
                    arguments: vec![],
                },
            ),
            (
                callable.clone(),
                Term::FunctionValue {
                    declaration: id(2),
                    arguments: vec![Term::Primitive(Primitive::Char)],
                },
            ),
            (
                callable.clone(),
                Term::FunctionValue {
                    declaration: id(2),
                    arguments: vec![],
                },
            ),
        ] {
            assert!(
                vm.invoke_with_normal_arguments(id(4), vec![(domain, term)])
                    .is_err()
            );
        }
        assert_eq!(
            vm.invoke(id(2), vec![]).unwrap_err().kind,
            ErrorKind::PhaseMismatch
        );
        assert_eq!(
            vm.invoke_with_normal_arguments(id(4), vec![(callable, frozen)])
                .unwrap(),
            value
        );
    }
}

#[test]
fn runtime_identity_freezing_is_bounded_and_keeps_aggregate_structure() {
    let identity = Value::FunctionInstance {
        declaration: id(2),
        arguments: vec![Term::Primitive(Primitive::Bool)],
    };
    let value = Value::Tuple(vec![Value::AnonymousRecord(vec![(
        "callback".into(),
        identity,
    )])]);
    assert_eq!(
        value.clone().into_scoped_invocation_term(
            &mut comptime_runtime::Budget {
                steps: 0,
                max_limbs: 4096
            },
            &Default::default()
        ),
        Err(ErrorKind::StepsExhausted)
    );
    let term = value
        .into_scoped_invocation_term(&mut Default::default(), &Default::default())
        .unwrap();
    assert_eq!(
        term,
        Term::TupleValue(vec![Term::RecordValue(vec![(
            "callback".into(),
            Term::FunctionValue {
                declaration: id(2),
                arguments: vec![Term::Primitive(Primitive::Bool)]
            }
        )])])
    );
    let unresolved = Value::FunctionInstance {
        declaration: id(2),
        arguments: vec![Term::Rigid {
            declaration: id(8),
            sort: Sort::ComptimeValue,
        }],
    };
    assert_eq!(
        unresolved.into_scoped_invocation_term(&mut Default::default(), &Default::default()),
        Err(ErrorKind::Type)
    );
}

#[test]
fn indexed_world_lookup_preserves_late_function_collisions_and_duplicate_bodies() {
    let mut world = package();
    let prototype = world.functions[0].clone();
    world.functions.extend((100..612).map(|local| {
        let mut function = prototype.clone();
        function.interface.declaration = id(local);
        function
    }));
    let mut vm = Interpreter::for_comptime(&world, Budget::default()).unwrap();
    assert!(
        matches!(vm.invoke(id(611), vec![]).unwrap(), Value::FunctionInstance { declaration, .. } if declaration == id(2))
    );
    world.runtime_function_identities[0].declaration = id(611);
    assert!(
        matches!(Interpreter::new(&world, Budget::default()), Err(error) if error.kind == ErrorKind::InvalidCallPlan)
    );
    world.runtime_function_identities[0].declaration = id(2);
    let last_fn = world.functions.last().unwrap().clone();
    world.functions.push(last_fn);
    assert!(
        matches!(Interpreter::new(&world, Budget::default()), Err(error) if error.kind == ErrorKind::InvalidCallPlan)
    );
    world.functions.pop();
    assert!(Interpreter::for_comptime(&world, Budget::default()).is_ok());
}

#[test]
fn dispatch_implementation_index_checks_missing_and_duplicate_identities() {
    let mut world = trait_package();
    let implementation = world.implementations.remove(0);
    world
        .implementations
        .extend((100..164).map(|local| nir::program::Implementation {
            declaration: id(local),
            interface: None,
            methods: vec![],
            ..implementation.clone()
        }));
    world.implementations.push(implementation.clone());
    world
        .dispatch_instances
        .push(nir::program::DispatchInstance {
            interface_arguments: vec![],
            interface: id(4),
            subject: Term::Primitive(Primitive::Bool),
            implementation: id(6),
            arguments: vec![],
            methods: vec![],
            associated: vec![],
            associated_initializers: vec![],
        });
    let mut omitted = Interpreter::for_comptime(&world, Budget::default()).unwrap();
    assert_eq!(
        omitted.invoke(id(1), vec![]).unwrap_err().kind,
        ErrorKind::UnmaterializedDispatch
    );
    world.dispatch_instances[0]
        .methods
        .push(nir::program::MethodInstance {
            method_arguments: vec![Term::Primitive(Primitive::Bool)],
            member: id(5),
            body: id(2),
            arguments: vec![Term::Primitive(Primitive::Bool)],
        });
    let mut vm = Interpreter::for_comptime(&world, Budget::default()).unwrap();
    assert!(matches!(
        vm.invoke(id(1), vec![]).unwrap(),
        Value::RuntimeTraitMethod(_)
    ));
    world.dispatch_instances[0].implementation = id(999);
    assert!(
        matches!(Interpreter::new(&world, Budget::default()), Err(error) if error.kind == ErrorKind::InvalidCallPlan)
    );
    world.dispatch_instances[0].implementation = id(6);
    world.implementations.push(implementation);
    assert!(
        matches!(Interpreter::new(&world, Budget::default()), Err(error) if error.kind == ErrorKind::InvalidCallPlan)
    );
    world.implementations.pop();
    assert!(Interpreter::for_comptime(&world, Budget::default()).is_ok());
}

#[test]
fn world_construction_reservation_retains_failure_and_reports_success_balance() {
    let mut invalid_phase = package();
    invalid_phase.runtime_function_identities[0].signature =
        Term::ComptimeFunction(Box::new(signature(Term::Primitive(Primitive::Bool))));
    let mut duplicate = package();
    let dup = duplicate.functions[0].clone();
    duplicate.functions.push(dup);
    for invalid in [invalid_phase, duplicate] {
        let mut budget = Budget {
            steps: 321,
            depth: 128,
        };
        let expected = Interpreter::for_comptime_with_assumptions(&invalid, &[], budget)
            .err()
            .unwrap();
        let failure = Interpreter::for_comptime_in_budget(&invalid, &[], &mut budget)
            .err()
            .unwrap();
        assert_eq!(failure.kind, expected.kind);
        assert_eq!(failure.source, expected.source);
        assert_eq!(budget.steps, 0);
        assert_eq!(budget.depth, 128);
    }
    let world = package();
    let initial = Budget {
        steps: 321,
        depth: 128,
    };
    let expected = Interpreter::for_comptime(&world, initial)
        .unwrap()
        .remaining_steps();
    let mut budget = initial;
    let vm = Interpreter::for_comptime_in_budget(&world, &[], &mut budget).unwrap();
    assert_eq!(budget.steps, expected);
    assert_eq!(vm.remaining_steps(), expected);
    assert_eq!(budget.depth, initial.depth);
}

#[test]
fn rejected_world_premises_do_not_refund_reserved_allowance() {
    let world = Package::default();
    let assumptions = [nir::program::TraitRequirement {
        interface_arguments: vec![],
        subject: Term::Primitive(Primitive::Bool),
        interface: id(999),
    }];
    let mut budget = Budget {
        steps: 100,
        depth: 64,
    };
    assert!(Interpreter::for_comptime_in_budget(&world, &assumptions, &mut budget).is_err());
    assert_eq!(budget.steps, 0);
    // Removing the invalid premise does not silently restore the allowance.
    assert_eq!(
        Interpreter::for_comptime_in_budget(&world, &[], &mut budget)
            .err()
            .unwrap()
            .kind,
        ErrorKind::StepsExhausted
    );
    assert_eq!(budget.steps, 0);
    budget.steps = 100;
    let vm = Interpreter::for_comptime_in_budget(&world, &[], &mut budget).unwrap();
    assert_eq!(budget.steps, vm.remaining_steps());
    assert!(budget.steps < 100);
}

#[test]
fn trait_membership_phase_is_independent_of_function_execution_phase() {
    let mut package = trait_package();
    package.traits[0].methods[0].phase = nir::program::TraitPhase::Comptime;
    package.implementations[0].phases = nir::program::ImplementationPhases {
        runtime: false,
        comptime: true,
    };
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert!(matches!(
        vm.invoke(id(1), vec![]).unwrap(),
        Value::RuntimeTraitMethod(_)
    ));
    assert!(
        package.traits[0].methods[0]
            .to_string()
            .contains("(phase comptime)")
    );
    assert!(
        package.implementations[0]
            .to_string()
            .contains("(phases (runtime false) (comptime true))")
    );
}

#[test]
fn unavailable_phase_cannot_supply_methods_or_defaults() {
    let mut package = trait_package();
    package.traits[0].methods[0].phase = nir::program::TraitPhase::Comptime;
    assert!(nir::phases::validate(&package).is_err());
    assert!(Interpreter::new(&package, Budget::default()).is_err());
    package.implementations[0].methods.clear();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert_eq!(
        vm.invoke(id(1), vec![]).unwrap_err().kind,
        ErrorKind::UnmaterializedDispatch
    );
    package.traits[0].methods[0].default = Some(id(2));
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert_eq!(
        vm.invoke(id(1), vec![]).unwrap_err().kind,
        ErrorKind::UnmaterializedDispatch
    );
}

#[test]
fn available_phase_requires_all_its_methods_but_not_other_phase_methods() {
    let mut package = trait_package();
    let mut missing = package.traits[0].methods[0].clone();
    missing.declaration = id(7);
    missing.name = "other".into();
    missing.phase = nir::program::TraitPhase::Comptime;
    package.traits[0].methods.push(missing);
    assert!(Interpreter::for_comptime(&package, Budget::default()).is_ok());
    package.implementations[0].phases.comptime = true;
    assert!(Interpreter::for_comptime(&package, Budget::default()).is_err());
    package.implementations[0]
        .methods
        .push(("other".into(), id(2)));
    assert!(Interpreter::for_comptime(&package, Budget::default()).is_ok());
}

#[test]
fn empty_implementation_phase_set_is_invalid_in_nir_and_vm() {
    let mut package = trait_package();
    package.implementations[0].phases.runtime = false;
    assert!(nir::phases::validate(&package).is_err());
    assert!(Interpreter::new(&package, Budget::default()).is_err());
}

#[test]
fn associated_dispatch_requires_its_phase_and_retains_shared_runtime_values() {
    let mut package = trait_package();
    let value = Expr {
        source: SourceRange { start: 1, end: 2 },
        ty: Term::Primitive(Primitive::Bool),
        kind: K::Literal(nir::program::Literal::Bool(true)),
    };
    package.traits[0]
        .associated
        .push(nir::program::AssociatedContract {
            phase: nir::program::TraitPhase::Comptime,
            declaration: id(8),
            name: "flag".into(),
            ty: value.ty.clone(),
            default: None,
        });
    package.implementations[0]
        .associated
        .push((id(8), value.clone()));
    package
        .dispatch_instances
        .push(nir::program::DispatchInstance {
            interface: id(4),
            interface_arguments: vec![],
            subject: Term::Primitive(Primitive::Bool),
            implementation: id(6),
            arguments: vec![],
            methods: vec![],
            associated: vec![(id(8), value)],
            associated_initializers: vec![],
        });
    assert!(Interpreter::new(&package, Budget::default()).is_err());
    package.implementations[0].phases.comptime = true;
    assert!(Interpreter::new(&package, Budget::default()).is_ok());
    package.traits[0].associated[0].phase = nir::program::TraitPhase::Runtime;
    package.implementations[0].phases.runtime = false;
    package.implementations[0].methods.clear();
    assert!(Interpreter::new(&package, Budget::default()).is_ok());
    assert!(
        package.traits[0].associated[0]
            .to_string()
            .contains("(phase runtime)")
    );
}

#[test]
fn comptime_functions_execute_under_either_membership_phase() {
    for phase in [
        nir::program::TraitPhase::Runtime,
        nir::program::TraitPhase::Comptime,
    ] {
        let mut package = trait_package();
        package.runtime_function_identities.clear();
        let boolean = Term::Primitive(Primitive::Bool);
        let mut body = package.functions[0].clone();
        body.declaration = id(2);
        body.name = "make".into();
        body.signature = signature(boolean.clone());
        body.body = Expr {
            source: SourceRange { start: 1, end: 2 },
            ty: boolean.clone(),
            kind: K::Literal(nir::program::Literal::Bool(true)),
        };
        package.functions.push(body);
        let callable = signature(boolean.clone()).with_comptime_phase(true);
        let member = &mut package.traits[0].methods[0];
        member.phase = phase;
        member.type_parameters.clear();
        member.signature = callable.clone().into();
        package.implementations[0].phases = nir::program::ImplementationPhases {
            runtime: phase == nir::program::TraitPhase::Runtime,
            comptime: phase == nir::program::TraitPhase::Comptime,
        };
        package.functions[0].signature = signature(boolean.clone());
        package.functions[0].body = Expr {
            source: SourceRange { start: 1, end: 2 },
            ty: boolean,
            kind: K::Call {
                callee: Box::new(Expr {
                    source: SourceRange { start: 1, end: 2 },
                    ty: callable,
                    kind: K::TraitMethod {
                        interface: id(4),
                        interface_arguments: vec![],
                        subject: Term::Primitive(Primitive::Bool),
                        member: id(5),
                        method_arguments: vec![],
                    },
                }),
                arguments: vec![],
                env_arguments: vec![],
                parameter_bindings: vec![],
            },
        };
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        assert_eq!(vm.invoke(id(1), vec![]).unwrap(), Value::Bool(true));
        package.functions[1].phase = FunctionPhase::Runtime;
        assert!(Interpreter::for_comptime(&package, Budget::default()).is_err());
    }
}

fn dynamic_trait_package() -> Package {
    let mut package = trait_package();
    package.runtime_function_identities.clear();
    let boolean = Term::Primitive(Primitive::Bool);
    let callable = signature(boolean.clone()).with_comptime_phase(true);
    let source = SourceRange { start: 50, end: 60 };
    let binding = nir::program::LocalId { owner: 1, index: 0 };
    let mut body = package.functions[0].clone();
    body.declaration = id(2);
    body.name = "make".into();
    body.type_parameters = vec![id(3)];
    body.signature = signature(boolean.clone());
    body.body = Expr {
        source,
        ty: boolean.clone(),
        kind: K::Literal(nir::program::Literal::Bool(true)),
    };
    package.functions.push(body);
    package.traits[0].methods[0].signature = callable.clone().into();
    package.traits[0].methods[0].phase = nir::program::TraitPhase::Comptime;
    package.implementations[0].phases = nir::program::ImplementationPhases {
        runtime: false,
        comptime: true,
    };
    package.functions[0].signature = Term::Function {
        parameters: vec![nir::Parameter {
            sort: Sort::Runtime,
            ty: Term::Primitive(Primitive::Type),
        }],
        result: Box::new(boolean.clone()),
    };
    package.functions[0].parameters = vec![binding];
    let inputs = nir::program::ClauseOperands {
        observations: Default::default(),
        statements: vec![],
        arguments: vec![
            Expr {
                source,
                ty: Term::Primitive(Primitive::Type),
                kind: K::TypeValue(boolean.clone()),
            },
            Expr {
                source,
                ty: Term::Primitive(Primitive::Type),
                kind: K::Local(binding),
            },
        ],
    };
    package.functions[0].body = Expr {
        source,
        ty: boolean,
        kind: K::Call {
            callee: Box::new(Expr {
                source,
                ty: callable,
                kind: K::ComptimeFunctionInstance {
                    declaration: id(5),
                    inputs,
                },
            }),
            arguments: vec![],
            env_arguments: vec![],
            parameter_bindings: vec![],
        },
    };
    package
}

#[test]
fn dynamic_trait_clauses_select_the_originating_contract_and_instance() {
    let package = dynamic_trait_package();
    assert!(format!("{package}").contains("comptime-function-instance"));
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    for ty in [Primitive::Bool, Primitive::U8] {
        assert_eq!(
            vm.invoke(id(1), vec![Value::Type(Term::Primitive(ty))])
                .unwrap(),
            Value::Bool(true)
        );
    }
}

#[test]
fn dynamic_clause_observations_cannot_supply_an_executable_operand() {
    let mut package = dynamic_trait_package();
    let K::Call { callee, .. } = &mut package.functions[0].body.kind else {
        unreachable!()
    };
    let K::ComptimeFunctionInstance { inputs, .. } = &mut callee.kind else {
        unreachable!()
    };
    // The member input takes a Type. This stale source hint would reject both
    // calls if it replaced the producer's actual result in the receiving VM.
    inputs.observations.insert(1, Term::Bool(false));
    for reference in [false, true] {
        let mut vm = if reference {
            Interpreter::for_comptime_tree(&package, Budget::default()).unwrap()
        } else {
            Interpreter::for_comptime(&package, Budget::default()).unwrap()
        };
        for ty in [Primitive::Bool, Primitive::U8] {
            assert_eq!(
                vm.invoke(id(1), vec![Value::Type(Term::Primitive(ty))])
                    .unwrap(),
                Value::Bool(true)
            );
        }
    }
}

#[test]
fn dynamic_trait_clauses_do_not_erase_interface_program_checks() {
    for postcondition in [false, true] {
        let mut package = dynamic_trait_package();
        let false_value = Expr {
            source: SourceRange { start: 70, end: 80 },
            ty: Term::Primitive(Primitive::Bool),
            kind: K::Literal(nir::program::Literal::Bool(false)),
        };
        let program = &mut package.traits[0].methods[0].program;
        if postcondition {
            program.postconditions.push(false_value);
        } else {
            program.preconditions.push(false_value);
        }
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        assert!(
            vm.invoke(id(1), vec![Value::Type(Term::Primitive(Primitive::Bool))])
                .is_err()
        );
    }
}

#[test]
fn dynamic_trait_lookup_cost_is_independent_of_unrelated_members() {
    let base = dynamic_trait_package();
    let mut expanded = base.clone();
    for index in 0..128 {
        let mut interface = base.traits[0].clone();
        interface.declaration = id(100 + index * 3);
        interface.self_parameter = interface.declaration;
        interface.methods[0].declaration = id(101 + index * 3);
        interface.methods[0].type_parameters = vec![id(102 + index * 3)];
        expanded.traits.push(interface);
    }
    let cost = |package: &Package| {
        let mut vm = Interpreter::for_comptime(package, Budget::default()).unwrap();
        let before = vm.remaining_steps();
        for ty in [Primitive::Bool, Primitive::U8, Primitive::Bool] {
            assert_eq!(
                vm.invoke(id(1), vec![Value::Type(Term::Primitive(ty))])
                    .unwrap(),
                Value::Bool(true)
            );
        }
        before - vm.remaining_steps()
    };
    assert_eq!(cost(&base), cost(&expanded));
}

#[test]
fn dynamic_trait_lookup_preserves_ambiguous_origin_rejection() {
    let mut package = dynamic_trait_package();
    let mut other = package.traits[0].clone();
    other.declaration = id(100);
    other.self_parameter = id(100);
    package.traits.push(other);
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert_eq!(
        vm.invoke(id(1), vec![Value::Type(Term::Primitive(Primitive::Bool))])
            .unwrap_err()
            .kind,
        ErrorKind::InvalidCallPlan
    );
}

#[test]
fn dynamic_trait_clauses_reject_contract_erasure_and_missing_phases() {
    let mut package = dynamic_trait_package();
    package.traits[0].methods[0]
        .program
        .preconditions
        .push(Expr {
            source: SourceRange { start: 70, end: 80 },
            ty: Term::Primitive(Primitive::Bool),
            kind: K::Literal(nir::program::Literal::Bool(true)),
        });
    let K::Call { callee, .. } = package.functions[0].body.kind.clone() else {
        unreachable!()
    };
    package.functions[0].body = *callee;
    let result = package.functions[0].body.ty.clone();
    if let Term::Function { result: output, .. } = &mut package.functions[0].signature {
        *output = Box::new(result);
    }
    assert!(Interpreter::for_comptime(&package, Budget::default()).is_err());
    let mut package = dynamic_trait_package();
    package.implementations[0].phases = nir::program::ImplementationPhases::default();
    package.implementations[0].methods.clear();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert!(
        vm.invoke(id(1), vec![Value::Type(Term::Primitive(Primitive::Bool))])
            .is_err()
    );
}

#[test]
fn dynamic_trait_clause_failure_does_not_poison_later_selection() {
    let mut package = dynamic_trait_package();
    package.traits[0].methods[0]
        .requirements
        .push(nir::program::TypePredicate::Equal(
            Term::Rigid {
                declaration: id(3),
                sort: Sort::Type,
            },
            Term::Primitive(Primitive::Bool),
        ));
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert!(
        vm.invoke(id(1), vec![Value::Type(Term::Primitive(Primitive::U8))])
            .is_err()
    );
    assert_eq!(
        vm.invoke(id(1), vec![Value::Type(Term::Primitive(Primitive::Bool))])
            .unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn dynamic_trait_clause_packet_requires_every_declared_input() {
    let mut package = dynamic_trait_package();
    let K::Call { callee, .. } = &mut package.functions[0].body.kind else {
        unreachable!()
    };
    let K::ComptimeFunctionInstance { inputs, .. } = &mut callee.kind else {
        unreachable!()
    };
    inputs.arguments.pop();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert_eq!(
        vm.invoke(id(1), vec![Value::Type(Term::Primitive(Primitive::Bool))])
            .unwrap_err()
            .kind,
        ErrorKind::Type
    );
}

fn dynamic_trait_default_package() -> Package {
    let mut package = dynamic_trait_package();
    let ty = Term::Primitive(Primitive::Type);
    let source = SourceRange {
        start: 90,
        end: 100,
    };
    let interface_bindings = vec![
        nir::program::LocalId { owner: 5, index: 0 },
        nir::program::LocalId { owner: 5, index: 1 },
    ];
    let body_bindings = vec![
        nir::program::LocalId { owner: 2, index: 0 },
        nir::program::LocalId { owner: 2, index: 1 },
    ];
    let method_signature = Term::Function {
        parameters: vec![
            nir::Parameter {
                sort: Sort::Runtime,
                ty: ty.clone()
            };
            2
        ],
        result: Box::new(ty.clone()),
    };
    package.traits[0].methods[0].signature =
        method_signature.clone().with_comptime_phase(true).into();
    package.traits[0].methods[0].parameter_bindings = interface_bindings.clone();
    package.functions[1].signature = method_signature.clone();
    package.functions[1].parameters = body_bindings.clone();
    package.functions[1].body = Expr {
        source,
        ty: ty.clone(),
        kind: K::Local(body_bindings[1]),
    };
    if let Term::Function { result, .. } = &mut package.functions[0].signature {
        *result = Box::new(ty.clone());
    }
    package.functions[0].body.ty = ty.clone();
    let K::Call {
        callee,
        arguments,
        parameter_bindings,
        ..
    } = &mut package.functions[0].body.kind
    else {
        unreachable!()
    };
    callee.ty = method_signature.with_comptime_phase(true);
    *parameter_bindings = interface_bindings.clone();
    *arguments = vec![
        nir::program::CallArgument {
            passing: Default::default(),
            parameter: 0,
            is_default: true,
            value: Expr {
                source,
                ty: ty.clone(),
                kind: K::TypeValue(Term::Rigid {
                    declaration: id(3),
                    sort: Sort::Type,
                }),
            },
        },
        nir::program::CallArgument {
            passing: Default::default(),
            parameter: 1,
            is_default: true,
            value: Expr {
                source,
                ty,
                kind: K::Local(interface_bindings[0]),
            },
        },
    ];
    package
}

#[test]
fn dynamic_trait_defaults_use_frozen_inputs_and_interface_parameter_bindings() {
    let package = dynamic_trait_default_package();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    for primitive in [Primitive::Bool, Primitive::U8, Primitive::Char] {
        let ty = Term::Primitive(primitive);
        assert_eq!(
            vm.invoke(id(1), vec![Value::Type(ty.clone())]).unwrap(),
            Value::Type(ty)
        );
    }
}

#[test]
fn dependent_method_defaults_and_program_contracts_use_the_public_inputs() {
    let mut package = dynamic_trait_default_package();
    let ty = Term::Primitive(Primitive::Type);
    let boolean = Term::Primitive(Primitive::Bool);
    let domain = Term::Rigid {
        declaration: id(3),
        sort: Sort::Type,
    };
    let guard = |owner| nir::program::LocalId { owner, index: 2 };
    let source = SourceRange { start: 75, end: 82 };
    let template = |term| Expr {
        source,
        ty: ty.clone(),
        kind: K::TypeValue(term),
    };
    let add_guard = |signature: &mut Term| {
        let Term::Function { parameters, .. } = signature else {
            unreachable!()
        };
        parameters.push(nir::Parameter {
            sort: Sort::Runtime,
            ty: boolean.clone(),
        });
    };
    add_guard(&mut package.functions[0].signature);
    add_guard(&mut package.functions[1].signature);
    package.functions[0].parameters.push(guard(1));
    package.functions[1].parameters.push(guard(2));
    package.functions[1].type_parameters.push(id(70));
    let signature = package.functions[1]
        .signature
        .clone()
        .with_comptime_phase(true);
    let contract = &mut package.traits[0].methods[0];
    contract.type_parameters.push(id(70));
    contract.signature = signature.clone().into();
    contract.parameter_bindings.push(guard(5));
    contract.program.preconditions.push(Expr {
        source,
        ty: boolean.clone(),
        kind: K::Local(guard(5)),
    });
    package
        .function_parameters
        .push(nir::function_parameters::Declaration {
            declaration: id(2),
            parameters: vec![id(3), id(70)],
            domains: vec![ty.clone(), domain],
        });
    let K::Call {
        callee,
        arguments,
        parameter_bindings,
        ..
    } = &mut package.functions[0].body.kind
    else {
        unreachable!()
    };
    parameter_bindings.push(guard(5));
    callee.ty = signature;
    let K::ComptimeFunctionInstance { inputs, .. } = &mut callee.kind else {
        unreachable!()
    };
    // D is Type; field comes from the caller and is admitted with Type sort.
    inputs.arguments.insert(1, template(ty.clone()));
    arguments.insert(
        0,
        nir::program::CallArgument {
            parameter: 2,
            is_default: false,
            passing: Default::default(),
            value: Expr {
                source,
                ty: boolean.clone(),
                kind: K::Local(guard(1)),
            },
        },
    );
    for engine in [Interpreter::for_comptime, Interpreter::for_comptime_tree] {
        let mut vm = engine(&package, Budget::default()).unwrap();
        for (field, allowed) in [
            (Primitive::U8, true),
            (Primitive::Bool, false),
            (Primitive::Char, true),
        ] {
            let result = vm.invoke(
                id(1),
                vec![Value::Type(Term::Primitive(field)), Value::Bool(allowed)],
            );
            if allowed {
                assert_eq!(result.unwrap(), Value::Type(ty.clone()));
            } else {
                assert_eq!(result.unwrap_err().kind, ErrorKind::ProgramContractRejected);
            }
        }
    }
}

#[test]
fn dynamic_trait_explicit_arguments_override_defaults_and_feed_later_defaults() {
    let mut package = dynamic_trait_default_package();
    let K::Call { arguments, .. } = &mut package.functions[0].body.kind else {
        unreachable!()
    };
    arguments[0].is_default = false;
    arguments[0].value.kind = K::TypeValue(Term::Primitive(Primitive::Char));
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert_eq!(
        vm.invoke(id(1), vec![Value::Type(Term::Primitive(Primitive::Bool))])
            .unwrap(),
        Value::Type(Term::Primitive(Primitive::Char))
    );
}

#[test]
fn dynamic_trait_defaults_reject_later_parameter_reads_and_wrong_routing() {
    for wrong_binding in [false, true] {
        let mut package = dynamic_trait_default_package();
        let K::Call {
            arguments,
            parameter_bindings,
            ..
        } = &mut package.functions[0].body.kind
        else {
            unreachable!()
        };
        if wrong_binding {
            parameter_bindings[0] = nir::program::LocalId {
                owner: 99,
                index: 0,
            };
        } else {
            arguments[0].value.kind = K::Local(parameter_bindings[1]);
        }
        if let Ok(mut vm) = Interpreter::for_comptime(&package, Budget::default()) {
            assert!(
                vm.invoke(id(1), vec![Value::Type(Term::Primitive(Primitive::Bool))])
                    .is_err()
            );
        }
    }
}

#[test]
fn dynamic_trait_defaults_specialize_comptime_value_inputs_per_invocation() {
    let mut package = dynamic_trait_default_package();
    let boolean = Term::Primitive(Primitive::Bool);
    package.function_parameters = vec![
        nir::function_parameters::Declaration {
            declaration: id(2),
            parameters: vec![id(3)],
            domains: vec![boolean.clone()],
        },
        nir::function_parameters::Declaration {
            declaration: id(5),
            parameters: vec![id(4), id(3)],
            domains: vec![Term::Primitive(Primitive::Type), boolean.clone()],
        },
    ]
    .into();
    let method_signature = Term::Function {
        parameters: vec![
            nir::Parameter {
                sort: Sort::Runtime,
                ty: boolean.clone()
            };
            2
        ],
        result: Box::new(boolean.clone()),
    };
    package.traits[0].methods[0].signature =
        method_signature.clone().with_comptime_phase(true).into();
    package.functions[1].signature = method_signature.clone();
    package.functions[1].body.ty = boolean.clone();
    package.functions[0].signature = Term::Function {
        parameters: vec![nir::Parameter {
            sort: Sort::Runtime,
            ty: boolean.clone(),
        }],
        result: Box::new(boolean.clone()),
    };
    package.functions[0].body.ty = boolean.clone();
    let K::Call {
        callee, arguments, ..
    } = &mut package.functions[0].body.kind
    else {
        unreachable!()
    };
    callee.ty = method_signature.with_comptime_phase(true);
    let K::ComptimeFunctionInstance { inputs, .. } = &mut callee.kind else {
        unreachable!()
    };
    inputs.arguments[1].ty = boolean.clone();
    for argument in arguments.iter_mut() {
        argument.value.ty = boolean.clone();
    }
    arguments[0].value.kind = K::ComptimeValue(Term::Rigid {
        declaration: id(3),
        sort: Sort::ComptimeValue,
    });
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    for flag in [false, true, false] {
        assert_eq!(
            vm.invoke(id(1), vec![Value::Bool(flag)]).unwrap(),
            Value::Bool(flag)
        );
    }
}

#[test]
fn code_session_reuses_code_but_not_values_or_world_authority() {
    use comptime_interpretor::CodeSession;
    use std::sync::Arc;
    let source = Arc::new(package());
    let mut session = CodeSession::new(source.clone());
    let expected = Value::FunctionInstance {
        declaration: id(2),
        arguments: vec![Term::Primitive(Primitive::Bool)],
    };
    for attempt in 0..3 {
        let mut vm =
            Interpreter::for_comptime_in_session(&source, &mut session, &mut Budget::default())
                .unwrap();
        let value = vm
            .with_code_session(&mut session, |vm| vm.invoke(id(1), vec![]))
            .unwrap();
        assert_eq!(value, expected);
        assert_eq!(
            vm.invoke(id(2), vec![]).unwrap_err().kind,
            ErrorKind::PhaseMismatch
        );
        assert!(vm.bytecode_invocations() > 0);
        if attempt == 0 {
            assert!(vm.bytecode_compilations() > 0);
        } else {
            assert_eq!(vm.bytecode_compilations(), 0);
        }
    }
    let mut changed = source.as_ref().clone();
    changed.functions[0].signature = signature(Term::Primitive(Primitive::Bool));
    changed.functions[0].body.ty = Term::Primitive(Primitive::Bool);
    changed.functions[0].body.kind = K::Literal(nir::program::Literal::Bool(true));
    let mut vm = Interpreter::for_comptime(&changed, Budget::default()).unwrap();
    assert_eq!(
        vm.with_code_session(&mut session, |vm| vm.invoke(id(1), vec![]))
            .unwrap(),
        Value::Bool(true)
    );
    assert!(vm.bytecode_compilations() > 0);
    let mut vm =
        Interpreter::for_comptime_in_session(&source, &mut session, &mut Budget::default())
            .unwrap();
    assert_eq!(
        vm.with_code_session(&mut session, |vm| vm.invoke(id(1), vec![]))
            .unwrap(),
        expected
    );
    assert_eq!(vm.bytecode_compilations(), 0);
}

#[test]
fn code_session_returns_completed_code_when_host_operation_unwinds() {
    use comptime_interpretor::CodeSession;
    use std::sync::Arc;
    let source = Arc::new(package());
    let mut session = CodeSession::new(source.clone());
    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut vm = Interpreter::for_comptime(&source, Budget::default()).unwrap();
        vm.with_code_session(&mut session, |vm| {
            vm.invoke(id(1), vec![]).unwrap();
            panic!("host operation failed after invocation");
        });
    }));
    assert!(failure.is_err());
    let mut vm = Interpreter::for_comptime(&source, Budget::default()).unwrap();
    vm.with_code_session(&mut session, |vm| vm.invoke(id(1), vec![]))
        .unwrap();
    assert_eq!(vm.bytecode_compilations(), 0);
}

#[test]
fn source_session_constructor_rejects_duplicate_ids_in_another_snapshot() {
    use comptime_interpretor::CodeSession;
    use std::sync::Arc;
    let source = Arc::new(package());
    let mut session = CodeSession::new(source.clone());
    Interpreter::for_comptime_in_session(&source, &mut session, &mut Budget::default()).unwrap();
    let mut invalid = source.as_ref().clone();
    let dup = invalid.functions[0].clone();
    invalid.functions.push(dup);
    let invalid = Arc::new(invalid);
    let mut rejected_session = CodeSession::new(invalid.clone());
    // Neither a different snapshot's valid index nor a failed attempt in this
    // snapshot may certify duplicate declarations. Retry both routes.
    for _ in 0..2 {
        for target in [&mut session, &mut rejected_session] {
            let mut budget = Budget {
                steps: 100_000,
                depth: 42,
            };
            let error = Interpreter::for_comptime_in_session(&invalid, target, &mut budget)
                .err()
                .expect("duplicate declarations must not reuse or publish an index");
            let ErrorKind::InvalidPhase(reason) = &error.kind else {
                panic!("construction lost its phase diagnostic: {error}");
            };
            assert_eq!(reason.message, "duplicate function declaration");
            assert_eq!(error.source, Some(reason.source));
            assert!(error.to_string().contains(reason.message));
            // Construction reserves its allowance on failure; this protocol is
            // distinct from exact failed-work accounting during invocation.
            assert_eq!(budget.steps, 0);
            assert_eq!(budget.depth, 42);
        }
    }
    let mut vm =
        Interpreter::for_comptime_in_session(&source, &mut session, &mut Budget::default())
            .unwrap();
    assert!(vm.invoke(id(1), vec![]).is_ok());
}

#[test]
fn immutable_aggregates_transport_instantiated_function_identities() {
    let package = package();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let callable = vm.invoke(id(1), vec![]).unwrap();
    let value = Value::Tuple(vec![callable.clone()]);
    let ty = Term::Tuple(vec![signature(Term::Primitive(Primitive::Bool))]);
    assert!(value.immutable_copy_work().is_some());
    vm.validate_immutable_input(&value, &ty).unwrap();
    let empty = Package::default();
    let mut absent = Interpreter::for_comptime(&empty, Budget::default()).unwrap();
    assert!(absent.validate_immutable_input(&value, &ty).is_err());
    let mut changed = package.clone();
    changed.runtime_function_identities[0].signature = signature(Term::Primitive(Primitive::Char));
    let mut changed = Interpreter::for_comptime(&changed, Budget::default()).unwrap();
    assert!(changed.validate_immutable_input(&value, &ty).is_err());
    vm.validate_immutable_input(&value, &ty).unwrap();
    assert_eq!(
        vm.invoke(id(2), vec![]).unwrap_err().kind,
        ErrorKind::PhaseMismatch
    );
    vm.charge_preparation(vm.remaining_steps() as usize)
        .unwrap();
    assert_eq!(
        vm.validate_immutable_input(&value, &ty).unwrap_err().kind,
        ErrorKind::StepsExhausted
    );
}

#[test]
fn immutable_template_handles_use_the_current_iir_target_table() {
    let mut source = package();
    source.functions.clear();
    let parameter = nir::Parameter {
        sort: Sort::ComptimeValue,
        ty: Term::Primitive(Primitive::Bool),
    };
    source.runtime_function_identities[0].signature = Term::Function {
        parameters: vec![parameter.clone()],
        result: Box::new(Term::Rigid {
            declaration: id(3),
            sort: Sort::Type,
        }),
    };
    let ty = Term::Function {
        parameters: vec![parameter],
        result: Box::new(Term::Primitive(Primitive::Bool)),
    };
    let key = iir::InstanceKey {
        declaration: id(2),
        arguments: vec![Term::Primitive(Primitive::Bool)].into(),
    };
    let table = iir::template_storage::TemplateStorage::from_package(
        ty.clone(),
        vec![key.clone()],
        &source,
        &mut 100_000,
    )
    .unwrap();
    let graph = iir::Package {
        templates: vec![table],
        ..Default::default()
    };
    let value = Value::Tuple(vec![Value::FunctionInstance {
        declaration: key.declaration,
        arguments: key.arguments.to_vec(),
    }]);
    let ty = Term::Tuple(vec![ty]);
    let mut vm = Interpreter::from_iir_for_comptime(&graph, Budget::default()).unwrap();
    vm.validate_immutable_input(&value, &ty).unwrap();
    let empty = iir::Package::default();
    let mut absent = Interpreter::from_iir_for_comptime(&empty, Budget::default()).unwrap();
    assert!(absent.validate_immutable_input(&value, &ty).is_err());
    // Storing a target table supplies no executable body.
    assert!(vm.invoke_instance(&key, vec![]).is_err());
    vm.validate_immutable_input(&value, &ty).unwrap();
}

#[test]
fn immutable_method_handles_recheck_interface_formation_without_execution() {
    let world = trait_package();
    let mut producer = Interpreter::for_comptime(&world, Budget::default()).unwrap();
    let method = producer.invoke(id(1), vec![]).unwrap();
    let value = Value::Tuple(vec![method.clone()]);
    let ty = Term::Tuple(vec![signature(Term::Primitive(Primitive::Bool))]);
    assert!(value.immutable_copy_work().is_some());
    let mut receiver = Interpreter::for_comptime(&world, Budget::default()).unwrap();
    receiver.validate_immutable_input(&value, &ty).unwrap();
    assert!(receiver.events().is_empty());
    let mut rejected = world.clone();
    rejected.traits[0].methods[0].requirements = vec![nir::program::TypePredicate::Bool(false)];
    let mut rejected = Interpreter::for_comptime(&rejected, Budget::default()).unwrap();
    assert_eq!(
        rejected
            .validate_immutable_input(&value, &ty)
            .unwrap_err()
            .kind,
        ErrorKind::TypeContractRejected
    );
    assert!(rejected.events().is_empty());
    let empty = Package::default();
    let mut missing = Interpreter::for_comptime(&empty, Budget::default()).unwrap();
    assert!(missing.validate_immutable_input(&value, &ty).is_err());
    receiver.validate_immutable_input(&value, &ty).unwrap();
    receiver
        .charge_preparation(receiver.remaining_steps() as usize)
        .unwrap();
    assert_eq!(
        receiver
            .validate_immutable_input(&value, &ty)
            .unwrap_err()
            .kind,
        ErrorKind::StepsExhausted
    );
}

#[test]
fn frozen_method_inputs_retain_origin_and_recheck_receiving_contracts() {
    let mut world = trait_package();
    let callable = signature(Term::Primitive(Primitive::Bool));
    let binding = nir::program::LocalId {
        owner: 99,
        index: 0,
    };
    let mut accept = world.functions[0].clone();
    accept.declaration = id(99);
    accept.name = "accept_method".into();
    accept.signature = Term::Function {
        parameters: vec![nir::Parameter {
            sort: Sort::ComptimeValue,
            ty: callable.clone(),
        }],
        result: Box::new(callable.clone()),
    };
    accept.parameters = vec![binding];
    accept.body = Expr {
        source: SourceRange { start: 1, end: 2 },
        ty: callable.clone(),
        kind: K::Local(binding),
    };
    world.functions.push(accept);
    for bytecode in [false, true] {
        let mut vm = if bytecode {
            Interpreter::for_comptime(&world, Budget::default())
        } else {
            Interpreter::for_comptime_tree(&world, Budget::default())
        }
        .unwrap();
        let value = vm.invoke(id(1), vec![]).unwrap();
        let term = value
            .clone()
            .into_scoped_invocation_term(&mut Default::default(), &Default::default())
            .unwrap();
        assert!(
            matches!(&term, Term::MethodValue(method) if method.interface.declaration == id(4) && method.member == id(5))
        );
        assert_eq!(
            vm.invoke_with_normal_arguments(id(99), vec![(callable.clone(), term.clone())])
                .unwrap(),
            value
        );
        assert!(!vm.events().iter().any(|event| matches!(event, comptime_interpretor::Event::EnterFunction(declaration) if *declaration == id(2))));
        let mut changed = world.clone();
        changed.traits[0].methods[0].requirements = vec![nir::program::TypePredicate::Bool(false)];
        let mut changed = Interpreter::for_comptime(&changed, Budget::default()).unwrap();
        assert_eq!(
            changed
                .invoke_with_normal_arguments(id(99), vec![(callable.clone(), term.clone())])
                .unwrap_err()
                .kind,
            ErrorKind::TypeContractRejected
        );
        assert!(changed.events().is_empty());
        let mut missing = term.clone();
        let Term::MethodValue(method) = &mut missing else {
            unreachable!()
        };
        method.member = id(88);
        assert!(
            vm.invoke_with_normal_arguments(id(99), vec![(callable.clone(), missing)])
                .is_err()
        );
        assert_eq!(
            vm.invoke_with_normal_arguments(id(99), vec![(callable.clone(), term)])
                .unwrap(),
            value
        );
        assert_eq!(
            value.into_scoped_invocation_term(
                &mut comptime_runtime::Budget {
                    steps: 0,
                    max_limbs: 4096
                },
                &Default::default()
            ),
            Err(ErrorKind::StepsExhausted)
        );
    }
}

#[test]
fn method_normal_inputs_validate_origins_argument_partitions_and_contracts() {
    let mut world = trait_package();
    world.normal_forms.push(nir::normal_forms::Head {
        declaration: id(100),
        collector: None,
        role: nir::normal_forms::Role::Opaque,
        requirements: vec![],
        parameters: vec![nir::normal_forms::Parameter {
            declaration: id(101),
            binding: nir::program::LocalId {
                owner: 100,
                index: 0,
            },
            kind: nir::normal_forms::Kind::Value,
            ty: signature(Term::Primitive(Primitive::Bool)),
        }],
    });
    let mut vm = Interpreter::for_comptime(&world, Budget::default()).unwrap();
    let method = vm.invoke(id(1), vec![]).unwrap();
    let argument = method.into_normal_term(&mut Default::default()).unwrap();
    let nf = |argument| {
        Value::Type(Term::NormalForm {
            head: id(100),
            sort: Sort::Type,
            arguments: vec![argument],
        })
    };
    let type_domain = Term::Primitive(Primitive::Type);
    vm.validate_immutable_input(&nf(argument.clone()), &type_domain)
        .unwrap();
    let mut moved = argument.clone();
    let Term::MethodValue(method) = &mut moved else {
        panic!("method identity")
    };
    method
        .interface
        .arguments
        .push(method.method_arguments.pop().unwrap());
    assert!(
        vm.validate_immutable_input(&nf(moved), &type_domain)
            .is_err()
    );
    let mut wrong_owner = argument.clone();
    let Term::MethodValue(method) = &mut wrong_owner else {
        panic!("method identity")
    };
    method.interface.declaration = id(99);
    assert!(
        vm.validate_immutable_input(&nf(wrong_owner), &type_domain)
            .is_err()
    );
    let mut changed = world.clone();
    changed.traits[0].methods[0].requirements = vec![nir::program::TypePredicate::Bool(false)];
    let mut changed = Interpreter::for_comptime(&changed, Budget::default()).unwrap();
    assert_eq!(
        changed
            .validate_immutable_input(&nf(argument.clone()), &type_domain)
            .unwrap_err()
            .kind,
        ErrorKind::TypeContractRejected
    );
    vm.validate_immutable_input(&nf(argument), &type_domain)
        .unwrap();
}

#[test]
fn deferred_method_selection_is_transactional_and_comptime_only() {
    use std::cell::Cell;
    let mut world = trait_package();
    world
        .dispatch_instances
        .push(nir::program::DispatchInstance {
            interface: id(4),
            interface_arguments: vec![],
            subject: Term::Primitive(Primitive::Bool),
            implementation: id(6),
            arguments: vec![],
            methods: vec![],
            associated: vec![],
            associated_initializers: vec![],
        });
    let calls = Cell::new(0);
    let resolver = |_: &Expr, fuel: &mut u64| {
        *fuel -= 1;
        calls.set(calls.get() + 1);
        Ok(nir::program::MethodInstance {
            member: id(5),
            method_arguments: vec![Term::Primitive(Primitive::Bool)],
            body: if calls.get() == 1 { id(98) } else { id(2) },
            arguments: vec![Term::Primitive(Primitive::Bool)],
        })
    };
    let mut vm = Interpreter::for_comptime(&world, Budget::default())
        .unwrap()
        .with_method_resolver(&resolver);
    assert_eq!(
        vm.invoke(id(1), vec![]).unwrap_err().kind,
        ErrorKind::UnknownFunction
    );
    let value = vm.invoke(id(1), vec![]).unwrap();
    assert!(matches!(value, Value::RuntimeTraitMethod(_)));
    assert_eq!(vm.invoke(id(1), vec![]).unwrap(), value);
    assert_eq!(
        calls.get(),
        2,
        "validated binding should stay local to this invocation world"
    );
    let mut runtime = Interpreter::new(&world, Budget::default())
        .unwrap()
        .with_method_resolver(&resolver);
    assert_eq!(
        runtime.invoke(id(1), vec![]).unwrap_err().kind,
        ErrorKind::UnmaterializedDispatch
    );
    assert_eq!(calls.get(), 2);
    let refill = |_: &Expr, fuel: &mut u64| {
        *fuel += 1;
        Err(comptime_interpretor::Error {
            kind: ErrorKind::UnmaterializedDispatch,
            source: None,
        })
    };
    let mut rejected = Interpreter::for_comptime(&world, Budget::default())
        .unwrap()
        .with_method_resolver(&refill);
    assert_eq!(
        rejected.invoke(id(1), vec![]).unwrap_err().kind,
        ErrorKind::StepsExhausted
    );
    assert_eq!(rejected.remaining_steps(), 0);
}

#[test]
fn live_method_inputs_resolve_in_the_receiving_world_before_entry() {
    use std::cell::Cell;
    let callable = signature(Term::Primitive(Primitive::Bool));
    let nested = Term::Tuple(vec![Term::Tuple(vec![callable.clone()])]);
    let mut world = trait_package();
    world.runtime_function_identities[0].signature = callable.clone();
    world.traits[0].methods[0].signature = callable.into();
    world
        .function_parameters
        .push(nir::function_parameters::Declaration {
            declaration: id(2),
            parameters: vec![id(3)],
            domains: vec![Term::Primitive(Primitive::Bool)],
        });
    world
        .dispatch_instances
        .push(nir::program::DispatchInstance {
            interface: id(4),
            interface_arguments: vec![],
            subject: Term::Primitive(Primitive::Bool),
            implementation: id(6),
            arguments: vec![],
            methods: vec![],
            associated: vec![],
            associated_initializers: vec![],
        });
    let binding = nir::program::LocalId { owner: 1, index: 0 };
    world.functions[0].signature = Term::Function {
        parameters: vec![nir::Parameter {
            sort: Sort::Runtime,
            ty: nested.clone(),
        }],
        result: Box::new(nested.clone()),
    };
    world.functions[0].parameters = vec![binding];
    world.functions[0].body = Expr {
        source: SourceRange { start: 1, end: 2 },
        ty: nested.clone(),
        kind: K::Local(binding),
    };
    let value = |argument| {
        Value::Tuple(vec![Value::Tuple(vec![Value::RuntimeTraitMethod(
            Box::new(nir::TraitMethodIdentity {
                interface: id(4).into(),
                subject: Term::Primitive(Primitive::Bool),
                member: id(5),
                method_arguments: vec![argument],
            }),
        )])])
    };
    for tree in [false, true] {
        let calls = Cell::new(0);
        let invalid_body = Cell::new(true);
        let resolver = |callee: &Expr, fuel: &mut u64| {
            *fuel = fuel.saturating_sub(1);
            calls.set(calls.get() + 1);
            let K::TraitMethod {
                method_arguments, ..
            } = &callee.kind
            else {
                panic!("public method query");
            };
            Ok(nir::program::MethodInstance {
                member: id(5),
                method_arguments: method_arguments.clone(),
                body: if invalid_body.get() { id(98) } else { id(2) },
                arguments: method_arguments.clone(),
            })
        };
        let make_vm = |package| {
            if tree {
                Interpreter::for_comptime_tree(package, Budget::default())
            } else {
                Interpreter::for_comptime(package, Budget::default())
            }
        };
        let mut vm = make_vm(&world).unwrap().with_method_resolver(&resolver);
        // A malformed value fails before selection or entry execution.
        assert_eq!(
            vm.invoke_with_typed_values(id(1), vec![(nested.clone(), value(Term::Char('x')))])
                .unwrap_err()
                .kind,
            ErrorKind::Type
        );
        assert_eq!(calls.get(), 0);
        assert!(vm.events().is_empty());
        let valid = value(Term::Bool(true));
        assert_eq!(
            vm.invoke_with_typed_values(id(1), vec![(nested.clone(), valid.clone())])
                .unwrap_err()
                .kind,
            ErrorKind::UnknownFunction
        );
        assert_eq!(calls.get(), 1);
        assert!(vm.events().is_empty());
        invalid_body.set(false);
        let wrong_domain = Term::Tuple(vec![Term::Tuple(vec![signature(Term::Primitive(
            Primitive::Char,
        ))])]);
        assert_eq!(
            vm.invoke_with_typed_values(id(1), vec![(wrong_domain, valid.clone())])
                .unwrap_err()
                .kind,
            ErrorKind::Type,
        );
        assert!(vm.events().is_empty());

        for flag in [true, false, true] {
            let supplied = value(Term::Bool(flag));
            assert_eq!(
                vm.invoke_with_typed_values(id(1), vec![(nested.clone(), supplied.clone())])
                    .unwrap(),
                supplied
            );
        }
        assert_eq!(
            calls.get(),
            2,
            "failed selection must not enter the dispatch cache"
        );
        assert!(!vm.events().iter().any(|event| matches!(event,
            comptime_interpretor::Event::EnterFunction(declaration) if *declaration == id(2))));

        // Another VM must establish its own selection and contract evidence.
        let mut fresh = make_vm(&world).unwrap().with_method_resolver(&resolver);
        assert_eq!(
            fresh
                .invoke_with_typed_values(id(1), vec![(nested.clone(), valid.clone())])
                .unwrap(),
            valid
        );
        assert_eq!(calls.get(), 3);
        let mut exhausted = make_vm(&world).unwrap().with_method_resolver(&resolver);
        exhausted
            .charge_preparation((exhausted.remaining_steps() - 8) as usize)
            .unwrap();
        assert_eq!(
            exhausted
                .invoke_with_typed_values(id(1), vec![(nested.clone(), valid.clone())])
                .unwrap_err()
                .kind,
            ErrorKind::StepsExhausted,
        );
        assert_eq!(calls.get(), 3);
        assert!(exhausted.events().is_empty());
        let mut changed = world.clone();
        changed.traits[0].methods[0].requirements = vec![nir::program::TypePredicate::Bool(false)];
        let mut rejected = make_vm(&changed).unwrap().with_method_resolver(&resolver);
        assert_eq!(
            rejected
                .invoke_with_typed_values(id(1), vec![(nested.clone(), valid)])
                .unwrap_err()
                .kind,
            ErrorKind::TypeContractRejected
        );
        assert_eq!(calls.get(), 3);
        assert!(rejected.events().is_empty());
    }
}

#[test]
fn a_projected_method_slot_neither_forms_a_callable_nor_supplies_closed_dispatch() {
    let mut package = package();
    let target = id(5);
    package.method_links.push(nir::program::MethodLink {
        source: SourceRange { start: 1, end: 2 },
        declaration: target,
        phase: FunctionPhase::Comptime,
        is_quote: false,
        type_parameters: vec![id(6)],
    });
    let directory = nir::callable_source::Callables::new(&package, &mut 1000).unwrap();
    assert_eq!(
        directory.method_slot(&target),
        Some((FunctionPhase::Comptime, false, &[id(6)][..]))
    );
    assert!(directory.formation(&target).is_none());
    assert!(directory.definition(&target).is_none());
    assert!(directory.quote(&target).is_none());
    assert!(Interpreter::for_comptime(&package, Budget::default()).is_err());
    package.functions[0].body.kind = K::Function(target);
    assert!(
        nir::phases::Inspection::new(&package)
            .check_package_with_evidence(&mut 10000)
            .is_err()
    );
    package.method_links[0].declaration = id(1);
    assert!(nir::callable_source::Callables::new(&package, &mut 1000).is_err());
}
