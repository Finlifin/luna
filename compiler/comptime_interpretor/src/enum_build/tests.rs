use super::*;
use nir::Sort;
use std::cell::Cell;

fn id(local: u32) -> DeclarationId {
    DeclarationId { package: 90, local }
}

fn p(value: Primitive) -> Term {
    Term::Primitive(value)
}

fn list(element: Term) -> Term {
    Term::NormalForm {
        head: id(1),
        sort: Sort::Type,
        arguments: vec![element],
    }
}

fn world() -> nir::program::Package {
    nir::program::Package {
        normal_forms: vec![nir::normal_forms::Head {
            collector: None,
            role: nir::normal_forms::Role::TypeList,
            declaration: id(1),
            requirements: vec![],
            parameters: vec![nir::normal_forms::Parameter {
                declaration: id(2),
                binding: LocalId { owner: 1, index: 0 },
                kind: nir::normal_forms::Kind::Type,
                ty: p(Primitive::Type),
            }],
        }]
        .into(),
        ..Default::default()
    }
}

fn symbols(names: &[&str]) -> Value {
    Value::List {
        ty: list(p(Primitive::Symbol)),
        values: names
            .iter()
            .map(|name| Value::Symbol((*name).into()))
            .collect(),
    }
}

fn input(shape: &str) -> Value {
    Value::Tuple(vec![
        Value::Symbol("Generated".into()),
        symbols(&["Group"]),
        symbols(&["Group.Data"]),
        symbols(&[shape]),
        Value::List {
            ty: list(list(p(Primitive::Symbol))),
            values: vec![symbols(&["flag"])].into(),
        },
        Value::List {
            ty: list(list(p(Primitive::Type))),
            values: vec![ordinary_type_list(vec![p(Primitive::Bool)])].into(),
        },
    ])
}

fn expression() -> Expr {
    let source = SourceRange { start: 3, end: 7 };
    Expr {
        source,
        ty: p(Primitive::Type),
        kind: K::BuildEnum(Box::new(Expr {
            source,
            ty: Term::Tuple(vec![
                p(Primitive::Symbol),
                list(p(Primitive::Symbol)),
                list(p(Primitive::Symbol)),
                list(p(Primitive::Symbol)),
                list(list(p(Primitive::Symbol))),
                list(list(p(Primitive::Type))),
            ]),
            kind: K::Local(LocalId { owner: 9, index: 0 }),
        })),
    }
}

fn env(value: Value) -> Environment {
    let mut env = Environment::new();
    env.insert(LocalId { owner: 9, index: 0 }, value);
    env
}

fn prepared<'a>(
    request: &EnumBuildRequest,
    commit: Box<dyn FnOnce() -> Result<(), Error> + 'a>,
) -> PreparedEnumBuild<'a> {
    PreparedEnumBuild {
        result: id(10),
        definitions: vec![nir::program::Enum {
            declaration: id(10),
            name: request.name.clone(),
            is_intrinsic: false,
            type_parameters: vec![],
            parameter_types: vec![],
            requirements: vec![],
            capabilities: vec![],
            groups: request.groups.clone(),
            variants: request.variants.clone(),
            encoding: request.encoding.clone(),
            symbol_encoding: request.symbol_encoding.clone(),
        }]
        .into(),
        commit,
    }
}

#[test]
fn build_enum_installs_the_exact_descriptor_and_returns_its_type() {
    for compiled in [false, true] {
        let world = world();
        let commits = Cell::new(0);
        let builder = |request: &EnumBuildRequest, _: &mut u64| {
            Ok(prepared(
                request,
                Box::new(|| {
                    commits.set(commits.get() + 1);
                    Ok(())
                }),
            ))
        };
        let mut vm = Interpreter::for_comptime(&world, Budget::default())
            .unwrap()
            .with_enum_builder(&builder);
        let value = execute(&mut vm, compiled, &expression(), &mut env(input("named"))).unwrap();
        let ty = Term::Nominal {
            declaration: id(10),
            arguments: vec![],
        };
        assert!(matches!(value, Flow::Value(Value::Type(ref actual)) if actual == &ty));
        assert_eq!(commits.get(), 1);
        let reflected = vm.reflect_enum(&ty).unwrap();
        assert_eq!(reflected.groups, ["Group"]);
        assert_eq!(reflected.variants[0].fields, [p(Primitive::Bool)]);
        assert!(expression().to_string().contains("(build-enum"));
    }
}

#[test]
fn malformed_shape_and_runtime_operation_do_not_call_the_builder() {
    for compiled in [false, true] {
        let world = world();
        let calls = Cell::new(0);
        let builder = |request: &EnumBuildRequest, _: &mut u64| {
            calls.set(calls.get() + 1);
            Ok(prepared(request, Box::new(|| Ok(()))))
        };
        let mut vm = Interpreter::for_comptime(&world, Budget::default())
            .unwrap()
            .with_enum_builder(&builder);
        for shape in ["unit", "tuple", "unknown"] {
            assert_eq!(
                execute(&mut vm, compiled, &expression(), &mut env(input(shape)))
                    .unwrap_err()
                    .kind,
                ErrorKind::InvalidDefinition(DefinitionBuildError::VariantShape {
                    name: "Group.Data".into(),
                    shape: shape.into(),
                    names: 1,
                    types: 1
                })
            );
        }
        vm.comptime_only = false;
        assert_eq!(
            execute(&mut vm, compiled, &expression(), &mut env(input("named")))
                .unwrap_err()
                .kind,
            ErrorKind::PhaseMismatch
        );
        assert_eq!(calls.get(), 0);
    }
}

#[test]
fn mismatched_host_descriptor_and_failed_commit_leave_no_definition() {
    for compiled in [false, true] {
        let world = world();
        let commits = Cell::new(0);
        for mismatch in [true, false] {
            let builder = |request: &EnumBuildRequest, _: &mut u64| {
                let mut result = prepared(
                    request,
                    Box::new(|| {
                        commits.set(commits.get() + 1);
                        Err(Error {
                            kind: ErrorKind::InvalidCallPlan,
                            source: None,
                        })
                    }),
                );
                if mismatch {
                    Arc::make_mut(&mut result.definitions)[0].variants[0].name = "Different".into();
                }
                Ok(result)
            };
            let mut vm = Interpreter::for_comptime(&world, Budget::default())
                .unwrap()
                .with_enum_builder(&builder);
            assert!(execute(&mut vm, compiled, &expression(), &mut env(input("named"))).is_err());
            assert!(!vm.enums.contains_key(&id(10)));
        }
        assert_eq!(commits.get(), 1);
    }
}

#[test]
fn host_cannot_refund_fuel_and_early_return_never_calls_it() {
    for compiled in [false, true] {
        let world = world();
        let calls = Cell::new(0);
        let builder = |request: &EnumBuildRequest, remaining: &mut u64| {
            calls.set(calls.get() + 1);
            *remaining = u64::MAX;
            Ok(prepared(request, Box::new(|| Ok(()))))
        };
        let mut vm = Interpreter::for_comptime(&world, Budget::default())
            .unwrap()
            .with_enum_builder(&builder);
        let mut expression = expression();
        let K::BuildEnum(request) = &mut expression.kind else {
            unreachable!()
        };
        request.kind = K::Return(Some(Box::new(Expr {
            source: request.source,
            ty: p(Primitive::Type),
            kind: K::TypeValue(p(Primitive::Bool)),
        })));
        request.ty = p(Primitive::Never);
        expression.ty = p(Primitive::Never);
        assert!(matches!(
            execute(&mut vm, compiled, &expression, &mut Environment::new()).unwrap(),
            Flow::Return(_)
        ));
        assert_eq!(calls.get(), 0);
        let before = vm.remaining_steps();
        execute(
            &mut vm,
            compiled,
            &super::tests::expression(),
            &mut env(input("named")),
        )
        .unwrap();
        assert!(vm.remaining_steps() < before);
        assert_eq!(calls.get(), 1);
    }
}

#[test]
fn segmented_paths_reject_empty_and_embedded_separator_segments_before_host_call() {
    for compiled in [false, true] {
        let world = world();
        let calls = Cell::new(0);
        let builder = |request: &EnumBuildRequest, _: &mut u64| {
            calls.set(calls.get() + 1);
            Ok(prepared(request, Box::new(|| Ok(()))))
        };
        let mut vm = Interpreter::for_comptime(&world, Budget::default())
            .unwrap()
            .with_enum_builder(&builder);
        for segments in [vec![], vec![""], vec!["Group.Data"], vec!["Group", ""]] {
            let Value::Tuple(mut values) = input("named") else {
                unreachable!()
            };
            values[2] = Value::List {
                ty: list(list(p(Primitive::Symbol))),
                values: vec![symbols(&segments)].into(),
            };
            assert_eq!(
                execute(
                    &mut vm,
                    compiled,
                    &expression(),
                    &mut env(Value::Tuple(values))
                )
                .unwrap_err()
                .kind,
                ErrorKind::InvalidDefinition(DefinitionBuildError::InvalidPath)
            );
        }
        assert_eq!(calls.get(), 0);
        let Value::Tuple(mut values) = input("named") else {
            unreachable!()
        };
        values[1] = Value::List {
            ty: list(list(p(Primitive::Symbol))),
            values: vec![symbols(&["Group"])].into(),
        };
        values[2] = Value::List {
            ty: list(list(p(Primitive::Symbol))),
            values: vec![symbols(&["Group", "Data"])].into(),
        };
        execute(
            &mut vm,
            compiled,
            &expression(),
            &mut env(Value::Tuple(values)),
        )
        .unwrap();
        assert_eq!(calls.get(), 1);
    }
}

#[test]
fn duplicate_payload_diagnostic_does_not_publish_or_poison_recovery() {
    for compiled in [false, true] {
        let world = world();
        let calls = Cell::new(0);
        let builder = |request: &EnumBuildRequest, _: &mut u64| {
            calls.set(calls.get() + 1);
            Ok(prepared(request, Box::new(|| Ok(()))))
        };
        let mut vm = Interpreter::for_comptime(&world, Budget::default())
            .unwrap()
            .with_enum_builder(&builder);
        let Value::Tuple(mut values) = input("named") else {
            unreachable!()
        };
        values[4] = Value::List {
            ty: list(list(p(Primitive::Symbol))),
            values: vec![symbols(&["flag", "flag"])].into(),
        };
        values[5] = Value::List {
            ty: list(list(p(Primitive::Type))),
            values: vec![ordinary_type_list(vec![
                p(Primitive::Bool),
                p(Primitive::Bool),
            ])]
            .into(),
        };
        let error = execute(
            &mut vm,
            compiled,
            &expression(),
            &mut env(Value::Tuple(values)),
        )
        .unwrap_err();
        assert_eq!(
            error.kind,
            ErrorKind::InvalidDefinition(DefinitionBuildError::DuplicateField {
                owner: "Group.Data".into(),
                name: "flag".into(),
            })
        );
        assert_eq!(error.source, Some(expression().source));
        assert_eq!(calls.get(), 0);
        assert!(!vm.enums.contains_key(&id(10)));
        execute(&mut vm, compiled, &expression(), &mut env(input("named"))).unwrap();
        assert_eq!(calls.get(), 1);
        assert!(vm.enums.contains_key(&id(10)));
    }
}

#[test]
fn ordinary_enum_builder_rejects_host_added_symbol_encoding_before_commit() {
    for compiled in [false, true] {
        let world = world();
        let commits = Cell::new(0);
        let altered = Cell::new(true);
        let builder = |request: &EnumBuildRequest, _: &mut u64| {
            let mut result = prepared(
                request,
                Box::new(|| {
                    commits.set(commits.get() + 1);
                    Ok(())
                }),
            );
            if altered.get() {
                Arc::make_mut(&mut result.definitions)[0].symbol_encoding = Some(
                    nir::enum_encoding::SymbolRepresentation::new(
                        vec![nir::enum_encoding::SymbolVariant {
                            name: "Group.Data".into(),
                            value: "different-abi".into(),
                        }],
                        &mut comptime_runtime::Budget::default(),
                    )
                    .unwrap(),
                );
            }
            Ok(result)
        };
        let Value::Tuple(mut values) = input("unit") else {
            unreachable!()
        };
        values[4] = Value::List {
            ty: list(list(p(Primitive::Symbol))),
            values: vec![symbols(&[])].into(),
        };
        values[5] = Value::List {
            ty: list(list(p(Primitive::Type))),
            values: vec![ordinary_type_list(vec![])].into(),
        };
        let input = Value::Tuple(values);
        let mut vm = Interpreter::for_comptime(&world, Budget::default())
            .unwrap()
            .with_enum_builder(&builder);
        let error = execute(&mut vm, compiled, &expression(), &mut env(input.clone())).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Type);
        assert_eq!(commits.get(), 0);
        assert!(!vm.enums.contains_key(&id(10)));
        altered.set(false);
        execute(&mut vm, compiled, &expression(), &mut env(input)).unwrap();
        assert_eq!(commits.get(), 1);
        assert!(vm.enums[&id(10)].symbol_encoding.is_none());
    }
}

#[test]
fn ordinary_enum_builder_rejects_host_added_metadata_before_commit() {
    for compiled in [false, true] {
        for case in 0..5 {
            let world = world();
            let commits = Cell::new(0);
            let altered = Cell::new(true);
            let builder = |request: &EnumBuildRequest, _: &mut u64| {
                let mut result = prepared(
                    request,
                    Box::new(|| {
                        commits.set(commits.get() + 1);
                        Ok(())
                    }),
                );
                if altered.get() {
                    let definition = &mut Arc::make_mut(&mut result.definitions)[0];
                    match case {
                        0 => definition.is_intrinsic = true,
                        1 => definition.type_parameters.push(id(20)),
                        2 => definition.parameter_types.push(p(Primitive::Type)),
                        3 => definition
                            .requirements
                            .push(nir::program::TypePredicate::Bool(true)),
                        4 => definition
                            .capabilities
                            .push(nir::program::TraitRequirement {
                                interface_arguments: vec![],
                                subject: p(Primitive::Bool),
                                interface: id(21),
                            }),
                        _ => unreachable!(),
                    }
                }
                Ok(result)
            };
            let mut vm = Interpreter::for_comptime(&world, Budget::default())
                .unwrap()
                .with_enum_builder(&builder);
            let error =
                execute(&mut vm, compiled, &expression(), &mut env(input("named"))).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Type, "case {case}");
            assert_eq!(error.source, Some(expression().source));
            assert_eq!(commits.get(), 0);
            assert!(!vm.enums.contains_key(&id(10)));
            altered.set(false);
            execute(&mut vm, compiled, &expression(), &mut env(input("named"))).unwrap();
            assert_eq!(commits.get(), 1);
        }
    }
}

#[test]
fn ordinary_struct_builder_rejects_host_added_metadata_before_commit() {
    for compiled in [false, true] {
        // Reuse the same meta.List world to exercise the sibling descriptor protocol.
        for case in 0..5 {
            let world = world();
            let commits = Cell::new(0);
            let altered = Cell::new(true);
            let builder = |request: &StructBuildRequest, _: &mut u64| {
                let mut definition = nir::program::Struct {
                    declaration: id(10),
                    name: request.name.clone(),
                    fields: request
                        .fields
                        .iter()
                        .map(|field| (field.name.clone(), field.ty.clone()))
                        .collect(),
                    type_parameters: vec![],
                    parameter_types: vec![],
                    requirements: vec![],
                    capabilities: vec![],
                    packed: nir::program::PackedMode::None,
                };
                if altered.get() {
                    match case {
                        0 => definition.type_parameters.push(id(20)),
                        1 => definition.parameter_types.push(p(Primitive::Type)),
                        2 => definition
                            .requirements
                            .push(nir::program::TypePredicate::Bool(true)),
                        3 => definition
                            .capabilities
                            .push(nir::program::TraitRequirement {
                                interface_arguments: vec![],
                                subject: p(Primitive::Bool),
                                interface: id(21),
                            }),
                        4 => definition.packed = nir::program::PackedMode::Byte,
                        _ => unreachable!(),
                    }
                }
                Ok(PreparedStructBuild {
                    result: id(10),
                    definitions: vec![definition].into(),
                    commit: Box::new(|| {
                        commits.set(commits.get() + 1);
                        Ok(())
                    }),
                })
            };
            let source = SourceRange { start: 3, end: 7 };
            let expr = Expr {
                source,
                ty: p(Primitive::Type),
                kind: K::BuildStruct(Box::new(Expr {
                    source,
                    ty: Term::Tuple(vec![
                        p(Primitive::Symbol),
                        list(p(Primitive::Symbol)),
                        list(p(Primitive::Type)),
                    ]),
                    kind: K::Local(LocalId { owner: 9, index: 0 }),
                })),
            };
            let input = Value::Tuple(vec![
                Value::Symbol("Generated".into()),
                symbols(&["flag"]),
                ordinary_type_list(vec![p(Primitive::Bool)]),
            ]);
            let mut vm = Interpreter::for_comptime(&world, Budget::default())
                .unwrap()
                .with_struct_builder(&builder);
            let error = execute(&mut vm, compiled, &expr, &mut env(input.clone())).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Type, "case {case}");
            assert_eq!(error.source, Some(source));
            assert_eq!(commits.get(), 0);
            assert!(!vm.structs.contains_key(&id(10)));
            altered.set(false);
            assert!(
                matches!(execute(&mut vm, compiled, &expr, &mut env(input)).unwrap(), Flow::Value(Value::Type(Term::Nominal { declaration, .. })) if declaration == id(10))
            );
            assert_eq!(commits.get(), 1);
        }
    }
}

fn symbol_input(codes: &[&str]) -> Value {
    let Value::Tuple(mut values) = input("unit") else {
        unreachable!()
    };
    values[4] = Value::List {
        ty: list(list(p(Primitive::Symbol))),
        values: vec![symbols(&[])].into(),
    };
    values[5] = Value::List {
        ty: list(list(p(Primitive::Type))),
        values: vec![ordinary_type_list(vec![])].into(),
    };
    values.push(symbols(codes));
    Value::Tuple(values)
}

fn symbol_expression() -> Expr {
    let mut expr = expression();
    let K::BuildEnum(inner) = &mut expr.kind else {
        unreachable!()
    };
    let Term::Tuple(types) = &mut inner.ty else {
        unreachable!()
    };
    types.push(list(p(Primitive::Symbol)));
    expr
}

#[test]
fn symbol_enum_builder_installs_encoding_and_rejects_host_replacement() {
    for compiled in [false, true] {
        let world = world();
        let commits = Cell::new(0);
        let tamper = Cell::new(true);
        let builder = |request: &EnumBuildRequest, _: &mut u64| {
            assert!(request.to_string().contains("(symbol-encoding"));
            let mut result = prepared(
                request,
                Box::new(|| {
                    commits.set(commits.get() + 1);
                    Ok(())
                }),
            );
            if tamper.get() {
                Arc::make_mut(&mut result.definitions)[0].symbol_encoding = Some(
                    nir::enum_encoding::SymbolRepresentation::new(
                        vec![nir::enum_encoding::SymbolVariant {
                            name: "Group.Data".into(),
                            value: "wrong".into(),
                        }],
                        &mut comptime_runtime::Budget::default(),
                    )
                    .unwrap(),
                );
            }
            Ok(result)
        };
        let mut vm = Interpreter::for_comptime(&world, Budget::default())
            .unwrap()
            .with_enum_builder(&builder);
        let error = execute(
            &mut vm,
            compiled,
            &symbol_expression(),
            &mut env(symbol_input(&["wire"])),
        )
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Type);
        assert_eq!(commits.get(), 0);
        assert!(!vm.enums.contains_key(&id(10)));
        tamper.set(false);
        execute(
            &mut vm,
            compiled,
            &symbol_expression(),
            &mut env(symbol_input(&["wire"])),
        )
        .unwrap();
        assert_eq!(commits.get(), 1);
        assert_eq!(
            vm.enums[&id(10)]
                .symbol_encoding
                .as_ref()
                .unwrap()
                .encode(0),
            Some("wire")
        );
    }
}

#[test]
fn symbol_enum_builder_rejects_code_count_before_calling_host() {
    for compiled in [false, true] {
        let world = world();
        let calls = Cell::new(0);
        let builder = |request: &EnumBuildRequest, _: &mut u64| {
            calls.set(calls.get() + 1);
            Ok(prepared(request, Box::new(|| Ok(()))))
        };
        let mut vm = Interpreter::for_comptime(&world, Budget::default())
            .unwrap()
            .with_enum_builder(&builder);
        for codes in [&[][..], &["a", "b"][..]] {
            let error = execute(
                &mut vm,
                compiled,
                &symbol_expression(),
                &mut env(symbol_input(codes)),
            )
            .unwrap_err();
            assert_eq!(
                error.kind,
                ErrorKind::InvalidDefinition(DefinitionBuildError::SymbolCodeCount {
                    variants: 1,
                    codes: codes.len()
                })
            );
            assert_eq!(error.source, Some(symbol_expression().source));
            assert_eq!(calls.get(), 0);
        }
        execute(
            &mut vm,
            compiled,
            &symbol_expression(),
            &mut env(symbol_input(&["wire"])),
        )
        .unwrap();
        assert_eq!(calls.get(), 1);
    }
}

fn integers(values: &[u128]) -> Value {
    Value::List {
        ty: list(p(Primitive::Integer)),
        values: values
            .iter()
            .map(|value| Value::Integer(comptime_runtime::Integer::from_u128(*value)))
            .collect(),
    }
}

fn fixed_input(width: u128, base: Option<Primitive>) -> Value {
    let Value::Tuple(mut values) = symbol_input(&[]) else {
        unreachable!()
    };
    values[6] = Value::Tuple(vec![
        Value::Integer(comptime_runtime::Integer::from_u128(width)),
        Value::Optional {
            ty: Term::Optional(Box::new(p(Primitive::Type))),
            value: base.map(|base| Box::new(Value::Type(p(base)))),
        },
        integers(&[255]),
        integers(&[42]),
        Value::List {
            ty: list(list(p(Primitive::Integer))),
            values: vec![integers(&[])].into(),
        },
    ]);
    Value::Tuple(values)
}

fn fixed_expression() -> Expr {
    let mut expr = symbol_expression();
    let K::BuildEnum(inner) = &mut expr.kind else {
        unreachable!()
    };
    let Term::Tuple(types) = &mut inner.ty else {
        unreachable!()
    };
    types[6] = Term::Tuple(vec![
        p(Primitive::Integer),
        Term::Optional(Box::new(p(Primitive::Type))),
        list(p(Primitive::Integer)),
        list(p(Primitive::Integer)),
        list(list(p(Primitive::Integer))),
    ]);
    expr
}

#[test]
fn fixed_enum_builder_preserves_base_identity_and_rejects_host_changes() {
    for compiled in [false, true] {
        let world = world();
        let commits = Cell::new(0);
        let tamper = Cell::new(true);
        let builder = |request: &EnumBuildRequest, _: &mut u64| {
            assert!(request.to_string().contains("(enum-representation"));
            let mut result = prepared(
                request,
                Box::new(|| {
                    commits.set(commits.get() + 1);
                    Ok(())
                }),
            );
            if tamper.get() {
                Arc::make_mut(&mut result.definitions)[0]
                    .encoding
                    .as_mut()
                    .unwrap()
                    .base_type = None;
            }
            Ok(result)
        };
        let mut vm = Interpreter::for_comptime(&world, Budget::default())
            .unwrap()
            .with_enum_builder(&builder);
        let error = execute(
            &mut vm,
            compiled,
            &fixed_expression(),
            &mut env(fixed_input(8, Some(Primitive::U8))),
        )
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Type);
        assert_eq!(commits.get(), 0);
        assert!(!vm.enums.contains_key(&id(10)));
        tamper.set(false);
        execute(
            &mut vm,
            compiled,
            &fixed_expression(),
            &mut env(fixed_input(8, Some(Primitive::U8))),
        )
        .unwrap();
        assert_eq!(commits.get(), 1);
        let encoding = vm.enums[&id(10)].encoding.as_ref().unwrap();
        assert_eq!(encoding.base_type, Some(Primitive::U8));
        assert_eq!(encoding.variants()[0].fixed_value().words(), &[42]);
    }
}

#[test]
fn fixed_enum_builder_checks_size_limits_before_host_publication() {
    for compiled in [false, true] {
        let world = world();
        let calls = Cell::new(0);
        let builder = |request: &EnumBuildRequest, _: &mut u64| {
            calls.set(calls.get() + 1);
            Ok(prepared(request, Box::new(|| Ok(()))))
        };
        let mut vm = Interpreter::for_comptime(&world, Budget::default())
            .unwrap()
            .with_enum_builder(&builder);
        let error = execute(
            &mut vm,
            compiled,
            &fixed_expression(),
            &mut env(fixed_input(1_000_000_000, None)),
        )
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::RepresentationSizeLimit);
        assert_eq!(error.source, Some(fixed_expression().source));
        assert_eq!(calls.get(), 0);
        execute(
            &mut vm,
            compiled,
            &fixed_expression(),
            &mut env(fixed_input(8, None)),
        )
        .unwrap();
        assert_eq!(calls.get(), 1);
    }
}

fn execute(
    vm: &mut Interpreter<'_>,
    compiled: bool,
    expr: &Expr,
    env: &mut Environment,
) -> Result<Flow, Error> {
    if compiled {
        let code = Arc::new(comptime_compiler::compile(expr, &mut 100000).unwrap());
        vm.execute_code(&code, env)
    } else {
        vm.eval(expr, env)
    }
}

#[test]
fn enum_builder_accepts_ordinary_type_lists_without_erasing_element_checks() {
    for compiled in [false, true] {
        let world = world();
        let commits = Cell::new(0);
        let builder = |request: &EnumBuildRequest, _: &mut u64| {
            assert_eq!(request.variants[0].fields, vec![p(Primitive::Bool)]);
            Ok(prepared(
                request,
                Box::new(|| {
                    commits.set(commits.get() + 1);
                    Ok(())
                }),
            ))
        };
        let mut vm = Interpreter::for_comptime(&world, Budget::default())
            .unwrap()
            .with_enum_builder(&builder);
        for bad in [true, false] {
            let Value::Tuple(mut packet) = input("named") else {
                panic!()
            };
            packet[5] = Value::List {
                ty: list(list(p(Primitive::Type))),
                values: vec![Value::List {
                    ty: list(p(Primitive::Type)),
                    values: vec![if bad {
                        Value::Bool(true)
                    } else {
                        Value::Type(p(Primitive::Bool))
                    }]
                    .into(),
                }]
                .into(),
            };
            let result = execute(
                &mut vm,
                compiled,
                &expression(),
                &mut env(Value::Tuple(packet)),
            );
            if bad {
                assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
                assert_eq!(commits.get(), 0);
            } else {
                assert!(matches!(result.unwrap(), Flow::Value(Value::Type(_))));
                assert_eq!(commits.get(), 1);
            }
        }
    }
}

fn ordinary_type_list(types: Vec<nir::Term>) -> Value {
    Value::List {
        ty: list(p(Primitive::Type)),
        values: types.into_iter().map(Value::Type).collect(),
    }
}
