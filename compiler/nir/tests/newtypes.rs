use nir::newtypes::Newtype;
use nir::program::Package;
use nir::{DeclarationId, Primitive, Sort, Term};

fn id(local: u32) -> DeclarationId {
    DeclarationId { package: 1, local }
}

fn generic() -> Newtype {
    Newtype {
        capture_count: 0,
        parameter_types: vec![],
        declaration: id(1),
        name: "Id\"\\\n".into(),
        type_parameters: vec![id(2)],
        representation: Term::Rigid {
            declaration: id(2),
            sort: Sort::Type,
        },
        requirements: vec![],
        capabilities: vec![],
    }
}

#[test]
fn captured_environment_must_be_explicit_in_nominal_identity() {
    let mut definition = generic();
    definition.representation = Term::Tuple(vec![
        Term::Rigid {
            declaration: id(2),
            sort: Sort::Type,
        },
        Term::Rigid {
            declaration: id(3),
            sort: Sort::Type,
        },
    ]);
    let mut package = Package {
        newtypes: vec![definition.clone()].into(),
        ..Default::default()
    };
    assert_eq!(
        nir::newtypes::validate(&package),
        Err("newtype representation has an undeclared captured parameter")
    );
    definition.type_parameters.push(id(3));
    package.newtypes[0] = definition.clone();
    assert!(nir::newtypes::validate(&package).is_ok());
    let first = vec![
        Term::Primitive(Primitive::Bool),
        Term::Primitive(Primitive::Char),
    ];
    let second = vec![
        Term::Primitive(Primitive::Bool),
        Term::Primitive(Primitive::Bool),
    ];
    for arguments in [&first, &second] {
        assert_eq!(
            definition.instantiate_representation(arguments).unwrap(),
            Term::Tuple(arguments.clone())
        );
    }
    assert_ne!(
        Term::Nominal {
            declaration: definition.declaration,
            arguments: first
        },
        Term::Nominal {
            declaration: definition.declaration,
            arguments: second
        }
    );
}

#[test]
fn representation_substitution_preserves_nominal_and_opaque_heads() {
    let definition = generic();
    for argument in [
        Term::Primitive(Primitive::Bool),
        Term::Nominal {
            declaration: id(3),
            arguments: vec![],
        },
        Term::NormalForm {
            head: id(4),
            sort: Sort::Type,
            arguments: vec![Term::Primitive(Primitive::Bool)],
        },
    ] {
        assert_eq!(
            definition
                .instantiate_representation(&[argument.clone()])
                .unwrap(),
            argument
        );
        assert_ne!(
            Term::Nominal {
                declaration: definition.declaration,
                arguments: vec![argument.clone()]
            },
            argument
        );
    }
    assert!(definition.instantiate_representation(&[]).is_err());
    assert!(
        definition
            .instantiate_representation(&[Term::Bool(true)])
            .is_err()
    );
    assert!(
        definition
            .instantiate_representation(&[
                Term::Primitive(Primitive::Bool),
                Term::Primitive(Primitive::Bool)
            ])
            .is_err()
    );
}

#[test]
fn representation_instantiation_requires_the_callers_scope() {
    let definition = generic();
    let bound = Term::Bound {
        depth: 0,
        index: 0,
        sort: Sort::Type,
    };
    assert!(
        definition
            .instantiate_representation(&[bound.clone()])
            .is_err()
    );
    assert_eq!(
        definition
            .instantiate_representation_in_scope(&[bound.clone()], &[vec![Sort::Type]])
            .unwrap(),
        bound
    );
}

#[test]
fn metadata_rejects_duplicate_identity_parameters_and_non_types() {
    let definition = generic();
    let mut package = Package {
        newtypes: vec![definition.clone()].into(),
        ..Default::default()
    };
    assert!(nir::normal_forms::validate(&package).is_ok());
    package.newtypes.push(definition.clone());
    assert!(nir::normal_forms::validate(&package).is_err());
    package.newtypes.pop();
    package.newtypes[0].type_parameters.push(id(2));
    assert!(nir::normal_forms::validate(&package).is_err());
    package.newtypes[0] = definition.clone();
    package.structs.push(nir::program::Struct {
        parameter_types: vec![],
        declaration: definition.declaration,
        name: "collision".into(),
        type_parameters: vec![],
        requirements: vec![],
        capabilities: vec![],
        fields: vec![],
        packed: nir::program::PackedMode::None,
    });
    assert!(nir::normal_forms::validate(&package).is_err());
    package.structs.clear();
    package.newtypes[0] = definition;
    package.newtypes[0].representation = Term::Bool(true);
    assert!(nir::normal_forms::validate(&package).is_err());
}

#[test]
fn descriptor_dump_escapes_names_and_keeps_representation_separate() {
    let text = generic().to_string();
    assert!(text.starts_with("(newtype (id "));
    assert!(text.contains("(representation (rigid"), "{text}");
    assert!(text.contains("Id\\\"\\\\\\n"), "{text}");
}

fn nominal(local: u32, arguments: Vec<Term>) -> Term {
    Term::Nominal {
        declaration: id(local),
        arguments,
    }
}

fn wrapper(local: u32, representation: Term) -> Newtype {
    Newtype {
        capture_count: 0,
        parameter_types: vec![],
        declaration: id(local),
        name: format!("Wrapper{local}"),
        representation,
        type_parameters: vec![],
        capabilities: vec![],
        requirements: vec![],
    }
}

#[test]
fn conversion_matrix_follows_only_declared_direct_edges() {
    use nir::newtypes::{Direction, conversion};
    let byte = Term::Primitive(Primitive::U8);
    let word = Term::Primitive(Primitive::U16);
    let definitions = vec![
        wrapper(10, byte.clone()),
        wrapper(11, byte.clone()),
        wrapper(12, nominal(10, vec![])),
        wrapper(13, word.clone()),
    ];
    let types = [
        byte,
        word,
        nominal(10, vec![]),
        nominal(11, vec![]),
        nominal(12, vec![]),
        nominal(13, vec![]),
    ];
    // Independent adjacency table: neither equal-width siblings nor the
    // grandparent/grandchild relationship is an explicit conversion edge.
    let edges = [(0, 2, 10), (0, 3, 11), (2, 4, 12), (1, 5, 13)];
    for (i, source) in types.iter().enumerate() {
        for (j, target) in types.iter().enumerate() {
            let expected = edges.iter().find_map(|&(from, to, owner)| {
                if (i, j) == (from, to) {
                    Some((Direction::Wrap, id(owner)))
                } else if (i, j) == (to, from) {
                    Some((Direction::Unwrap, id(owner)))
                } else {
                    None
                }
            });
            let actual = conversion(&definitions, source, target, &[], &mut 10_000).unwrap();
            assert_eq!(
                actual.as_ref().map(|p| (p.direction(), p.declaration())),
                expected,
                "{i}->{j}"
            );
            if let Some(plan) = actual {
                assert_eq!(plan.source(), source);
                assert_eq!(plan.target(), target);
                assert!(plan.to_string().starts_with("(newtype-conversion "));
            }
        }
    }
}

#[test]
fn conversions_preserve_generic_arguments_scope_and_opaque_heads() {
    use nir::newtypes::{ConversionError, conversion};
    let definition = generic();
    let bound = Term::Bound {
        depth: 0,
        index: 0,
        sort: Sort::Type,
    };
    let head = Term::NormalForm {
        head: id(40),
        sort: Sort::Type,
        arguments: vec![bound.clone()],
    };
    let wrapped = nominal(1, vec![head.clone()]);
    assert!(
        conversion(
            &[definition.clone()],
            &head,
            &wrapped,
            &[vec![Sort::Type]],
            &mut 10_000
        )
        .unwrap()
        .is_some()
    );
    assert!(matches!(
        conversion(&[definition.clone()], &head, &wrapped, &[], &mut 10_000),
        Err(ConversionError::Type(_))
    ));
    assert!(
        conversion(
            &[definition.clone()],
            &bound,
            &wrapped,
            &[vec![Sort::Type]],
            &mut 10_000
        )
        .unwrap()
        .is_none()
    );
    let wrong_arguments = nominal(1, vec![Term::Primitive(Primitive::Bool)]);
    assert!(
        conversion(
            &[definition],
            &head,
            &wrong_arguments,
            &[vec![Sort::Type]],
            &mut 10_000
        )
        .unwrap()
        .is_none()
    );
}

#[test]
fn malformed_conversion_queries_are_errors_not_absent_edges() {
    use nir::newtypes::{ConversionError, conversion};
    let definition = generic();
    let boolean = Term::Primitive(Primitive::Bool);
    for malformed in [nominal(1, vec![]), nominal(1, vec![Term::Bool(true)])] {
        assert!(matches!(
            conversion(
                &[definition.clone()],
                &malformed,
                &boolean,
                &[],
                &mut 10_000
            ),
            Err(ConversionError::Type(_))
        ));
    }
    assert!(matches!(
        conversion(
            &[definition.clone()],
            &Term::Bool(true),
            &boolean,
            &[],
            &mut 10_000
        ),
        Err(ConversionError::Type(_))
    ));
    let wrapped = nominal(1, vec![boolean.clone()]);
    assert_eq!(
        conversion(
            &[definition.clone(), definition],
            &wrapped,
            &boolean,
            &[],
            &mut 10_000
        ),
        Err(ConversionError::DuplicateIdentity(id(1)))
    );
}

#[test]
fn conversion_budget_failure_is_recoverable_and_never_proves_absence() {
    use nir::newtypes::{ConversionError, conversion};
    let definition = generic();
    let representation = Term::Tuple(vec![Term::Primitive(Primitive::Bool); 64]);
    let wrapped = nominal(1, vec![representation.clone()]);
    let mut failures = 0;
    for available in [0, 1, 16, 128] {
        let mut fuel = available;
        let result = conversion(
            &[definition.clone()],
            &wrapped,
            &representation,
            &[],
            &mut fuel,
        );
        assert_eq!(result, Err(ConversionError::Budget));
        assert_eq!(fuel, 0);
        failures += 1;
    }
    assert_eq!(failures, 4);
    assert!(
        conversion(&[definition], &wrapped, &representation, &[], &mut 10_000)
            .unwrap()
            .is_some()
    );
}

#[test]
fn representation_expansion_is_charged_before_substituting_repeated_arguments() {
    use nir::newtypes::ConversionError;
    let mut definition = generic();
    definition.representation = Term::Tuple(vec![definition.representation; 128]);
    let argument = Term::Tuple(vec![Term::Primitive(Primitive::Bool); 128]);
    let mut fuel = 1_000;
    assert_eq!(
        definition.representation_budgeted(&[argument.clone()], &[], &mut fuel),
        Err(ConversionError::Budget)
    );
    assert_eq!(fuel, 0);
    let value = definition
        .representation_budgeted(&[argument.clone()], &[], &mut 100_000)
        .unwrap();
    assert_eq!(value, Term::Tuple(vec![argument; 128]));
}

#[test]
fn package_admission_bounds_newtype_representations_before_recursive_copying() {
    let mut representation = Term::Primitive(Primitive::Bool);
    for _ in 0..140 {
        representation = Term::Pointer(Box::new(representation));
    }
    let mut package = Package {
        newtypes: vec![wrapper(10, representation)].into(),
        ..Default::default()
    };
    assert!(nir::normal_forms::validate(&package).is_err());
    package.newtypes[0].representation = Term::Primitive(Primitive::Bool);
    assert!(nir::normal_forms::validate(&package).is_ok());
}

#[test]
fn captures_in_formation_premises_belong_to_the_nominal_telescope() {
    use nir::program::{TraitRequirement, TypePredicate};
    let parameter = Term::Rigid {
        declaration: id(3),
        sort: Sort::Type,
    };
    let capability = TraitRequirement {
        subject: parameter.clone(),
        interface: id(9),
        interface_arguments: vec![],
    };
    for (requirements, capabilities) in [
        (
            vec![TypePredicate::Not(Box::new(TypePredicate::Or(vec![
                TypePredicate::And(vec![TypePredicate::Equal(
                    parameter.clone(),
                    Term::Primitive(Primitive::Bool),
                )]),
            ])))],
            vec![],
        ),
        (vec![TypePredicate::Trait(capability.clone())], vec![]),
        (vec![], vec![capability.clone()]),
        (
            vec![],
            vec![TraitRequirement {
                subject: Term::Primitive(Primitive::Bool),
                interface_arguments: vec![parameter.clone()],
                ..capability.clone()
            }],
        ),
    ] {
        let mut definition = generic();
        definition.requirements = requirements;
        definition.capabilities = capabilities;
        let mut package = Package {
            newtypes: vec![definition].into(),
            ..Default::default()
        };
        assert_eq!(
            nir::newtypes::validate(&package),
            Err("newtype contract has an undeclared captured parameter")
        );
        package.newtypes[0].type_parameters.push(id(3));
        assert!(nir::newtypes::validate(&package).is_ok());
    }
}

#[test]
fn newtype_contract_capture_validation_checks_sorts_and_budget() {
    use nir::program::TypePredicate;
    let mut definition = generic();
    definition.requirements = vec![TypePredicate::Equal(
        Term::Rigid {
            declaration: id(2),
            sort: Sort::ComptimeValue,
        },
        Term::Bool(true),
    )];
    let mut package = Package {
        newtypes: vec![definition].into(),
        ..Default::default()
    };
    assert_eq!(
        nir::newtypes::validate(&package),
        Err("newtype contract has an undeclared captured parameter")
    );
    package.newtypes[0].requirements =
        vec![TypePredicate::And(vec![TypePredicate::Bool(true); 100_001])];
    assert_eq!(
        nir::newtypes::validate(&package),
        Err("newtype metadata validation budget exhausted")
    );
    package.newtypes[0].requirements = vec![TypePredicate::Bool(true)];
    assert!(nir::newtypes::validate(&package).is_ok());
}

#[test]
fn value_parameter_representation_preserves_sort_and_opaque_identity() {
    let mut definition = generic();
    definition.parameter_types = vec![Term::Primitive(nir::Primitive::Bool)];
    definition.representation = Term::NormalForm {
        sort: Sort::Type,
        head: id(90),
        arguments: vec![Term::Rigid {
            declaration: id(2),
            sort: Sort::ComptimeValue,
        }],
    };
    let yes = definition
        .instantiate_representation(&[Term::Bool(true)])
        .unwrap();
    let no = definition
        .instantiate_representation(&[Term::Bool(false)])
        .unwrap();
    assert_ne!(yes, no);
    assert_eq!(
        yes,
        Term::NormalForm {
            sort: Sort::Type,
            head: id(90),
            arguments: vec![Term::Bool(true)]
        }
    );
    assert!(
        definition
            .instantiate_representation(&[Term::Primitive(nir::Primitive::Bool)])
            .is_err()
    );
    let package = nir::program::Package {
        newtypes: vec![definition.clone()].into(),
        ..Default::default()
    };
    nir::newtypes::validate(&package).unwrap();
    assert!(definition.to_string().contains("(parameter-types"));
    let mut fuel = 0;
    assert!(
        definition
            .representation_budgeted(&[Term::Bool(true)], &[], &mut fuel)
            .is_err()
    );
    let mut fuel = 1000;
    assert_eq!(
        definition
            .representation_budgeted(&[Term::Bool(true)], &[], &mut fuel)
            .unwrap(),
        yes
    );
}

#[test]
fn newtype_value_domains_form_an_ordered_telescope() {
    let mut definition = generic();
    definition.type_parameters.push(id(3));
    definition.parameter_types = vec![
        Term::Primitive(nir::Primitive::Type),
        Term::Rigid {
            declaration: id(2),
            sort: Sort::Type,
        },
    ];
    let parameters = definition.parameter_binders().unwrap();
    assert_eq!(parameters[0].sort, Sort::Type);
    assert_eq!(parameters[1].sort, Sort::ComptimeValue);
    let mut package = nir::program::Package {
        newtypes: vec![definition.clone()].into(),
        ..Default::default()
    };
    nir::newtypes::validate(&package).unwrap();
    assert_eq!(
        definition
            .instantiate_representation(&[Term::Primitive(nir::Primitive::Bool), Term::Bool(true)])
            .unwrap(),
        Term::Primitive(nir::Primitive::Bool)
    );
    package.newtypes[0].parameter_types[0] = Term::Rigid {
        declaration: id(3),
        sort: Sort::Type,
    };
    assert!(nir::newtypes::validate(&package).is_err());
    package.newtypes[0] = definition;
    package.newtypes[0].parameter_types.pop();
    assert!(nir::newtypes::validate(&package).is_err());
}

#[test]
fn value_indexed_wrappers_convert_only_along_their_own_edge() {
    let boolean = Term::Primitive(nir::Primitive::Bool);
    let mut definition = generic();
    definition.parameter_types = vec![boolean.clone()];
    definition.representation = boolean.clone();
    let yes = Term::Nominal {
        declaration: definition.declaration,
        arguments: vec![Term::Bool(true)],
    };
    let no = Term::Nominal {
        declaration: definition.declaration,
        arguments: vec![Term::Bool(false)],
    };
    assert!(
        definition
            .validate_completed_arguments(&[Term::Bool(true)], &mut 1000)
            .is_ok()
    );
    assert!(
        definition
            .validate_completed_arguments(&[Term::Primitive(nir::Primitive::Bool)], &mut 1000)
            .is_err()
    );
    assert!(
        definition
            .validate_completed_arguments(
                &[Term::Integer(comptime_runtime::Integer::from_u128(1))],
                &mut 1000
            )
            .is_err()
    );
    let definitions = [definition];
    assert!(
        nir::newtypes::conversion(&definitions, &boolean, &yes, &[], &mut 1000)
            .unwrap()
            .is_some()
    );
    assert!(
        nir::newtypes::conversion(&definitions, &yes, &boolean, &[], &mut 1000)
            .unwrap()
            .is_some()
    );
    assert!(
        nir::newtypes::conversion(&definitions, &yes, &no, &[], &mut 1000)
            .unwrap()
            .is_none()
    );
}

#[test]
fn captured_domains_precede_own_domains_without_reordering_identity() {
    let mut definition = generic();
    definition.type_parameters = vec![id(3), id(2)];
    definition.capture_count = 1;
    definition.parameter_types = vec![
        Term::Rigid {
            declaration: id(2),
            sort: Sort::Type,
        },
        Term::Primitive(Primitive::Type),
    ];
    let mut package = Package {
        newtypes: vec![definition.clone()].into(),
        ..Default::default()
    };
    nir::newtypes::validate(&package).unwrap();
    let arguments = [Term::Bool(true), Term::Primitive(Primitive::Bool)];
    definition
        .validate_completed_arguments(&arguments, &mut 1000)
        .unwrap();
    assert_eq!(
        definition.instantiate_representation(&arguments).unwrap(),
        Term::Primitive(Primitive::Bool)
    );
    assert!(
        definition
            .validate_completed_arguments(&arguments, &mut 0)
            .is_err()
    );
    assert!(
        definition
            .validate_completed_arguments(
                &[Term::Bool(true), Term::Primitive(Primitive::Char)],
                &mut 1000
            )
            .is_err()
    );
    assert!(definition.to_string().contains("(captures 1)"));
    package.newtypes[0].capture_count = 0;
    assert!(nir::newtypes::validate(&package).is_err());
    package.newtypes[0].capture_count = 3;
    assert!(package.newtypes[0].parameter_binders().is_err());
    assert!(
        package.newtypes[0]
            .validate_completed_arguments(&arguments, &mut 1000)
            .is_err()
    );
    assert!(nir::newtypes::validate(&package).is_err());
}

#[test]
fn capture_reordering_reports_budget_without_requiring_zero_balance() {
    let mut definition = generic();
    definition.type_parameters.push(id(3));
    definition.capture_count = 1;
    let arguments = [
        Term::Primitive(Primitive::Bool),
        Term::Primitive(Primitive::Char),
    ];
    let mut fuel = 1;
    assert_eq!(
        definition.validate_completed_arguments(&arguments, &mut fuel),
        Err(nir::NominalAdmissionError::Budget)
    );
    assert_eq!(fuel, 1);
    definition
        .validate_completed_arguments(&arguments, &mut 1000)
        .unwrap();
}

#[test]
fn captured_nominal_payload_domains_use_layout_evidence() {
    let mut definition = generic();
    definition.type_parameters = vec![id(3), id(2)];
    definition.capture_count = 1;
    definition.parameter_types = vec![
        Term::Rigid {
            declaration: id(2),
            sort: Sort::Type,
        },
        Term::Primitive(Primitive::Type),
    ];
    let ty = Term::Nominal {
        declaration: id(77),
        arguments: vec![],
    };
    let value = Term::NominalValue {
        ty: Box::new(ty.clone()),
        variant: None,
        fields: vec![Term::Bool(true)],
    };
    let args = [value, ty.clone()];
    let check = |args: &[Term], budget| {
        definition.validate_completed_arguments_with_layouts(
            args,
            &mut { budget },
            |actual, variant, fuel| {
                *fuel = fuel
                    .checked_sub(1)
                    .ok_or(nir::NominalAdmissionError::Budget)?;
                if actual != &ty || variant.is_some() {
                    return Err("unknown nominal layout".into());
                }
                Ok(vec![Term::Primitive(Primitive::Bool)])
            },
        )
    };
    assert!(check(&args, 1000).is_ok());
    assert!(
        definition
            .validate_completed_arguments(&args, &mut 1000)
            .is_err()
    );
    assert!(check(&[args[1].clone(), args[0].clone()], 1000).is_err());
    let mut bad = args.clone();
    if let Term::NominalValue { fields, .. } = &mut bad[0] {
        fields[0] = Term::Char('x');
    }
    assert!(check(&bad, 1000).is_err());
    let mut completed = false;
    for fuel in 0..1000 {
        match check(&args, fuel) {
            Ok(()) => {
                completed = true;
                break;
            }
            Err(nir::NominalAdmissionError::Budget) => {}
            Err(error) => panic!("{fuel}: {error}"),
        }
    }
    assert!(completed);
}

#[test]
fn captured_value_admission_requires_independent_evidence_after_domain_substitution() {
    let definition = Newtype {
        declaration: id(30),
        name: "Captured".into(),
        type_parameters: vec![id(31), id(32)],
        parameter_types: vec![
            Term::Rigid {
                declaration: id(32),
                sort: Sort::Type,
            },
            Term::Primitive(Primitive::Type),
        ],
        capture_count: 1,
        requirements: vec![],
        capabilities: vec![],
        representation: Term::Primitive(Primitive::Bool),
    };
    let value = Term::Rigid {
        declaration: id(40),
        sort: Sort::ComptimeValue,
    };
    let arguments = vec![value.clone(), Term::Primitive(Primitive::Bool)];
    let check = |args: &[Term], fuel: &mut usize| {
        definition.validate_completed_arguments_with_evidence(
            args,
            fuel,
            |_, _, _| Err("no aggregate layout".into()),
            |input, domain, _| input == &value && domain == &Term::Primitive(Primitive::Bool),
        )
    };
    assert!(check(&arguments, &mut 10000).is_ok());
    assert!(
        definition
            .validate_completed_arguments(&arguments, &mut 10000)
            .is_err()
    );
    assert!(
        check(
            &[value.clone(), Term::Primitive(Primitive::Char)],
            &mut 10000
        )
        .is_err()
    );
    assert!(check(&arguments, &mut 0).is_err());
    assert!(check(&arguments, &mut 10000).is_ok());
}

#[test]
fn indexed_conversion_queries_only_endpoints_and_checks_resolver_identity() {
    use nir::newtypes::{ConversionError, conversion, conversion_with};
    let definition = generic();
    let boolean = Term::Primitive(Primitive::Bool);
    let inner = Term::Nominal {
        declaration: id(1),
        arguments: vec![boolean.clone()],
    };
    let outer = Term::Nominal {
        declaration: id(1),
        arguments: vec![inner.clone()],
    };
    let other = Term::Nominal {
        declaration: id(3),
        arguments: vec![],
    };
    for (source, target) in [
        (&boolean, &inner),
        (&inner, &boolean),
        (&inner, &outer),
        (&outer, &inner),
        (&inner, &inner),
        (&inner, &other),
        (&outer, &boolean),
    ] {
        let mut visited = vec![];
        let actual = conversion_with(source, target, &[], &mut 100_000, |declaration, _| {
            visited.push(declaration);
            Ok((declaration == id(1)).then_some(&definition))
        })
        .unwrap();
        assert_eq!(
            actual,
            conversion(
                std::slice::from_ref(&definition),
                source,
                target,
                &[],
                &mut 100_000
            )
            .unwrap()
        );
        assert!(visited.len() <= 2);
        for declaration in visited {
            assert!([source, target].iter().any(
                |ty| matches!(ty, Term::Nominal {declaration:actual, ..} if *actual == declaration)
            ));
        }
    }
    let mut wrong = definition.clone();
    wrong.declaration = id(99);
    assert!(matches!(
        conversion_with(&boolean, &inner, &[], &mut 100_000, |_, _| Ok(Some(&wrong))),
        Err(ConversionError::DuplicateIdentity(_))
    ));
    assert_eq!(
        conversion_with(&boolean, &inner, &[], &mut 100_000, |_, _| Err(
            ConversionError::Budget
        )),
        Err(ConversionError::Budget)
    );
    assert!(matches!(
        conversion(
            &[definition.clone(), definition],
            &boolean,
            &inner,
            &[],
            &mut 100_000
        ),
        Err(ConversionError::DuplicateIdentity(_))
    ));
}
