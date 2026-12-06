use nir::code_interfaces::ExpressionCodeInterface;
use nir::program::LocalId;
use nir::type_computations::Error;
use nir::{DeclarationId, Primitive, Sort, Term};
use std::collections::BTreeMap;

fn interface() -> ExpressionCodeInterface {
    let input = LocalId { owner: 2, index: 1 };
    let fixed = LocalId { owner: 2, index: 2 };
    let ty = Term::Rigid {
        declaration: DeclarationId {
            package: 1,
            local: 3,
        },
        sort: Sort::Type,
    };
    ExpressionCodeInterface {
        infer_context: false,
        context: BTreeMap::from([
            (input, ty.clone()),
            (fixed, Term::Primitive(Primitive::Bool)),
        ]),
        ports: BTreeMap::from([("input\"\n".into(), input)]),
        defaults: BTreeMap::from([(input, LocalId { owner: 8, index: 4 })]),
        result: Term::NormalForm {
            head: DeclarationId {
                package: 1,
                local: 4,
            },
            sort: Sort::Type,
            arguments: vec![ty],
        },
    }
}

#[test]
fn substitution_preserves_normal_form_head_and_fixed_dependencies() {
    let original = interface();
    let output = original
        .try_map_types(|ty| {
            ty.instantiate_types(
                &[DeclarationId {
                    package: 1,
                    local: 3,
                }],
                &[Term::Primitive(Primitive::Char)],
            )
        })
        .unwrap();
    assert_eq!(
        output.context[&LocalId { owner: 2, index: 1 }],
        Term::Primitive(Primitive::Char)
    );
    assert_eq!(
        output.context[&LocalId { owner: 2, index: 2 }],
        Term::Primitive(Primitive::Bool)
    );
    assert_eq!(output.ports, original.ports);
    assert_eq!(output.defaults, original.defaults);
    assert_eq!(
        output.result,
        Term::NormalForm {
            head: DeclarationId {
                package: 1,
                local: 4
            },
            sort: Sort::Type,
            arguments: vec![Term::Primitive(Primitive::Char)]
        }
    );
    assert_ne!(output.result, Term::Primitive(Primitive::Char));
    assert_eq!(original, interface());
}

#[test]
fn failed_type_mapping_does_not_publish_partial_interface() {
    let original = interface();
    let mut seen = 0;
    let result = original.try_map_types(|_| {
        seen += 1;
        if seen == 3 {
            Err("rejected context field")
        } else {
            Ok(Term::Primitive(Primitive::Char))
        }
    });
    assert_eq!(result, Err("rejected context field"));
    assert_eq!(original, interface());
    original
        .try_map_types(|ty| Ok::<_, ()>(ty.clone()))
        .unwrap();
}

#[test]
fn interface_budget_accounts_for_port_names_and_connections() {
    let original = interface();
    let mut remaining = 10000;
    original.charge(&mut remaining).unwrap();
    let needed = 10000 - remaining;
    assert_eq!(original.charge(&mut (needed - 1)), Err(Error::Budget));
    let mut exact = needed;
    original.charge(&mut exact).unwrap();
    assert_eq!(exact, 0);
    let mut long_name = original.clone();
    let binding = *long_name.ports.values().next().unwrap();
    long_name.ports = BTreeMap::from([("x".repeat(needed + 1), binding)]);
    assert_eq!(long_name.charge(&mut needed.clone()), Err(Error::Budget));
    let mut more_defaults = original.clone();
    more_defaults.defaults.insert(
        LocalId { owner: 2, index: 2 },
        LocalId { owner: 8, index: 5 },
    );
    assert_eq!(
        more_defaults.charge(&mut needed.clone()),
        Err(Error::Budget)
    );
    original.charge(&mut 10000).unwrap();
}

#[test]
fn interface_dump_is_deterministic_and_escapes_port_names() {
    let original = interface();
    let text = original.to_string();
    assert!(text.starts_with("(code-interface (infer-context false) (context"));
    assert!(text.contains("(port \"input\\\"\\n\" "));
    assert!(text.contains("(defaults (connect "));
    assert!(!text.contains('\n'));
    let mut reversed = original.clone();
    reversed.context = original
        .context
        .iter()
        .rev()
        .map(|(id, ty)| (*id, ty.clone()))
        .collect();
    assert_eq!(text, reversed.to_string());
}

fn signature() -> nir::code_interfaces::CodeFunctionSignature {
    use nir::code_interfaces::{CodeFunctionSignature, CodeInput};
    let code = interface();
    CodeFunctionSignature {
        input_binders: Default::default(),
        clause_domains: vec![],
        inputs: vec![
            (
                LocalId { owner: 9, index: 0 },
                CodeInput::Data(code.context[&LocalId { owner: 2, index: 1 }].clone()),
            ),
            (
                LocalId { owner: 9, index: 1 },
                CodeInput::Code(code.clone()),
            ),
        ],
        output: code,
    }
}

#[test]
fn whole_signature_substitution_keeps_data_and_code_distinct() {
    use nir::code_interfaces::CodeInput;
    let original = signature();
    let instantiated = original
        .try_map_types(|ty| {
            ty.instantiate_types(
                &[DeclarationId {
                    package: 1,
                    local: 3,
                }],
                &[Term::Primitive(Primitive::Char)],
            )
        })
        .unwrap();
    assert_eq!(
        instantiated.inputs[0],
        (
            LocalId { owner: 9, index: 0 },
            CodeInput::Data(Term::Primitive(Primitive::Char))
        )
    );
    let CodeInput::Code(code) = &instantiated.inputs[1].1 else {
        panic!("code parameter erased to data");
    };
    assert_eq!(code, &instantiated.output);
    assert_eq!(
        code.context[&LocalId { owner: 2, index: 1 }],
        Term::Primitive(Primitive::Char)
    );
    assert_eq!(code.ports, original.output.ports);
    assert_eq!(code.defaults, original.output.defaults);
    assert_eq!(original, signature());
}

#[test]
fn whole_signature_failure_in_output_leaves_inputs_unchanged() {
    let original = signature();
    // Data input, then code-input result + context, then output result.
    let mut visited = 0;
    let result = original.try_map_types(|ty| {
        visited += 1;
        if visited == 5 {
            Err("rejected output")
        } else {
            Ok(ty.clone())
        }
    });
    assert_eq!(result, Err("rejected output"));
    assert_eq!(original, signature());
    assert_eq!(
        original
            .try_map_types(|ty| Ok::<_, ()>(ty.clone()))
            .unwrap(),
        original
    );
}

#[test]
fn whole_signature_budget_includes_inputs_and_nested_interfaces() {
    let original = signature();
    let mut remaining = 10000;
    original.charge(&mut remaining).unwrap();
    let required = 10000 - remaining;
    assert_eq!(original.charge(&mut (required - 1)), Err(Error::Budget));
    let mut exact = required;
    original.charge(&mut exact).unwrap();
    assert_eq!(exact, 0);
    let mut extended = original.clone();
    extended.inputs.push((
        LocalId { owner: 9, index: 2 },
        nir::code_interfaces::CodeInput::Data(Term::Primitive(Primitive::Bool)),
    ));
    assert_eq!(extended.charge(&mut required.clone()), Err(Error::Budget));
}

#[test]
fn whole_signature_dump_keeps_categories_and_context_structure() {
    let text = signature().to_string();
    assert!(text.starts_with("(code-function-signature (clauses) (input-binders) (inputs"));
    assert!(text.contains(" (data "));
    assert!(text.contains(" (code (code-interface "));
    assert!(text.contains("(output (code-interface "));
    assert_eq!(text.matches("(defaults (connect ").count(), 2);
    assert_eq!(text.matches("(port \"input\\\"\\n\" ").count(), 2);
}

#[test]
fn method_signature_preserves_category_through_specialization() {
    use nir::code_interfaces::MethodSignature;
    let original = MethodSignature::Generator(signature());
    assert_eq!(
        original.ordinary(),
        Err(nir::TypeError::ContextualCodeNotCallable)
    );
    assert_eq!(
        original.callable_signature(),
        Err(nir::TypeError::ContextualCodeNotCallable)
    );
    let specialized = original
        .instantiate_types(
            &[DeclarationId {
                package: 1,
                local: 3,
            }],
            &[Term::Primitive(Primitive::Char)],
        )
        .unwrap();
    let MethodSignature::Generator(code) = specialized else {
        panic!("code signature erased")
    };
    assert_eq!(
        code.output.context[&LocalId { owner: 2, index: 1 }],
        Term::Primitive(Primitive::Char)
    );
    let ordinary = MethodSignature::Callable(Term::ComptimeFunction(Box::new(Term::Function {
        parameters: vec![],
        result: Box::new(Term::Primitive(Primitive::Bool)),
    })));
    assert!(ordinary.is_comptime_callable());
    assert!(matches!(
        ordinary.callable_signature().unwrap(),
        Term::Function { .. }
    ));
    assert_ne!(original, ordinary);
    assert_eq!(original.to_string(), signature().to_string());
}

fn code_method() -> nir::program::MethodContract {
    nir::program::MethodContract {
        source: nir::program::SourceRange { start: 32, end: 46 },
        phase: Default::default(),
        is_quote: false,
        is_optional: false,
        pure: true,
        is_unsafe: false,
        is_spec: false,
        type_arguments: vec![],
        type_parameters: vec![],
        capabilities: vec![],
        program: Default::default(),
        parameter_bindings: signature().inputs.iter().map(|(id, _)| *id).collect(),
        by_value_receiver: false,
        by_reference_receiver: false,
        declaration: DeclarationId {
            package: 1,
            local: 8,
        },
        name: "build".into(),
        signature: nir::code_interfaces::MethodSignature::Generator(signature()),
        requirements: vec![],
        default: None,
    }
}

#[test]
fn code_method_contract_cannot_publish_an_ordinary_program_summary() {
    let mut method = code_method();
    assert!(matches!(
        nir::contracts::CallableProgram::method(&method),
        Err(nir::TypeError::ContextualCodeNotCallable)
    ));
    assert!(matches!(
        method.program_summary_declaration_inputs(&[], &[], &[], &[], &mut 1000),
        Err(nir::type_computations::Error::Scope(
            nir::TypeError::ContextualCodeNotCallable
        ))
    ));
    assert!(
        method
            .to_string()
            .contains("(signature (code-function-signature")
    );
    assert!(matches!(
        method.program_summary_declaration_inputs(
            &[DeclarationId {
                package: 1,
                local: 3
            }],
            &[],
            &[],
            &[],
            &mut 1000
        ),
        Err(nir::type_computations::Error::Scope(
            nir::TypeError::ContextualCodeNotCallable
        ))
    ));
    let mut ordinary = method.clone();
    ordinary.parameter_bindings.clear();
    ordinary.signature = Term::ComptimeFunction(Box::new(Term::Function {
        parameters: vec![],
        result: Box::new(Term::Primitive(Primitive::Bool)),
    }))
    .into();
    assert_eq!(
        ordinary
            .program_summary_declaration_inputs(&[], &[], &[], &[], &mut 1000)
            .unwrap()
            .phase,
        nir::program::FunctionPhase::Comptime
    );
    ordinary.is_unsafe = true;
    ordinary.signature =
        Term::UnsafeFunction(Box::new(ordinary.signature.ordinary().unwrap().clone())).into();
    let summary = ordinary
        .program_summary_declaration_inputs(&[], &[], &[], &[], &mut 1000)
        .unwrap();
    assert!(summary.is_unsafe);
    assert!(summary.callable_type().is_comptime_callable());
    assert_eq!(
        &summary.callable_type(),
        ordinary.signature.ordinary().unwrap()
    );
    assert!(ordinary.to_string().contains("(unsafe true)"));
    assert!(
        method
            .program_summary_declaration_inputs(&[], &[], &[], &[], &mut 1000)
            .is_err()
    );
    let consumer = consumer_signature();
    method.parameter_bindings = consumer.inputs.iter().map(|(id, _)| *id).collect();
    method.signature = nir::code_interfaces::MethodSignature::DataConsumer(consumer);
    assert!(matches!(
        nir::contracts::CallableProgram::method(&method),
        Err(nir::TypeError::ContextualCodeNotCallable)
    ));
    assert!(matches!(
        method.program_summary_declaration_inputs(&[], &[], &[], &[], &mut 1000),
        Err(nir::type_computations::Error::Scope(
            nir::TypeError::ContextualCodeNotCallable
        ))
    ));
    assert!(
        method
            .to_string()
            .contains("(signature (data-consumer-signature")
    );
}

fn code_method_package() -> nir::program::Package {
    let id = |local| DeclarationId { package: 1, local };
    nir::program::Package {
        traits: vec![nir::program::Trait {
            declaration: id(7),
            self_parameter: id(3),
            name: "Build".into(),
            methods: vec![code_method()],
            comptime_only: false,
            parents: vec![],
            type_parameters: vec![],
            parameter_types: vec![],
            requirements: vec![],
            capabilities: vec![],
            associated: vec![],
        }]
        .into(),
        ..Default::default()
    }
}

#[test]
fn contextual_declaration_frames_preserve_slots_and_cannot_be_invoked_as_functions() {
    use nir::phases::{ErrorKind, Inspection};
    use nir::program::{Expr, ExprKind, SourceRange};
    let mut package = code_method_package();
    let member = &package.traits[0].methods[0];
    let callable = Term::ComptimeFunction(Box::new(Term::Function {
        parameters: vec![],
        result: Box::new(Term::Primitive(Primitive::Bool)),
    }));
    let source = SourceRange { start: 7, end: 11 };
    let subject = Expr {
        kind: ExprKind::TypeValue(Term::Primitive(Primitive::Bool)),
        ty: Term::Primitive(Primitive::Type),
        source,
    };
    let value = Expr {
        kind: ExprKind::ComptimeFunctionInstance {
            declaration: member.declaration,
            inputs: nir::program::ClauseOperands {
                observations: Default::default(),
                statements: vec![],
                arguments: vec![subject],
            },
        },
        ty: callable,
        source,
    };
    let inspection = Inspection::new(&package);
    assert_eq!(
        inspection.check(&value, &mut 0).unwrap_err().kind,
        ErrorKind::Budget
    );
    let failure = inspection.check(&value, &mut 10_000).unwrap_err();
    assert_eq!(
        failure.message,
        "contextual method cannot supply an ordinary function instance"
    );
    inspection.check_package(&mut 10_000).unwrap();
    package.traits[0].methods[0].parameter_bindings.swap(0, 1);
    let failure = nir::callable_source::Callables::new(&package, &mut 10_000)
        .err()
        .unwrap();
    assert_eq!(failure.message, "contextual method input identity mismatch");
}

#[test]
fn contextual_specifications_read_data_and_keep_code_ports_in_runtime_storage() {
    use nir::code_interfaces::{CodeInput, MethodSignature};
    use nir::program::{EntrySnapshot, Expr, ExprKind, SourceRange};
    let mut package = code_method_package();
    let member = &mut package.traits[0].methods[0];
    let (data, code) = (member.parameter_bindings[0], member.parameter_bindings[1]);
    let MethodSignature::Generator(signature) = &mut member.signature else {
        unreachable!()
    };
    signature.inputs[0].1 = CodeInput::Data(Term::Primitive(Primitive::Bool));
    signature.output.result = Term::Pointer(Box::new(Term::Primitive(Primitive::Bool)));
    let source = SourceRange { start: 20, end: 40 };
    member.program.preconditions.push(Expr {
        kind: ExprKind::Local(data),
        ty: Term::Primitive(Primitive::Bool),
        source,
    });
    nir::phases::validate(&package).unwrap();

    // An expression-code input and the runtime identity in its open context
    // are both unavailable to a construction-time predicate.
    for unavailable in [code, LocalId { owner: 2, index: 1 }] {
        let mut invalid = package.clone();
        invalid.traits[0].methods[0].program.preconditions[0].kind = ExprKind::Local(unavailable);
        let failure = nir::phases::validate(&invalid).unwrap_err();
        assert_eq!(failure.source, source);
        assert_eq!(
            failure.message,
            "contextual contract reads code or its runtime context as ordinary data"
        );
    }

    let mut invalid = package.clone();
    invalid.traits[0].methods[0]
        .program
        .entry_snapshots
        .push(EntrySnapshot {
            parameter: code,
            binding: LocalId { owner: 9, index: 7 },
        });
    assert_eq!(
        nir::phases::validate(&invalid).unwrap_err().message,
        "contextual method entry snapshot requires a data parameter"
    );

    let MethodSignature::Generator(sig) = &mut package.traits[0].methods[0].signature else {
        unreachable!()
    };
    sig.inputs[0].1 = CodeInput::Data(sig.output.result.clone());
    assert_eq!(
        nir::phases::validate(&package).unwrap_err().message,
        "runtime pointer values cannot inhabit comptime storage"
    );
}

#[test]
fn pattern_outputs_and_ordinary_consumer_results_have_distinct_storage_phases() {
    use nir::code_interfaces::{CodeFunctionSignature, MethodSignature, PatternCodeInterface};
    let mut package = code_method_package();
    let member = &mut package.traits[0].methods[0];
    let inputs = signature().inputs;
    let integer = Term::Primitive(Primitive::Integer);
    member.signature = MethodSignature::DataConsumer(CodeFunctionSignature {
        clause_domains: vec![],
        input_binders: BTreeMap::new(),
        inputs: inputs.clone(),
        output: integer.clone(),
    });
    member.program.result_binding = Some(LocalId { owner: 9, index: 7 });
    nir::phases::validate(&package).unwrap();

    let member = &mut package.traits[0].methods[0];
    member.signature = MethodSignature::PatternGenerator(CodeFunctionSignature {
        clause_domains: vec![],
        input_binders: BTreeMap::new(),
        inputs,
        output: PatternCodeInterface {
            subject: Term::Primitive(Primitive::Bool),
            outputs: BTreeMap::from([("matched".into(), integer)]),
        },
    });
    assert_eq!(
        nir::phases::validate(&package).unwrap_err().message,
        "quoted result cannot supply a data result binding"
    );
    package.traits[0].methods[0].program.result_binding = None;
    let error = nir::phases::validate(&package).unwrap_err();
    assert_eq!(error.kind, nir::phases::ErrorKind::Invalid);
    let MethodSignature::PatternGenerator(sig) = &mut package.traits[0].methods[0].signature else {
        unreachable!()
    };
    sig.output
        .outputs
        .insert("matched".into(), Term::Primitive(Primitive::Bool));
    nir::phases::validate(&package).unwrap();
}

#[test]
fn clause_domains_participate_in_mapping_budget_and_dump() {
    let mut original = signature();
    original.clause_domains = vec![
        Term::Primitive(Primitive::Type),
        Term::Primitive(Primitive::Bool),
    ];
    let mapped = original
        .try_map_types(|ty| {
            Ok::<_, ()>(if *ty == Term::Primitive(Primitive::Bool) {
                Term::Primitive(Primitive::Char)
            } else {
                ty.clone()
            })
        })
        .unwrap();
    assert_eq!(
        mapped.clause_domains,
        vec![
            Term::Primitive(Primitive::Type),
            Term::Primitive(Primitive::Char)
        ]
    );
    assert_eq!(original.clause_domains[1], Term::Primitive(Primitive::Bool));
    let mut fuel = 10000;
    signature().charge(&mut fuel).unwrap();
    let base_cost = 10000 - fuel;
    assert_eq!(original.charge(&mut base_cost.clone()), Err(Error::Budget));
    let dump = mapped.to_string();
    assert!(
        dump.contains("(clauses (domain (primitive Type)) (domain (primitive char)))"),
        "{dump}"
    );
}

#[test]
fn pattern_input_interfaces_preserve_category_names_and_type_dependencies() {
    use nir::code_interfaces::{CodeFunctionSignature, CodeInput, PatternCodeInterface};
    let original = interface();
    let ty = original.context[&LocalId { owner: 2, index: 1 }].clone();
    let input = PatternCodeInterface {
        subject: ty.clone(),
        outputs: BTreeMap::from([("value\"\n".into(), ty)]),
    };
    let signature = CodeFunctionSignature {
        input_binders: Default::default(),
        clause_domains: vec![],
        inputs: vec![(
            LocalId { owner: 1, index: 1 },
            CodeInput::Pattern(input.clone()),
        )],
        output: original,
    };
    let mapped = signature
        .try_map_types(|ty| {
            ty.instantiate_types(
                &[DeclarationId {
                    package: 1,
                    local: 3,
                }],
                &[Term::Primitive(Primitive::Bool)],
            )
        })
        .unwrap();
    let CodeInput::Pattern(result) = &mapped.inputs[0].1 else {
        panic!("lost pattern input category")
    };
    assert_eq!(result.subject, Term::Primitive(Primitive::Bool));
    assert!(result.outputs.keys().eq(input.outputs.keys()));
    assert_eq!(
        mapped.inputs[0].1.type_terms().collect::<Vec<_>>(),
        vec![&result.subject, result.outputs.values().next().unwrap()]
    );
    assert!(signature.charge(&mut 0).is_err());
    signature.charge(&mut 10000).unwrap();
    let dump = mapped.to_string();
    assert!(dump.contains("(pattern (pattern-interface"), "{dump}");
    assert!(dump.contains("value\\\"\\n"), "{dump}");
}

#[test]
fn pattern_method_signatures_preserve_output_category_names_and_type_identity() {
    use nir::code_interfaces::{
        CodeInput, MethodSignature, PatternCodeInterface, PatternFunctionSignature,
    };
    let parameter = DeclarationId {
        package: 1,
        local: 3,
    };
    let ty = Term::Rigid {
        declaration: parameter,
        sort: Sort::Type,
    };
    let signature = PatternFunctionSignature {
        input_binders: Default::default(),
        clause_domains: vec![Term::Primitive(Primitive::Type)],
        inputs: vec![(LocalId { owner: 2, index: 1 }, CodeInput::Data(ty.clone()))],
        output: PatternCodeInterface {
            subject: ty.clone(),
            outputs: BTreeMap::from([("value\"\n".into(), ty)]),
        },
    };
    assert_eq!(signature.charge(&mut 0), Err(Error::Budget));
    signature.charge(&mut 1000).unwrap();
    let method = MethodSignature::PatternGenerator(signature);
    assert_eq!(
        method.ordinary(),
        Err(nir::TypeError::ContextualCodeNotCallable)
    );
    assert!(method.is_comptime_callable());
    assert_eq!(method.type_terms().count(), 4);
    let concrete = Term::NormalForm {
        head: DeclarationId {
            package: 1,
            local: 9,
        },
        sort: Sort::Type,
        arguments: vec![Term::Primitive(Primitive::Bool)],
    };
    let MethodSignature::PatternGenerator(specialized) = method
        .instantiate_types(&[parameter], &[concrete.clone()])
        .unwrap()
    else {
        panic!("lost pattern signature")
    };
    assert_eq!(specialized.output.subject, concrete);
    assert_eq!(specialized.output.outputs["value\"\n"], concrete);
    let dump = specialized.to_string();
    assert!(dump.starts_with("(pattern-function-signature"));
    assert!(dump.contains("value\\\"\\n"), "{dump}");
}

fn consumer_signature() -> nir::code_interfaces::DataFunctionSignature {
    use nir::code_interfaces::{CodeInput, DataFunctionSignature, PatternCodeInterface};
    let code = interface();
    let subject = code.result.clone();
    DataFunctionSignature {
        input_binders: Default::default(),
        clause_domains: vec![Term::Primitive(Primitive::Type)],
        inputs: vec![
            (
                LocalId { owner: 9, index: 0 },
                CodeInput::Data(Term::Primitive(Primitive::Bool)),
            ),
            (LocalId { owner: 9, index: 1 }, CodeInput::Code(code)),
            (
                LocalId { owner: 9, index: 2 },
                CodeInput::Pattern(PatternCodeInterface {
                    subject: subject.clone(),
                    outputs: BTreeMap::from([("success\"\n".into(), subject)]),
                }),
            ),
        ],
        output: Term::Primitive(Primitive::Type),
    }
}

#[test]
fn contextual_data_results_do_not_erase_input_categories() {
    use nir::code_interfaces::CodeInput;
    let signature = consumer_signature();
    let before = signature.clone();
    let mapped = signature
        .try_map_types(|ty| {
            ty.instantiate_types(
                &[DeclarationId {
                    package: 1,
                    local: 3,
                }],
                &[Term::Primitive(Primitive::Char)],
            )
        })
        .unwrap();
    assert_eq!(mapped.output, Term::Primitive(Primitive::Type));
    assert!(matches!(
        mapped.inputs[0].1,
        CodeInput::Data(Term::Primitive(Primitive::Bool))
    ));
    let CodeInput::Code(expr) = &mapped.inputs[1].1 else {
        panic!()
    };
    let CodeInput::Pattern(pattern) = &mapped.inputs[2].1 else {
        panic!()
    };
    assert_eq!(
        expr.context[&LocalId { owner: 2, index: 1 }],
        Term::Primitive(Primitive::Char)
    );
    assert!(matches!(expr.result, Term::NormalForm { .. }));
    assert_eq!(expr.result, pattern.subject);
    assert_eq!(pattern.outputs.values().next().unwrap(), &expr.result);
    assert_eq!(expr.ports, interface().ports);
    assert_eq!(expr.defaults, interface().defaults);
    assert_eq!(signature, before);
    let dump = mapped.to_string();
    assert!(
        dump.starts_with("(data-consumer-signature (clauses"),
        "{dump}"
    );
    assert!(dump.contains("(code (code-interface"), "{dump}");
    assert!(dump.contains("(pattern (pattern-interface"), "{dump}");
    assert!(dump.contains("\"success\\\"\\n\""), "{dump}");
    assert!(!dump.contains('\n'));
}

#[test]
fn data_consumer_transforms_are_atomic_through_the_output() {
    let signature = consumer_signature();
    let original = signature.clone();
    let mut visited = Vec::new();
    let failure = signature.try_map_types(|ty| {
        visited.push(ty.clone());
        if visited.len() == 8 {
            Err("output rejected")
        } else {
            Ok(ty.clone())
        }
    });
    assert_eq!(failure, Err("output rejected"));
    assert_eq!(visited.last(), Some(&signature.output));
    assert_eq!(signature, original);
    assert_eq!(
        signature
            .try_map_types(|ty| Ok::<_, ()>(ty.clone()))
            .unwrap(),
        original
    );
}

#[test]
fn data_consumer_budgets_and_dependency_walk_include_code_interfaces() {
    let signature = consumer_signature();
    let mut fuel = 10_000;
    signature.charge(&mut fuel).unwrap();
    let work = 10_000 - fuel;
    assert_eq!(signature.charge(&mut (work - 1)), Err(Error::Budget));
    let mut exact = work;
    signature.charge(&mut exact).unwrap();
    assert_eq!(exact, 0);
    let terms: Vec<_> = signature.type_terms().cloned().collect();
    assert_eq!(terms.len(), 8);
    assert_eq!(terms[0], Term::Primitive(Primitive::Type));
    assert_eq!(terms.last(), Some(&Term::Primitive(Primitive::Type)));
    assert!(terms.iter().any(|ty| matches!(ty, Term::Rigid { .. })));
    assert_eq!(
        terms
            .iter()
            .filter(|ty| matches!(ty, Term::NormalForm { .. }))
            .count(),
        3
    );
}

#[test]
fn data_method_signatures_preserve_categories_and_dependencies() {
    use nir::code_interfaces::MethodSignature;
    let mut signature = consumer_signature();
    signature.output = Term::Rigid {
        declaration: DeclarationId {
            package: 1,
            local: 3,
        },
        sort: Sort::Type,
    };
    let original = MethodSignature::DataConsumer(signature.clone());
    assert!(original.is_comptime_callable());
    assert_eq!(
        original.ordinary(),
        Err(nir::TypeError::ContextualCodeNotCallable)
    );
    assert_eq!(
        original.callable_signature(),
        Err(nir::TypeError::ContextualCodeNotCallable)
    );
    assert_eq!(
        original.clause_domains(),
        Some(signature.clause_domains.as_slice())
    );
    assert_eq!(
        original.type_terms().collect::<Vec<_>>(),
        signature.type_terms().collect::<Vec<_>>()
    );
    let concrete = Term::Primitive(Primitive::Char);
    let mapped = original
        .instantiate_types(
            &[DeclarationId {
                package: 1,
                local: 3,
            }],
            &[concrete.clone()],
        )
        .unwrap();
    let MethodSignature::DataConsumer(mapped) = mapped else {
        panic!("lost data method category")
    };
    assert!(
        !mapped
            .type_terms()
            .any(|ty| ty.mentions_rigid(DeclarationId {
                package: 1,
                local: 3
            }))
    );
    assert!(mapped.type_terms().any(|ty| ty == &concrete));
    assert_eq!(mapped.output, concrete);
    assert_eq!(original.to_string(), signature.to_string());
    assert!(original.to_string().starts_with("(data-consumer-signature"));
    let before = original.clone();
    assert!(
        original
            .try_map_types(|_| Err::<Term, _>("rejected"))
            .is_err()
    );
    assert_eq!(original, before);
}

fn dependent_signature() -> nir::code_interfaces::CodeFunctionSignature {
    use nir::{DeclarationParameter, code_interfaces::CodeInput};
    let mut value = signature();
    value.inputs[0].1 = CodeInput::Data(Term::Primitive(Primitive::Type));
    value.input_binders.insert(
        0,
        DeclarationParameter {
            declaration: DeclarationId {
                package: 1,
                local: 3,
            },
            sort: Sort::Type,
        },
    );
    value
}

#[test]
fn ordinary_input_specialization_preserves_code_context_and_opaque_heads() {
    let original = dependent_signature();
    original.charge(&mut 10000).unwrap();
    assert!(
        original
            .to_string()
            .contains("(input-binders (binder (parameter 0)")
    );
    let mut fuel = 10000;
    let completed = original
        .specialize_input(0, &Term::Primitive(Primitive::Bool), &[], &mut fuel)
        .unwrap();
    assert!(completed.input_binders.is_empty());
    assert_eq!(completed.output.ports, original.output.ports);
    assert_eq!(completed.output.defaults, original.output.defaults);
    assert_eq!(
        completed.output.context[&LocalId { owner: 2, index: 1 }],
        Term::Primitive(Primitive::Bool)
    );
    assert!(
        matches!(&completed.output.result, Term::NormalForm {head, arguments, ..}
        if *head == DeclarationId {package:1,local:4} && arguments == &[Term::Primitive(Primitive::Bool)])
    );
    assert_eq!(original.input_binders.len(), 1);
    let used = 10000 - fuel;
    assert!(
        original
            .specialize_input(0, &Term::Primitive(Primitive::Bool), &[], &mut (used - 1))
            .is_err()
    );
    assert_eq!(
        original
            .specialize_input(0, &Term::Primitive(Primitive::Bool), &[], &mut used.clone())
            .unwrap(),
        completed
    );
}

#[test]
fn dependent_telescope_rejects_forward_references_bad_slots_and_wrong_sorts() {
    use nir::code_interfaces::CodeInput;
    let original = dependent_signature();
    for kind in 0..4 {
        let mut invalid = original.clone();
        match kind {
            0 => {
                invalid
                    .input_binders
                    .insert(1, invalid.input_binders[&0].clone());
            }
            1 => {
                invalid.input_binders.get_mut(&0).unwrap().sort = Sort::ComptimeValue;
            }
            2 => {
                invalid.clause_domains.push(Term::Rigid {
                    declaration: invalid.input_binders[&0].declaration,
                    sort: Sort::Type,
                });
            }
            _ => {
                invalid.inputs[0].1 = CodeInput::Data(Term::Rigid {
                    declaration: invalid.input_binders[&0].declaration,
                    sort: Sort::Type,
                });
            }
        }
        assert!(invalid.charge(&mut 10000).is_err());
    }
    assert!(
        original
            .specialize_input(0, &Term::Bool(true), &[], &mut 10000)
            .is_err()
    );
    assert!(
        original
            .specialize_input(
                0,
                &Term::Bound {
                    depth: 0,
                    index: 0,
                    sort: Sort::Type
                },
                &[],
                &mut 10000
            )
            .is_err()
    );
    assert!(
        original
            .specialize_input(
                0,
                &Term::Bound {
                    depth: 0,
                    index: 0,
                    sort: Sort::Type
                },
                &[vec![Sort::Type]],
                &mut 10000
            )
            .is_ok()
    );
}

#[test]
fn dependent_signature_alignment_renames_only_local_binders() {
    let original = dependent_signature();
    let mut renamed = original.clone();
    let binder = renamed.input_binders.get_mut(&0).unwrap();
    binder.declaration.local = 90;
    let aligned = original
        .align_input_binders(&renamed, &[], &mut 10000)
        .unwrap();
    assert_eq!(aligned.input_binders, renamed.input_binders);
    assert_eq!(aligned.output.ports, original.output.ports);
    assert!(aligned.output.result.mentions_rigid(DeclarationId {
        package: 1,
        local: 90
    }));
    assert!(!aligned.output.result.mentions_rigid(DeclarationId {
        package: 1,
        local: 3
    }));
    let mut missing = original.clone();
    missing.input_binders.clear();
    assert!(
        original
            .align_input_binders(&missing, &[], &mut 10000)
            .is_err()
    );
}

#[test]
fn binder_alignment_does_not_capture_a_free_declaration() {
    let mut actual = dependent_signature();
    let free = DeclarationId {
        package: 9,
        local: 1,
    };
    actual.output.result = Term::Tuple(vec![
        actual.output.result.clone(),
        Term::Rigid {
            declaration: free,
            sort: Sort::Type,
        },
    ]);
    let mut reference = dependent_signature();
    reference.input_binders.get_mut(&0).unwrap().declaration = free;
    assert!(
        actual
            .align_input_binders(&reference, &[], &mut 10000)
            .is_err()
    );
    assert!(actual.output.result.mentions_rigid(free));
    assert_eq!(
        actual.input_binders[&0].declaration,
        DeclarationId {
            package: 1,
            local: 3
        }
    );
    assert!(actual.align_input_binders(&actual, &[], &mut 10000).is_ok());
}

#[test]
fn input_specialization_does_not_capture_caller_data_in_remaining_binders() {
    use nir::{DeclarationParameter, code_interfaces::CodeInput};
    let mut signature = dependent_signature();
    let second = DeclarationId {
        package: 9,
        local: 2,
    };
    signature.inputs.push((
        LocalId { owner: 9, index: 2 },
        CodeInput::Data(Term::Primitive(Primitive::Type)),
    ));
    signature.input_binders.insert(
        2,
        DeclarationParameter {
            declaration: second,
            sort: Sort::Type,
        },
    );
    let colliding = Term::NormalForm {
        head: DeclarationId {
            package: 9,
            local: 3,
        },
        sort: Sort::Type,
        arguments: vec![Term::Rigid {
            declaration: second,
            sort: Sort::Type,
        }],
    };
    assert!(
        signature
            .specialize_input(0, &colliding, &[], &mut 10000)
            .is_err()
    );
    let completed = signature
        .specialize_input(0, &Term::Primitive(Primitive::Bool), &[], &mut 10000)
        .unwrap();
    assert_eq!(completed.input_binders.len(), 1);
    assert_eq!(completed.input_binders[&2].declaration, second);
    assert_eq!(signature.input_binders.len(), 2);
}

#[test]
fn simultaneous_binder_permutations_remain_valid() {
    use nir::{
        DeclarationParameter,
        code_interfaces::{CodeFunctionSignature, CodeInput},
    };
    let a = DeclarationId {
        package: 8,
        local: 1,
    };
    let b = DeclarationId {
        package: 8,
        local: 2,
    };
    let make = |first, second| CodeFunctionSignature {
        clause_domains: vec![],
        input_binders: [
            (
                0,
                DeclarationParameter {
                    declaration: first,
                    sort: Sort::Type,
                },
            ),
            (
                1,
                DeclarationParameter {
                    declaration: second,
                    sort: Sort::Type,
                },
            ),
        ]
        .into_iter()
        .collect(),
        inputs: (0..2)
            .map(|index| {
                (
                    LocalId { owner: 1, index },
                    CodeInput::Data(Term::Primitive(Primitive::Type)),
                )
            })
            .collect(),
        output: Term::Tuple(vec![
            Term::Rigid {
                declaration: first,
                sort: Sort::Type,
            },
            Term::Rigid {
                declaration: second,
                sort: Sort::Type,
            },
        ]),
    };
    let original = make(a, b);
    let swapped = make(b, a);
    let aligned = original
        .align_input_binders(&swapped, &[], &mut 10000)
        .unwrap();
    assert_eq!(aligned.as_ref(), &swapped);
    assert_eq!(original.output, make(a, b).output);
}

#[test]
fn bounded_method_substitution_checks_expansion_scope_and_recovery() {
    use nir::code_interfaces::MethodSignature;
    let id = DeclarationId {
        package: 70,
        local: 1,
    };
    let variable = Term::Rigid {
        declaration: id,
        sort: Sort::Type,
    };
    let signature = MethodSignature::Callable(Term::Tuple(vec![variable; 64]));
    let domain = Term::Primitive(Primitive::Type);
    let argument = Term::Tuple(vec![Term::Primitive(Primitive::Bool); 32]);
    let substitute = |value: &Term, frames: &[Vec<Sort>], fuel: &mut usize| {
        signature.instantiate_declaration_inputs_bounded(
            &[id],
            std::slice::from_ref(&domain),
            std::slice::from_ref(value),
            frames,
            fuel,
        )
    };
    assert_eq!(substitute(&argument, &[], &mut 1000), Err(Error::Budget));
    assert_eq!(
        substitute(&argument, &[], &mut 100_000).unwrap(),
        MethodSignature::Callable(Term::Tuple(vec![argument.clone(); 64]))
    );
    let open = Term::Bound {
        depth: 0,
        index: 0,
        sort: Sort::Type,
    };
    assert!(matches!(
        substitute(&open, &[], &mut 100_000),
        Err(Error::Scope(_))
    ));
    substitute(&open, &[vec![Sort::Type]], &mut 100_000).unwrap();
}

#[test]
fn bounded_contextual_method_substitution_charges_ports_and_keeps_code_category() {
    use nir::code_interfaces::MethodSignature;
    let mut code = signature();
    let binding = *code.output.ports.values().next().unwrap();
    code.output.ports = BTreeMap::from([("p".repeat(5000), binding)]);
    let original = MethodSignature::Generator(code);
    let id = DeclarationId {
        package: 1,
        local: 3,
    };
    let domain = Term::Primitive(Primitive::Type);
    let argument = Term::Primitive(Primitive::U8);
    assert_eq!(
        original.instantiate_declaration_inputs_bounded(
            &[id],
            &[domain.clone()],
            &[argument.clone()],
            &[],
            &mut 1000
        ),
        Err(Error::Budget)
    );
    let specialized = original
        .instantiate_declaration_inputs_bounded(&[id], &[domain], &[argument], &[], &mut 100_000)
        .unwrap();
    let (MethodSignature::Generator(before), MethodSignature::Generator(after)) =
        (&original, specialized)
    else {
        panic!("code category was erased")
    };
    assert_eq!(before.output.ports, after.output.ports);
    assert_eq!(before.output.defaults, after.output.defaults);
    assert_eq!(
        after.output.context[&binding],
        Term::Primitive(Primitive::U8)
    );
    let Term::NormalForm {
        head, arguments, ..
    } = after.output.result
    else {
        panic!("NF head unfolded")
    };
    assert_eq!(
        head,
        DeclarationId {
            package: 1,
            local: 4
        }
    );
    assert_eq!(arguments, vec![Term::Primitive(Primitive::U8)]);
}

#[test]
fn callable_instance_inputs_participate_in_telescope_and_capture_checks() {
    use nir::{
        DeclarationParameter, TraitMethodIdentity, code_interfaces::CodeInput,
        program::InterfaceInstance,
    };
    let signature = dependent_signature();
    let local = signature.input_binders[&0].declaration;
    let free = DeclarationId {
        package: 8,
        local: 7,
    };
    let carrier = |kind, origin, argument| Term::Nominal {
        declaration: DeclarationId {
            package: 8,
            local: 9,
        },
        arguments: vec![match kind {
            0 => Term::FunctionValue {
                declaration: origin,
                arguments: vec![argument],
            },
            1 => Term::ClosureSnapshot {
                factory: origin,
                arguments: vec![argument],
            },
            _ => Term::MethodValue(Box::new(TraitMethodIdentity {
                interface: InterfaceInstance {
                    declaration: origin,
                    arguments: vec![],
                },
                subject: Term::Primitive(Primitive::Bool),
                member: origin,
                method_arguments: vec![argument],
            })),
        }],
    };
    let rigid = |declaration| Term::Rigid {
        declaration,
        sort: Sort::Type,
    };
    for kind in 0..3 {
        let mut actual = signature.clone();
        actual
            .clause_domains
            .push(carrier(kind, free, rigid(local)));
        assert!(
            matches!(actual.charge(&mut 10_000), Err(Error::Structure(message)) if message.contains("before its binding"))
        );
        actual.clause_domains.clear();
        // Matching the origin alone introduces no free input.
        actual
            .clause_domains
            .push(carrier(kind, local, Term::Primitive(Primitive::Bool)));
        actual.charge(&mut 10_000).unwrap();
        let supplied = carrier(kind, local, rigid(free));
        assert!(supplied.mentions_rigid(free));
        assert!(!supplied.mentions_rigid(local));
        actual.output.result = supplied.clone();
        let mut reference = signature.clone();
        reference.input_binders.get_mut(&0).unwrap().declaration = free;
        assert!(
            matches!(actual.align_input_binders(&reference, &[], &mut 10_000),
            Err(Error::Structure(message)) if message.contains("capture a free declaration"))
        );
        actual.inputs.push((
            LocalId { owner: 3, index: 2 },
            CodeInput::Data(Term::Primitive(Primitive::Type)),
        ));
        actual.input_binders.insert(
            2,
            DeclarationParameter {
                declaration: free,
                sort: Sort::Type,
            },
        );
        assert!(
            matches!(actual.specialize_input(0, &supplied, &[], &mut 10_000),
            Err(Error::Structure(message)) if message.contains("capture a caller declaration"))
        );
        actual
            .specialize_input(
                0,
                &carrier(kind, free, Term::Primitive(Primitive::Bool)),
                &[],
                &mut 10_000,
            )
            .unwrap();
    }
}
