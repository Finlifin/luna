use nir::{DeclarationId, Parameter, Primitive as P, RuntimeId, Sort, Term};
use type_resolution::{
    calls::{Argument, Scheme},
    ptc::Budget,
};
fn generic(index: usize) -> Term {
    Term::Bound {
        depth: 1,
        index,
        sort: Sort::Type,
    }
}
fn scheme(parameters: Vec<Term>, result: Term, types: usize) -> Scheme {
    Scheme {
        parameter_sorts: vec![],
        type_parameters: types,
        signature: Term::Function {
            parameters: parameters
                .into_iter()
                .map(|ty| Parameter {
                    sort: Sort::Runtime,
                    ty,
                })
                .collect(),
            result: Box::new(result),
        },
    }
}

#[test]
fn ordinary_list_tuple_contexts_preserve_domains_and_partial_field_inference() {
    use type_resolution::{calls::InputContext as C, ptc::Context};
    let head = DeclarationId {
        package: 92,
        local: 1,
    };
    let list_head = DeclarationId {
        package: 92,
        local: 2,
    };
    let domain = Term::NormalForm {
        head: list_head,
        sort: Sort::Type,
        arguments: vec![primitive(P::Type)],
    };
    let tuple = |fields| Term::NormalForm {
        head,
        sort: Sort::Type,
        arguments: vec![Term::NominalValue {
            ty: Box::new(domain.clone()),
            variant: None,
            fields,
        }],
    };
    let mut world = Context::default();
    world.admit_tuple_head(head);
    world.admit_list_inference_head(list_head);
    let consumer = scheme(
        vec![tuple(vec![generic(0), primitive(P::U8)])],
        generic(0),
        1,
    );
    let pending = consumer
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    let shape = pending.parameter_input_context(0).unwrap();
    assert!(
        matches!(&shape, C::NormalTuple { head: actual, list_domain: Some(ty), fields }
        if *actual == head && *ty == domain && matches!(fields.as_slice(), [C::Unknown, C::Known(t)] if *t == primitive(P::U8)))
    );
    assert!(pending.finish().is_err());

    let producer = scheme(vec![generic(0)], generic(0), 1);
    let completed = tuple(vec![primitive(P::Bool), primitive(P::U8)]);
    let mut candidate = producer
        .infer_partial_types_in_context(&[Some(completed.clone())], None, &world, Budget::default())
        .unwrap();
    assert!(
        candidate
            .constrain_result_context(
                &shape,
                Budget {
                    steps: 1,
                    ..Budget::default()
                }
            )
            .is_err()
    );
    candidate
        .constrain_result_context(&shape, Budget::default())
        .unwrap();
    // A source-syntax context can also borrow the settled input's exact domain.
    candidate
        .constrain_result_context(
            &C::NormalTuple {
                head,
                fields: vec![C::Unknown, C::Known(primitive(P::U8))],
                list_domain: None,
            },
            Budget::default(),
        )
        .unwrap();
    assert_eq!(candidate.finish().unwrap().result, completed);

    let mut candidate = consumer
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    candidate
        .constrain_parameter_context(
            0,
            &C::NormalTuple {
                head,
                list_domain: Some(domain),
                fields: vec![C::Known(primitive(P::Bool)), C::Known(primitive(P::U8))],
            },
            Budget::default(),
        )
        .unwrap();
    let instance = candidate.finish().unwrap();
    assert_eq!(instance.type_arguments, vec![primitive(P::Bool)]);
    assert_eq!(instance.result, primitive(P::Bool));
}

#[test]
fn ordinary_tuple_contexts_require_list_authority_and_do_not_erase_domain_mismatches() {
    use type_resolution::{calls::InputContext as C, ptc::Context};
    let head = DeclarationId {
        package: 93,
        local: 1,
    };
    let list_head = DeclarationId {
        package: 93,
        local: 2,
    };
    let other_head = DeclarationId {
        package: 93,
        local: 3,
    };
    let domain = |head, element| Term::NormalForm {
        head,
        sort: Sort::Type,
        arguments: vec![element],
    };
    let tuple = |ty, fields| Term::NormalForm {
        head,
        sort: Sort::Type,
        arguments: vec![Term::NominalValue {
            ty: Box::new(ty),
            variant: None,
            fields,
        }],
    };
    let mut world = Context::default();
    world.admit_tuple_head(head);
    let ty = domain(list_head, primitive(P::Type));
    let consumer = scheme(vec![tuple(ty.clone(), vec![generic(0)])], generic(0), 1);
    let pending = consumer
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    assert!(matches!(
        pending.parameter_input_context(0).unwrap(),
        C::Unknown
    ));
    world.admit_list_inference_head(list_head);
    world.admit_list_inference_head(other_head);
    let producer = scheme(vec![generic(0)], generic(0), 1);
    let complete = tuple(ty.clone(), vec![primitive(P::Bool)]);
    let mut candidate = producer
        .infer_partial_types_in_context(&[Some(complete.clone())], None, &world, Budget::default())
        .unwrap();
    for wrong in [
        domain(other_head, primitive(P::Type)),
        domain(list_head, primitive(P::Bool)),
    ] {
        let mut trial = producer
            .infer_partial_types_in_context(
                &[Some(complete.clone())],
                None,
                &world,
                Budget::default(),
            )
            .unwrap();
        assert!(
            trial
                .constrain_result_context(
                    &C::NormalTuple {
                        head,
                        list_domain: Some(wrong),
                        fields: vec![C::Unknown],
                    },
                    Budget::default()
                )
                .and_then(|_| trial.finish())
                .is_err()
        );
    }
    candidate
        .constrain_result_context(
            &C::NormalTuple {
                head,
                list_domain: Some(ty),
                fields: vec![C::Known(primitive(P::Bool))],
            },
            Budget::default(),
        )
        .unwrap();
    assert_eq!(candidate.finish().unwrap().result, complete);
}

#[test]
fn immutable_aggregate_inputs_propose_fields_but_keep_the_whole_identity_obligation() {
    use type_resolution::ptc::Context;
    let marker = DeclarationId {
        package: 94,
        local: 1,
    };
    let description = Term::Nominal {
        declaration: DeclarationId {
            package: 94,
            local: 2,
        },
        arguments: vec![],
    };
    let applied = |input| Term::NormalForm {
        head: marker,
        sort: Sort::Type,
        arguments: vec![input],
    };
    let mut world = Context::default();
    world.admit_congruence(marker);
    for kind in 0..3 {
        let payload = |ty, flag| match kind {
            0 => Term::NominalValue {
                ty: Box::new(description.clone()),
                variant: None,
                fields: vec![ty, Term::Bool(flag)],
            },
            1 => Term::TupleValue(vec![ty, Term::Bool(flag)]),
            _ => Term::RecordValue(vec![
                ("kind".into(), ty),
                ("enabled".into(), Term::Bool(flag)),
            ]),
        };
        let consumer = scheme(vec![applied(payload(generic(0), true))], generic(0), 1);
        let complete = applied(payload(primitive(P::Bool), true));
        let instance = consumer
            .infer_partial_types_in_context(&[Some(complete)], None, &world, Budget::default())
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(instance.type_arguments, vec![primitive(P::Bool)]);
        assert_eq!(instance.result, primitive(P::Bool));
        // Inferring the Type field cannot discard a different value field.
        assert!(
            consumer
                .infer_partial_types_in_context(
                    &[Some(applied(payload(primitive(P::Bool), false)))],
                    None,
                    &world,
                    Budget::default(),
                )
                .and_then(|candidate| candidate.finish())
                .is_err()
        );
    }
}
fn argument(ty: Term, index: u32) -> Argument {
    Argument {
        ty,
        value: Term::Runtime(RuntimeId {
            instance: 42,
            local: index,
        }),
    }
}
fn primitive(p: P) -> Term {
    Term::Primitive(p)
}

#[test]
fn scoped_inference_keeps_caller_bindings_and_rejects_escape() {
    let caller = vec![Parameter {
        sort: Sort::Type,
        ty: primitive(P::Type),
    }];
    let local = Term::Bound {
        depth: 0,
        index: 0,
        sort: Sort::Type,
    };
    let identity = scheme(vec![generic(0)], generic(0), 1);
    let context = type_resolution::ptc::Context::default();
    let candidate = identity
        .infer_scoped_types(
            &[Some(local.clone())],
            Some(&local),
            &context,
            Budget::default(),
            &caller,
        )
        .unwrap();
    assert!(
        candidate
            .engine()
            .to_string()
            .contains("(scope (parameter type ")
    );
    let instance = candidate.finish().unwrap();
    assert_eq!(instance.type_arguments, vec![local.clone()]);
    assert_eq!(instance.result, local.clone());
    assert!(instance.signature.check_scope(&[vec![Sort::Type]]).is_ok());
    assert!(instance.signature.check_scope(&[]).is_err());
    assert!(
        identity
            .infer_types(&[local.clone()], None, Budget::default())
            .is_err()
    );
    let outside = Term::Bound {
        depth: 1,
        index: 0,
        sort: Sort::Type,
    };
    assert!(
        identity
            .infer_scoped_types(&[Some(outside)], None, &context, Budget::default(), &caller)
            .is_err()
    );
    let wrong_sort = Term::Bound {
        depth: 0,
        index: 0,
        sort: Sort::Runtime,
    };
    assert!(
        identity
            .infer_scoped_types(
                &[Some(wrong_sort)],
                None,
                &context,
                Budget::default(),
                &caller
            )
            .is_err()
    );
    assert!(
        identity
            .infer_scoped_types(
                &[Some(local.clone())],
                Some(&primitive(P::Bool)),
                &context,
                Budget::default(),
                &caller
            )
            .and_then(|candidate| candidate.finish())
            .is_err()
    );
    assert_eq!(
        identity
            .infer_scoped_types(
                &[Some(local.clone())],
                None,
                &context,
                Budget::default(),
                &caller
            )
            .unwrap()
            .finish()
            .unwrap()
            .result,
        local
    );
}

#[test]
fn scoped_inference_distinguishes_callback_local_and_enclosing_bindings() {
    let caller = vec![Parameter {
        sort: Sort::Type,
        ty: primitive(P::Type),
    }];
    let context = type_resolution::ptc::Context::default();
    let callback = |result| Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Type,
            ty: primitive(P::Type),
        }],
        result: Box::new(result),
    };
    let generic_callback = callback(Term::Bound {
        depth: 2,
        index: 0,
        sort: Sort::Type,
    });
    let s = scheme(vec![generic_callback], generic(0), 1);
    let caller_callback = callback(Term::Bound {
        depth: 1,
        index: 0,
        sort: Sort::Type,
    });
    let instance = s
        .infer_scoped_types(
            &[Some(caller_callback)],
            None,
            &context,
            Budget::default(),
            &caller,
        )
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(
        instance.type_arguments,
        vec![Term::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type
        }]
    );
    let own_callback = callback(Term::Bound {
        depth: 0,
        index: 0,
        sort: Sort::Type,
    });
    assert!(
        s.infer_scoped_types(
            &[Some(own_callback)],
            None,
            &context,
            Budget::default(),
            &caller
        )
        .and_then(|candidate| candidate.finish())
        .is_err()
    );
    let ordinary_callback = Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: Term::Bound {
                depth: 1,
                index: 0,
                sort: Sort::Type,
            },
        }],
        result: Box::new(Term::Bound {
            depth: 1,
            index: 0,
            sort: Sort::Type,
        }),
    };
    let identity = scheme(vec![generic(0)], generic(0), 1);
    let candidate = identity
        .infer_scoped_types(
            &[Some(ordinary_callback)],
            None,
            &context,
            Budget::default(),
            &caller,
        )
        .unwrap();
    let view = candidate.parameter_callable_context(0).unwrap().unwrap();
    assert_eq!(
        view.parameters,
        vec![Some(Term::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type
        })]
    );
    assert_eq!(
        view.result,
        Some(Term::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type
        })
    );
}

#[test]
fn generic_identity_infers_type_and_result_without_mutating_scheme() {
    let scheme = scheme(vec![generic(0)], generic(0), 1);
    let original = scheme.signature.clone();
    for p in [P::Bool, P::U32] {
        let call = scheme
            .infer(
                &[argument(primitive(p), 0)],
                &[None],
                None,
                Budget::default(),
            )
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(call.type_arguments, vec![primitive(p)]);
        assert_eq!(call.result, primitive(p));
        assert!(
            call.to_string()
                .starts_with("(call-instance (type-arguments")
        );
    }
    assert_eq!(scheme.signature, original);
}

#[test]
fn whole_call_inference_accepts_later_information_for_earlier_opaque_contract() {
    let head = DeclarationId {
        package: 5,
        local: 1,
    };
    let opaque = |ty| Term::NormalForm {
        head,
        sort: Sort::Type,
        arguments: vec![ty],
    };
    let scheme = scheme(vec![opaque(generic(0)), generic(0)], generic(0), 1);
    let args = [
        argument(opaque(primitive(P::Bool)), 0),
        argument(primitive(P::Bool), 1),
    ];
    let call = scheme
        .infer(&args, &[None], None, Budget::default())
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(call.type_arguments, vec![primitive(P::Bool)]);
    assert_eq!(call.result, primitive(P::Bool));
}

#[test]
fn expected_result_can_determine_an_otherwise_unused_parameter() {
    let scheme = scheme(vec![], generic(0), 1);
    assert!(
        scheme
            .infer(&[], &[None], None, Budget::default())
            .unwrap()
            .finish()
            .is_err()
    );
    let call = scheme
        .infer(&[], &[None], Some(&primitive(P::Char)), Budget::default())
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(call.result, primitive(P::Char));
}

#[test]
fn conflicting_arguments_or_explicit_type_never_publish_an_instance() {
    let scheme = scheme(vec![generic(0), generic(0)], generic(0), 1);
    let bad = [
        argument(primitive(P::Bool), 0),
        argument(primitive(P::Char), 1),
    ];
    assert!(
        scheme
            .infer(&bad, &[None], None, Budget::default())
            .unwrap()
            .finish()
            .is_err()
    );
    let good = [
        argument(primitive(P::Bool), 0),
        argument(primitive(P::Bool), 1),
    ];
    assert!(
        scheme
            .infer(&good, &[Some(primitive(P::Char))], None, Budget::default())
            .unwrap()
            .finish()
            .is_err()
    );
    assert!(
        scheme
            .infer(&good, &[None], None, Budget::default())
            .unwrap()
            .finish()
            .is_ok()
    );
}

#[test]
fn dependent_contract_and_result_retain_runtime_object_identity() {
    let head = DeclarationId {
        package: 7,
        local: 1,
    };
    let dep = |object| Term::NormalForm {
        head,
        sort: Sort::Type,
        arguments: vec![object],
    };
    let bound = Term::Bound {
        depth: 0,
        index: 0,
        sort: Sort::Runtime,
    };
    let scheme = scheme(vec![primitive(P::Bool), dep(bound.clone())], dep(bound), 0);
    let first = argument(primitive(P::Bool), 0);
    let second = argument(dep(first.value.clone()), 1);
    let call = scheme
        .infer(&[first, second], &[], None, Budget::default())
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(
        call.result,
        dep(Term::Runtime(RuntimeId {
            instance: 42,
            local: 0
        }))
    );
    let wrong = argument(
        dep(Term::Runtime(RuntimeId {
            instance: 43,
            local: 0,
        })),
        1,
    );
    assert!(
        scheme
            .infer(
                &[argument(primitive(P::Bool), 0), wrong],
                &[],
                None,
                Budget::default()
            )
            .unwrap()
            .finish()
            .is_err()
    );
}

#[test]
fn forward_dependencies_and_wrong_argument_domains_are_rejected() {
    let bad = scheme(
        vec![
            Term::NormalForm {
                head: DeclarationId {
                    package: 1,
                    local: 0,
                },
                sort: Sort::Type,
                arguments: vec![Term::Bound {
                    depth: 0,
                    index: 1,
                    sort: Sort::Runtime,
                }],
            },
            primitive(P::Bool),
        ],
        primitive(P::Void),
        0,
    );
    assert!(
        bad.infer(
            &[
                argument(primitive(P::Bool), 0),
                argument(primitive(P::Bool), 1)
            ],
            &[],
            None,
            Budget::default()
        )
        .is_err()
    );
    let good = scheme(vec![primitive(P::Bool)], primitive(P::Bool), 0);
    assert!(good.infer(&[], &[], None, Budget::default()).is_err());
    assert!(
        good.infer(
            &[Argument {
                ty: primitive(P::Bool),
                value: Term::Bool(true)
            }],
            &[],
            None,
            Budget::default()
        )
        .is_err()
    );
}

#[test]
fn type_only_inference_rejects_runtime_dependent_signatures() {
    let independent = scheme(vec![generic(0)], generic(0), 1);
    let instance = independent
        .infer_types(&[primitive(P::Bool)], None, Budget::default())
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(instance.type_arguments, vec![primitive(P::Bool)]);
    let dependent = scheme(
        vec![primitive(P::Bool)],
        Term::NormalForm {
            head: DeclarationId {
                package: 0,
                local: 88,
            },
            sort: Sort::Type,
            arguments: vec![Term::Bound {
                depth: 0,
                index: 0,
                sort: Sort::Runtime,
            }],
        },
        0,
    );
    assert!(
        dependent
            .infer_types(&[primitive(P::Bool)], None, Budget::default())
            .is_err()
    );
}

#[test]
fn partial_context_does_not_require_unrelated_parameters_to_be_solved() {
    let callback = Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: Term::Bound {
                depth: 2,
                index: 0,
                sort: Sort::Type,
            },
        }],
        result: Box::new(Term::Bound {
            depth: 2,
            index: 0,
            sort: Sort::Type,
        }),
    };
    let scheme = scheme(vec![generic(0), callback, generic(1)], generic(1), 2);
    let candidate = scheme
        .infer_partial_types(
            &[Some(primitive(P::Bool)), None, None],
            None,
            Budget::default(),
        )
        .unwrap();
    assert_eq!(
        candidate.parameter_type(0).unwrap(),
        Some(primitive(P::Bool))
    );
    assert_eq!(
        candidate.parameter_type(1).unwrap(),
        Some(Term::Function {
            parameters: vec![Parameter {
                sort: Sort::Runtime,
                ty: primitive(P::Bool)
            }],
            result: Box::new(primitive(P::Bool))
        })
    );
    assert_eq!(candidate.parameter_type(2).unwrap(), None);
    assert!(candidate.finish().is_err());
}

#[test]
fn structural_result_contexts_keep_holes_private_and_recover_from_failure() {
    use type_resolution::calls::InputContext as C;
    let scheme = scheme(vec![generic(0)], generic(0), 1);
    let context = C::Tuple(vec![C::Known(primitive(P::U8)), C::Unknown]);
    let mut candidate = scheme
        .infer_partial_types(&[None], None, Budget::default())
        .unwrap();
    assert!(
        candidate
            .constrain_result_context(
                &context,
                Budget {
                    steps: 1,
                    ..Budget::default()
                }
            )
            .is_err()
    );
    assert_eq!(candidate.parameter_type(0).unwrap(), None);
    candidate
        .constrain_result_context(&context, Budget::default())
        .unwrap();
    let C::Tuple(fields) = candidate.parameter_input_context(0).unwrap() else {
        panic!("tuple context")
    };
    assert!(matches!(&fields[0], C::Known(ty) if *ty == primitive(P::U8)));
    assert!(matches!(&fields[1], C::Unknown));
    assert!(candidate.finish().is_err());

    for (first, accepted) in [(P::U8, true), (P::Bool, false)] {
        let actual = Term::Tuple(vec![primitive(first), primitive(P::Char)]);
        let mut candidate = scheme
            .infer_types(&[actual.clone()], None, Budget::default())
            .unwrap();
        let result = candidate
            .constrain_result_context(&context, Budget::default())
            .and_then(|_| candidate.finish());
        if accepted {
            let instance = result.unwrap();
            assert_eq!(instance.result, actual);
            assert_eq!(instance.type_arguments, vec![actual]);
        } else {
            assert!(result.is_err());
        }
    }
    let mut candidate = scheme
        .infer_partial_types(&[None], None, Budget::default())
        .unwrap();
    let invalid = C::Known(Term::Bound {
        depth: 0,
        index: 0,
        sort: Sort::Type,
    });
    assert!(
        candidate
            .constrain_result_context(&invalid, Budget::default())
            .is_err()
    );
    // Invalid caller-relative data never changes the existing candidate.
    candidate
        .constrain_result_context(&C::Known(primitive(P::Bool)), Budget::default())
        .unwrap();
    assert_eq!(candidate.finish().unwrap().result, primitive(P::Bool));
}

#[test]
fn record_callback_context_preserves_names_and_binder_frames() {
    use type_resolution::calls::InputContext as C;
    let callback = Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: primitive(P::U8),
        }],
        result: Box::new(Term::Bound {
            depth: 2,
            index: 0,
            sort: Sort::Type,
        }),
    };
    let scheme = scheme(
        vec![Term::Record(vec![
            ("callback".into(), callback),
            ("value".into(), primitive(P::U8)),
        ])],
        generic(0),
        1,
    );
    let candidate = scheme
        .infer_partial_types(&[None], None, Budget::default())
        .unwrap();
    let C::Record(fields) = candidate.parameter_input_context(0).unwrap() else {
        panic!("tuple")
    };
    assert_eq!(
        fields
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        vec!["callback", "value"]
    );
    assert!(matches!(&fields[1].1, C::Known(ty) if *ty == primitive(P::U8)));
    let C::Callable(callback) = &fields[0].1 else {
        panic!("callback")
    };
    assert_eq!(callback.parameters, vec![Some(primitive(P::U8))]);
    assert_eq!(callback.result, None);
    assert!(!callback.comptime);
    assert_eq!(callback.environment, None);
    assert!(candidate.finish().is_err());
}

#[test]
fn tuple_callback_context_preserves_its_own_binder_frame() {
    use type_resolution::calls::InputContext as C;
    let callback = Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: primitive(P::U8),
        }],
        result: Box::new(Term::Bound {
            depth: 2,
            index: 0,
            sort: Sort::Type,
        }),
    };
    let scheme = scheme(
        vec![Term::Tuple(vec![callback, primitive(P::U8)])],
        generic(0),
        1,
    );
    let candidate = scheme
        .infer_partial_types(&[None], None, Budget::default())
        .unwrap();
    let C::Tuple(fields) = candidate.parameter_input_context(0).unwrap() else {
        panic!("tuple")
    };
    let C::Callable(callback) = &fields[0] else {
        panic!("callback")
    };
    assert_eq!(callback.parameters, vec![Some(primitive(P::U8))]);
    assert_eq!(callback.result, None);
    assert!(!callback.comptime);
    assert_eq!(callback.environment, None);
    assert!(candidate.finish().is_err());
}

#[test]
fn tuple_context_keeps_unknown_components_private() {
    use type_resolution::calls::InputContext as C;
    let scheme = scheme(
        vec![Term::Tuple(vec![
            generic(0),
            Term::Tuple(vec![primitive(P::U8), generic(1)]),
        ])],
        primitive(P::Bool),
        2,
    );
    let candidate = scheme
        .infer_partial_types(&[None], None, Budget::default())
        .unwrap();
    assert_eq!(candidate.parameter_type(0).unwrap(), None);
    let C::Tuple(fields) = candidate.parameter_input_context(0).unwrap() else {
        panic!("tuple context")
    };
    assert!(matches!(fields[0], C::Unknown));
    let C::Tuple(nested) = &fields[1] else {
        panic!("nested context")
    };
    assert!(matches!(&nested[0],C::Known(ty) if *ty==primitive(P::U8)));
    assert!(matches!(nested[1], C::Unknown));
    assert!(candidate.finish().is_err());
}

#[test]
fn callback_context_freezes_inputs_independently_of_its_result() {
    let nested = |index| Term::Bound {
        depth: 2,
        index,
        sort: Sort::Type,
    };
    let callback = Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: nested(0),
        }],
        result: Box::new(nested(1)),
    };
    let scheme = scheme(vec![generic(0), callback], generic(1), 2);
    let candidate = scheme
        .infer_partial_types(&[Some(primitive(P::Bool)), None], None, Budget::default())
        .unwrap();
    assert_eq!(candidate.parameter_type(1).unwrap(), None);
    let context = candidate.parameter_callable_context(1).unwrap().unwrap();
    assert_eq!(context.parameters, [Some(primitive(P::Bool))]);
    assert_eq!(context.result, None);
    assert!(candidate.finish().is_err());
    let actual_callback = Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: primitive(P::Bool),
        }],
        result: Box::new(primitive(P::Char)),
    };
    let complete = scheme
        .infer_types(
            &[primitive(P::Bool), actual_callback],
            None,
            Budget::default(),
        )
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(
        complete.type_arguments,
        [primitive(P::Bool), primitive(P::Char)]
    );
}

#[test]
fn partial_result_shape_passes_through_a_generic_identity() {
    let scheme = scheme(vec![generic(0)], generic(0), 1);
    let context = type_resolution::calls::CallableContext {
        comptime: false,
        environment: None,
        open_environment: false,
        result_context: None,
        parameters: vec![Some(primitive(P::Bool))],
        result: None,
    };
    let candidate = scheme
        .infer_contextual_types(
            &[None],
            None,
            Some(&context),
            &type_resolution::ptc::Context::default(),
            Budget::default(),
        )
        .unwrap();
    assert_eq!(candidate.parameter_type(0).unwrap(), None);
    let parameter = candidate.parameter_callable_context(0).unwrap().unwrap();
    assert_eq!(parameter.parameters, context.parameters);
    assert_eq!(parameter.result, None);
    // Inspecting the input shape never authorizes an unresolved instance.
    assert!(candidate.finish().is_err());
    let callback = Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: primitive(P::Bool),
        }],
        result: Box::new(primitive(P::Char)),
    };
    let complete = scheme
        .infer_contextual_types(
            &[Some(callback.clone())],
            None,
            Some(&context),
            &type_resolution::ptc::Context::default(),
            Budget::default(),
        )
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(complete.result, callback);
}

#[test]
fn inspecting_candidate_context_cannot_export_a_conflicting_call() {
    let scheme = scheme(vec![generic(0)], generic(0), 1);
    let context = type_resolution::calls::CallableContext {
        comptime: false,
        environment: None,
        open_environment: false,
        result_context: None,
        parameters: vec![Some(primitive(P::Bool))],
        result: Some(primitive(P::Char)),
    };
    let callback = Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: primitive(P::Bool),
        }],
        result: Box::new(primitive(P::Bool)),
    };
    let candidate = scheme
        .infer_contextual_types(
            &[Some(callback.clone())],
            None,
            Some(&context),
            &type_resolution::ptc::Context::default(),
            Budget::default(),
        )
        .unwrap();
    assert_eq!(candidate.parameter_type(0).unwrap(), Some(callback));
    assert!(candidate.finish().is_err());
}

#[test]
fn pending_context_does_not_hide_an_independent_type_conflict() {
    let scheme = scheme(vec![generic(0), generic(0)], generic(1), 2);
    let partial = type_resolution::calls::CallableContext {
        comptime: false,
        environment: None,
        open_environment: false,
        result_context: None,
        parameters: vec![Some(primitive(P::Bool))],
        result: None,
    };
    let candidate = scheme
        .infer_contextual_types(
            &[Some(primitive(P::Bool)), Some(primitive(P::Char))],
            None,
            Some(&partial),
            &type_resolution::ptc::Context::default(),
            Budget::default(),
        )
        .unwrap();
    assert!(matches!(
        candidate.finish(),
        Err(type_resolution::calls::Error::UnsettledRequirement { .. })
    ));
}

#[test]
fn partial_comptime_closure_context_preserves_environment_and_phase() {
    let scheme = scheme(vec![generic(0)], generic(0), 1);
    let context = type_resolution::calls::CallableContext {
        comptime: true,
        open_environment: false,
        environment: Some(vec![Some(primitive(P::Bool)), None]),
        result_context: None,
        parameters: vec![Some(primitive(P::Bool))],
        result: None,
    };
    let candidate = scheme
        .infer_contextual_types(
            &[None],
            None,
            Some(&context),
            &type_resolution::ptc::Context::default(),
            Budget::default(),
        )
        .unwrap();
    let forwarded = candidate.parameter_callable_context(0).unwrap().unwrap();
    assert!(forwarded.comptime);
    assert_eq!(forwarded.environment, context.environment);
    assert_eq!(forwarded.parameters, context.parameters);
    assert_eq!(forwarded.result, None);
    assert!(candidate.finish().is_err());
    let signature = Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: primitive(P::Bool),
        }],
        result: Box::new(primitive(P::Char)),
    }
    .with_comptime_phase(true);
    let closure = Term::Closure {
        environment: vec![primitive(P::Bool), primitive(P::U32)],
        signature: Box::new(signature.clone()),
    };
    let complete = scheme
        .infer_contextual_types(
            &[Some(closure.clone())],
            None,
            Some(&context),
            &type_resolution::ptc::Context::default(),
            Budget::default(),
        )
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(complete.result, closure);
    // A matching plain signature still cannot discard the required environment.
    assert!(
        scheme
            .infer_contextual_types(
                &[Some(signature)],
                None,
                Some(&context),
                &type_resolution::ptc::Context::default(),
                Budget::default(),
            )
            .and_then(|c| c.finish())
            .is_err()
    );
}

#[test]
fn stable_type_views_resume_obligations_transactionally_and_remain_candidate_local() {
    let projection = |subject| Term::AssociatedType {
        origin: Box::new(nir::AssociatedTypeOrigin {
            interface: DeclarationId {
                package: 7,
                local: 1,
            },
            member: DeclarationId {
                package: 7,
                local: 2,
            },
        }),
        arguments: vec![],
        subject: Box::new(subject),
    };
    let scheme = scheme(
        vec![generic(0), projection(generic(0))],
        projection(generic(0)),
        1,
    );
    let actual = vec![Some(primitive(P::Bool)), Some(primitive(P::Bool))];
    let mut candidate = scheme
        .infer_partial_types(&actual, None, Budget::default())
        .unwrap();
    let before = projection(primitive(P::Bool));
    assert_eq!(candidate.parameter_type(1).unwrap(), Some(before.clone()));
    for failure in [
        nir::NominalAdmissionError::Budget,
        nir::NominalAdmissionError::Unresolved("pending dependent query".into()),
        nir::NominalAdmissionError::Invalid("failed dependent query".into()),
    ] {
        let mut queries = 0;
        let error = candidate
            .refine_type_views_metered(
                |ty, budget| {
                    budget.steps -= 1;
                    queries += 1;
                    if queries == 3 {
                        return Err(failure.clone());
                    }
                    Ok(if *ty == before {
                        primitive(P::Bool)
                    } else {
                        ty.clone()
                    })
                },
                Budget::default(),
            )
            .unwrap_err();
        assert!(
            matches!(error, type_resolution::calls::Error::TypeView(cause) if cause == failure)
        );
        assert_eq!(candidate.parameter_type(1).unwrap(), Some(before.clone()));
    }
    candidate
        .refine_type_views(
            |ty, _| {
                Ok(if *ty == before {
                    primitive(P::Bool)
                } else {
                    ty.clone()
                })
            },
            Budget::default(),
        )
        .unwrap();
    assert_eq!(
        candidate.parameter_type(1).unwrap(),
        Some(primitive(P::Bool))
    );
    let instance = candidate.finish().unwrap();
    assert_eq!(instance.type_arguments, vec![primitive(P::Bool)]);
    // The selected view does not rewrite the original declaration signature.
    assert_eq!(instance.result, before);
    assert!(
        scheme
            .infer_partial_types(&actual, None, Budget::default())
            .unwrap()
            .finish()
            .is_err()
    );
    let wrong = vec![Some(primitive(P::Bool)), Some(primitive(P::Char))];
    let mut candidate = scheme
        .infer_partial_types(&wrong, None, Budget::default())
        .unwrap();
    candidate
        .refine_type_views(
            |ty, _| {
                Ok(if *ty == before {
                    primitive(P::Bool)
                } else {
                    ty.clone()
                })
            },
            Budget::default(),
        )
        .unwrap();
    assert!(candidate.finish().is_err());
}

#[test]
fn metered_type_views_share_remaining_allowance_without_minting_work() {
    let scheme = scheme(
        vec![primitive(P::Bool), primitive(P::Bool)],
        primitive(P::Bool),
        0,
    );
    let mut candidate = scheme
        .infer_partial_types(&[None, None], None, Budget::default())
        .unwrap();
    let budget = Budget {
        steps: 100,
        ..Budget::default()
    };
    let mut available = Vec::new();
    let mut costs = [1, 35, 14].into_iter();
    candidate
        .refine_type_views_metered(
            |ty, budget| {
                available.push(budget.steps);
                budget.steps = budget
                    .steps
                    .checked_sub(costs.next().unwrap())
                    .ok_or("exhausted")?;
                Ok(ty.clone())
            },
            budget,
        )
        .unwrap();
    assert_eq!(available, [50, 49, 14]);
    assert!(
        candidate
            .refine_type_views_metered(
                |ty, budget| {
                    budget.steps += 1;
                    Ok(ty.clone())
                },
                budget
            )
            .is_err()
    );
    assert!(
        candidate
            .refine_type_views_metered(
                |ty, budget| {
                    budget.steps = budget.steps.checked_sub(51).ok_or("exhausted")?;
                    Ok(ty.clone())
                },
                budget
            )
            .is_err()
    );
    assert_eq!(
        candidate.parameter_type(0).unwrap(),
        Some(primitive(P::Bool))
    );
}

#[test]
fn bound_tuple_inference_proposes_fields_and_preserves_context_identity() {
    use nir::normal_forms::{Head, Kind, Parameter as Input, Role};
    use type_resolution::{calls::InputContext as C, ptc::Context};
    let head = DeclarationId {
        package: 55,
        local: 1,
    };
    let tuple = |fields| Term::NormalForm {
        head,
        sort: Sort::Type,
        arguments: vec![Term::NominalValue {
            ty: Box::new(Term::NormalForm {
                head: DeclarationId {
                    package: 55,
                    local: 3,
                },
                sort: Sort::Type,
                arguments: vec![primitive(P::Type)],
            }),
            variant: None,
            fields,
        }],
    };
    let mut package = nir::program::Package {
        normal_forms: vec![
            Head {
                collector: None,
                declaration: head,
                role: Role::Tuple,
                requirements: vec![],
                parameters: vec![Input {
                    declaration: DeclarationId {
                        package: 55,
                        local: 2,
                    },
                    binding: nir::program::LocalId { owner: 1, index: 0 },
                    kind: Kind::Value,
                    ty: Term::NormalForm {
                        head: DeclarationId {
                            package: 55,
                            local: 3,
                        },
                        sort: nir::Sort::Type,
                        arguments: vec![primitive(P::Type)],
                    },
                }],
            },
            Head {
                collector: None,
                declaration: DeclarationId {
                    package: 55,
                    local: 3,
                },
                role: nir::normal_forms::Role::TypeList,
                requirements: vec![],
                parameters: vec![Input {
                    declaration: DeclarationId {
                        package: 55,
                        local: 4,
                    },
                    binding: nir::program::LocalId { owner: 3, index: 0 },
                    kind: nir::normal_forms::Kind::Type,
                    ty: Term::Primitive(nir::Primitive::Type),
                }],
            },
        ]
        .into(),
        ..Default::default()
    };
    let context = Context::from_package(&package).unwrap();
    let definition = scheme(
        vec![tuple(vec![generic(0), primitive(P::U8)])],
        generic(0),
        1,
    );
    let pending = definition
        .infer_partial_types_in_context(&[None], None, &context, Budget::default())
        .unwrap();
    let C::NormalTuple {
        head: actual,
        fields,
        list_domain,
    } = pending.parameter_input_context(0).unwrap()
    else {
        panic!("normal tuple context");
    };
    assert_eq!(actual, head);
    assert_eq!(
        list_domain,
        Some(package.normal_forms[0].parameters[0].ty.clone())
    );
    // A domainless product input cannot supply field checking hints, even
    // when the outer head is registered and all its elements are Types.
    let invalid_definition = scheme(
        vec![Term::NormalForm {
            head,
            sort: Sort::Type,
            arguments: vec![Term::TupleValue(vec![primitive(P::Bool)])],
        }],
        primitive(P::Bool),
        0,
    );
    let unchecked = invalid_definition
        .infer_partial_types_in_context(&[None], None, &context, Budget::default())
        .unwrap();
    assert!(!matches!(
        unchecked.parameter_input_context(0).unwrap(),
        C::NormalTuple { .. }
    ));
    assert!(matches!(&fields[0], C::Unknown));
    assert!(matches!(&fields[1], C::Known(ty) if *ty == primitive(P::U8)));
    let actual = tuple(vec![primitive(P::Bool), primitive(P::U8)]);
    let instance = definition
        .infer_partial_types_in_context(&[Some(actual.clone())], None, &context, Budget::default())
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(instance.type_arguments, vec![primitive(P::Bool)]);
    assert_eq!(instance.result, primitive(P::Bool));
    let producer = scheme(vec![generic(0)], generic(0), 1);
    let mut candidate = producer
        .infer_partial_types_in_context(&[None], None, &context, Budget::default())
        .unwrap();
    let partial = C::NormalTuple {
        list_domain: Some(package.normal_forms[0].parameters[0].ty.clone()),
        head,
        fields: vec![C::Known(primitive(P::U8)), C::Unknown],
    };
    assert!(
        candidate
            .constrain_result_context(
                &partial,
                Budget {
                    steps: 1,
                    ..Budget::default()
                }
            )
            .is_err()
    );
    candidate
        .constrain_result_context(&partial, Budget::default())
        .unwrap();
    let C::NormalTuple {
        head: retained,
        fields,
        ..
    } = candidate.parameter_input_context(0).unwrap()
    else {
        panic!("retained tuple head");
    };
    assert_eq!(retained, head);
    assert!(matches!(&fields[0], C::Known(ty) if *ty == primitive(P::U8)));
    assert!(matches!(&fields[1], C::Unknown));
    assert!(candidate.finish().is_err());
    let invalid = tuple(vec![primitive(P::Bool), primitive(P::Char)]);
    assert!(
        definition
            .infer_partial_types_in_context(&[Some(invalid)], None, &context, Budget::default())
            .and_then(|candidate| candidate.finish())
            .is_err()
    );
    package.normal_forms[0].role = Role::Opaque;
    let opaque = Context::from_package(&package).unwrap();
    // Removing builtin classification changes no ordinary inference proposal.
    let instance = definition
        .infer_partial_types_in_context(&[Some(actual)], None, &opaque, Budget::default())
        .and_then(|candidate| candidate.finish())
        .unwrap();
    assert_eq!(instance.type_arguments, vec![primitive(P::Bool)]);
}

#[test]
fn partial_nominal_contexts_preserve_known_arguments_without_exporting_holes() {
    use type_resolution::{calls::InputContext as C, ptc::Context};
    let id = DeclarationId {
        package: 77,
        local: 1,
    };
    let nominal = |arguments| Term::Nominal {
        declaration: id,
        arguments,
    };
    let mut world = Context::default();
    world.admit_nominal_constructor(id);
    let consumer = scheme(
        vec![nominal(vec![generic(0), primitive(P::U8)])],
        generic(0),
        1,
    );
    let pending = consumer
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    let shape = pending.parameter_input_context(0).unwrap();
    let C::Nominal {
        declaration,
        arguments,
    } = &shape
    else {
        panic!("partial nominal context")
    };
    assert_eq!(*declaration, id);
    assert!(matches!(&arguments[..],[C::Unknown,C::Known(ty)] if *ty==primitive(P::U8)));
    assert!(pending.finish().is_err());

    let producer = scheme(vec![generic(0)], generic(0), 1);
    let mut trial = producer
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    assert!(
        trial
            .constrain_result_context(
                &shape,
                Budget {
                    steps: 1,
                    ..Budget::default()
                }
            )
            .is_err()
    );
    trial
        .constrain_result_context(&shape, Budget::default())
        .unwrap();
    assert!(
        matches!(trial.parameter_input_context(0).unwrap(),C::Nominal {declaration,..} if declaration==id)
    );
    assert!(trial.finish().is_err());

    let completed = nominal(vec![primitive(P::Bool), primitive(P::U8)]);
    let mut trial = producer
        .infer_partial_types_in_context(&[Some(completed.clone())], None, &world, Budget::default())
        .unwrap();
    trial
        .constrain_result_context(&shape, Budget::default())
        .unwrap();
    assert_eq!(trial.finish().unwrap().result, completed);
    let mut mismatch = producer
        .infer_partial_types_in_context(
            &[Some(nominal(vec![primitive(P::Bool), primitive(P::Char)]))],
            None,
            &world,
            Budget::default(),
        )
        .unwrap();
    assert!(
        mismatch
            .constrain_result_context(&shape, Budget::default())
            .and_then(|_| mismatch.finish())
            .is_err()
    );

    let unknown = Context::default();
    let pending = consumer
        .infer_partial_types_in_context(&[None], None, &unknown, Budget::default())
        .unwrap();
    assert!(matches!(
        pending.parameter_input_context(0).unwrap(),
        C::Unknown
    ));
    let mut trial = producer
        .infer_partial_types_in_context(&[None], None, &unknown, Budget::default())
        .unwrap();
    assert!(
        trial
            .constrain_result_context(&shape, Budget::default())
            .is_err()
    );
}

#[test]
fn partial_callable_nominal_results_survive_forwarding_and_reject_conflicts() {
    use type_resolution::{calls::InputContext as C, ptc::Context};
    let id = DeclarationId {
        package: 78,
        local: 1,
    };
    let nominal = |arguments| Term::Nominal {
        declaration: id,
        arguments,
    };
    let callback = |result| Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: primitive(P::Bool),
        }],
        result: Box::new(result),
    };
    let mut world = Context::default();
    world.admit_nominal_constructor(id);
    let consumer = scheme(
        vec![callback(nominal(vec![
            Term::Bound {
                depth: 2,
                index: 0,
                sort: Sort::Type,
            },
            primitive(P::U8),
        ]))],
        generic(0),
        1,
    );
    let pending = consumer
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    let shape = pending.parameter_input_context(0).unwrap();
    let C::Callable(context) = &shape else {
        panic!("callable shape")
    };
    assert_eq!(context.parameters, vec![Some(primitive(P::Bool))]);
    assert!(context.result.is_none());
    let Some(C::Nominal {
        declaration,
        arguments,
    }) = context.result_context.as_deref()
    else {
        panic!("nominal result")
    };
    assert_eq!(*declaration, id);
    assert!(matches!(&arguments[..],[C::Unknown,C::Known(ty)] if *ty==primitive(P::U8)));
    assert!(pending.finish().is_err());
    let identity = scheme(vec![generic(0)], generic(0), 1);
    let mut forwarding = identity
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    assert!(
        forwarding
            .constrain_result_context(
                &shape,
                Budget {
                    steps: 1,
                    ..Budget::default()
                }
            )
            .is_err()
    );
    forwarding
        .constrain_result_context(&shape, Budget::default())
        .unwrap();
    let C::Callable(forwarded) = forwarding.parameter_input_context(0).unwrap() else {
        panic!("forwarded callable")
    };
    assert!(
        matches!(forwarded.result_context.as_deref(),Some(C::Nominal {declaration,..}) if *declaration==id)
    );
    assert!(forwarding.finish().is_err());
    for (error_type, accepted) in [(P::U8, true), (P::Char, false)] {
        let completed = callback(nominal(vec![primitive(P::Bool), primitive(error_type)]));
        let mut candidate = identity
            .infer_partial_types_in_context(
                &[Some(completed.clone())],
                None,
                &world,
                Budget::default(),
            )
            .unwrap();
        let result = candidate
            .constrain_result_context(&shape, Budget::default())
            .and_then(|_| candidate.finish());
        assert_eq!(result.is_ok(), accepted);
        if let Ok(instance) = result {
            assert_eq!(instance.result, completed);
        }
    }
}

#[test]
fn candidate_type_equations_are_transactional_for_ordinary_normal_forms() {
    let template = scheme(vec![], generic(0), 1);
    let bound = Term::Bound {
        depth: 0,
        index: 0,
        sort: Sort::Type,
    };
    let mut candidate = template.infer_types(&[], None, Budget::default()).unwrap();
    assert!(
        candidate
            .constrain_type_equations(
                &[(bound.clone(), primitive(P::Bool))],
                Budget {
                    steps: 0,
                    ..Budget::default()
                }
            )
            .is_err()
    );
    candidate
        .constrain_type_equations(&[(bound.clone(), primitive(P::Char))], Budget::default())
        .unwrap();
    assert_eq!(candidate.finish().unwrap().result, primitive(P::Char));
    let opaque = |argument| Term::NormalForm {
        head: DeclarationId {
            package: 77,
            local: 0,
        },
        arguments: vec![argument],
        sort: Sort::Type,
    };
    let mut candidate = template.infer_types(&[], None, Budget::default()).unwrap();
    candidate
        .constrain_type_equations(
            &[(opaque(bound), opaque(primitive(P::Bool)))],
            Budget::default(),
        )
        .unwrap();
    assert_eq!(candidate.finish().unwrap().result, primitive(P::Bool));
}

#[test]
fn sparse_caller_inference_retains_slots_and_lexical_assumptions() {
    use type_resolution::ptc::{Context, Formula};
    let scope = vec![
        (Sort::Runtime, None),
        (Sort::Type, Some(primitive(P::Type))),
    ];
    let local = Term::Bound {
        depth: 0,
        index: 1,
        sort: Sort::Type,
    };
    let identity = scheme(vec![generic(0)], generic(0), 1);
    let candidate = identity
        .infer_sparse_scoped_types(
            &[Some(local.clone())],
            Some(&local),
            &Context::default(),
            Budget::default(),
            &scope,
        )
        .unwrap();
    assert!(
        candidate
            .engine()
            .to_string()
            .contains("(parameter runtime (unknown-domain))")
    );
    let instance = candidate.finish().unwrap();
    assert_eq!(instance.type_arguments, vec![local.clone()]);
    instance
        .signature
        .check_scope(&[vec![Sort::Runtime, Sort::Type]])
        .unwrap();

    let mut context = Context::with_scope(vec![vec![Sort::Runtime, Sort::Type]]);
    context.assume(Formula::equal(local.clone(), primitive(P::Bool)));
    identity
        .infer_sparse_scoped_types(
            &[Some(local.clone())],
            Some(&primitive(P::Bool)),
            &context,
            Budget::default(),
            &scope,
        )
        .unwrap()
        .finish()
        .unwrap();
    let wrong_scope = Context::with_scope(vec![vec![Sort::Type]]);
    assert!(
        identity
            .infer_sparse_scoped_types(
                &[Some(local.clone())],
                None,
                &wrong_scope,
                Budget::default(),
                &scope
            )
            .is_err()
    );
    // An invalid closed assumption must not become valid merely by adding slots.
    let mut invalid = Context::default();
    invalid.assume(Formula::equal(local.clone(), primitive(P::Bool)));
    assert!(
        identity
            .infer_sparse_scoped_types(&[Some(local)], None, &invalid, Budget::default(), &scope)
            .is_err()
    );
    assert!(
        identity
            .infer_sparse_scoped_types(
                &[Some(primitive(P::Bool))],
                None,
                &Context::default(),
                Budget::default(),
                &[(Sort::Type, None)]
            )
            .is_err()
    );
}

#[test]
fn sparse_caller_inference_preserves_closed_assumptions() {
    use type_resolution::ptc::{Context, Formula};
    let left = Term::Rigid {
        declaration: DeclarationId {
            package: 7,
            local: 1,
        },
        sort: Sort::Type,
    };
    let right = Term::Rigid {
        declaration: DeclarationId {
            package: 7,
            local: 2,
        },
        sort: Sort::Type,
    };
    let mut context = Context::default();
    context.assume(Formula::equal(left.clone(), right.clone()));
    let identity = scheme(vec![generic(0)], generic(0), 1);
    identity
        .infer_sparse_scoped_types(
            &[Some(left)],
            Some(&right),
            &context,
            Budget::default(),
            &[(Sort::Runtime, None)],
        )
        .unwrap()
        .finish()
        .unwrap();
}

#[test]
fn partial_nominal_value_indices_keep_identity_scope_and_budget_recovery() {
    use type_resolution::{calls::InputContext as C, ptc::Context};
    let id = DeclarationId {
        package: 79,
        local: 1,
    };
    let nominal = |ty, flag| Term::Nominal {
        declaration: id,
        arguments: vec![ty, flag],
    };
    let mut world = Context::default();
    world.admit_nominal_constructor(id);
    let consumer = scheme(vec![nominal(generic(0), Term::Bool(true))], generic(0), 1);
    let pending = consumer
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    let shape = pending.parameter_input_context(0).unwrap();
    assert!(matches!(&shape, C::Nominal { arguments, .. }
        if matches!(arguments.as_slice(), [C::Unknown, C::Known(Term::Bool(true))])));
    assert!(pending.finish().is_err());
    let producer = scheme(vec![generic(0)], generic(0), 1);
    let complete = nominal(primitive(P::Bool), Term::Bool(true));
    let mut trial = producer
        .infer_partial_types_in_context(&[Some(complete.clone())], None, &world, Budget::default())
        .unwrap();
    assert!(
        trial
            .constrain_result_context(
                &shape,
                Budget {
                    steps: 1,
                    ..Budget::default()
                }
            )
            .is_err()
    );
    trial
        .constrain_result_context(&shape, Budget::default())
        .unwrap();
    assert_eq!(trial.finish().unwrap().result, complete);
    let mut wrong = producer
        .infer_partial_types_in_context(
            &[Some(nominal(primitive(P::Bool), Term::Bool(false)))],
            None,
            &world,
            Budget::default(),
        )
        .unwrap();
    assert!(
        wrong
            .constrain_result_context(&shape, Budget::default())
            .and_then(|_| wrong.finish().map(|_| ()))
            .is_err()
    );
    let unbound = C::Nominal {
        declaration: id,
        arguments: vec![
            C::Unknown,
            C::Known(Term::Bound {
                depth: 0,
                index: 0,
                sort: Sort::ComptimeValue,
            }),
        ],
    };
    let mut trial = producer
        .infer_partial_types_in_context(&[Some(complete.clone())], None, &world, Budget::default())
        .unwrap();
    assert!(
        trial
            .constrain_result_context(&unbound, Budget::default())
            .is_err()
    );
    trial
        .constrain_result_context(&shape, Budget::default())
        .unwrap();
    assert_eq!(trial.finish().unwrap().result, complete);
}

#[test]
fn mixed_clause_sorts_infer_values_without_turning_them_into_types() {
    let head = DeclarationId {
        package: 4,
        local: 1,
    };
    let nominal = |arguments| Term::Nominal {
        declaration: head,
        arguments,
    };
    let mut mixed = scheme(
        vec![nominal(vec![
            generic(0),
            Term::Bound {
                depth: 1,
                index: 1,
                sort: Sort::ComptimeValue,
            },
        ])],
        generic(0),
        2,
    );
    mixed.parameter_sorts = vec![Sort::Type, Sort::ComptimeValue];
    let mut context = type_resolution::ptc::Context::default();
    context.admit_nominal_constructor(head);
    for value in [true, false] {
        let candidate = mixed
            .infer_sparse_scoped_types(
                &[Some(nominal(vec![primitive(P::Bool), Term::Bool(value)]))],
                Some(&primitive(P::Bool)),
                &context,
                Budget::default(),
                &[],
            )
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(
            candidate.type_arguments,
            vec![primitive(P::Bool), Term::Bool(value)]
        );
        assert_eq!(candidate.result, primitive(P::Bool));
    }
    let malformed = nominal(vec![primitive(P::Bool), primitive(P::Char)]);
    assert!(
        mixed
            .infer_sparse_scoped_types(&[Some(malformed)], None, &context, Budget::default(), &[])
            .and_then(|candidate| candidate.finish())
            .is_err()
    );
    mixed.parameter_sorts = vec![Sort::Type, Sort::Runtime];
    assert!(
        mixed
            .infer_sparse_scoped_types(&[None], None, &context, Budget::default(), &[])
            .is_err()
    );
}

#[test]
fn unknown_nominal_value_contexts_keep_their_sort_across_calls() {
    use type_resolution::{calls::InputContext as C, ptc::Context};
    let id = DeclarationId {
        package: 80,
        local: 1,
    };
    let nominal = |index| Term::Nominal {
        declaration: id,
        arguments: vec![index],
    };
    let mut context = Context::default();
    context.admit_nominal_constructor(id);
    let mut consumer = scheme(
        vec![nominal(Term::Bound {
            depth: 1,
            index: 0,
            sort: Sort::ComptimeValue,
        })],
        primitive(P::Bool),
        1,
    );
    consumer.parameter_sorts = vec![Sort::ComptimeValue];
    let pending = consumer
        .infer_partial_types_in_context(&[None], None, &context, Budget::default())
        .unwrap();
    let hint = pending.parameter_input_context(0).unwrap();
    assert!(
        matches!(&hint, C::Nominal { arguments, .. } if matches!(arguments.as_slice(), [C::UnknownValue]))
    );
    assert!(pending.finish().is_err());
    let producer = scheme(vec![generic(0)], generic(0), 1);
    for flag in [true, false] {
        let complete = nominal(Term::Bool(flag));
        let mut candidate = producer
            .infer_partial_types_in_context(
                &[Some(complete.clone())],
                None,
                &context,
                Budget::default(),
            )
            .unwrap();
        assert!(
            candidate
                .constrain_result_context(
                    &hint,
                    Budget {
                        steps: 1,
                        ..Budget::default()
                    }
                )
                .is_err()
        );
        candidate
            .constrain_result_context(&hint, Budget::default())
            .unwrap();
        assert_eq!(candidate.finish().unwrap().result, complete);
    }
    let mut wrong = producer
        .infer_partial_types_in_context(
            &[Some(nominal(primitive(P::Bool)))],
            None,
            &context,
            Budget::default(),
        )
        .unwrap();
    assert!(
        wrong
            .constrain_result_context(&hint, Budget::default())
            .and_then(|_| wrong.finish().map(|_| ()))
            .is_err()
    );
}

fn open_environment_scheme() -> Scheme {
    let callback = Term::contextual_closure(
        Term::Bound {
            depth: 1,
            index: 0,
            sort: Sort::ComptimeValue,
        },
        Term::Function {
            parameters: vec![],
            result: Box::new(Term::Bound {
                depth: 2,
                index: 1,
                sort: Sort::Type,
            }),
        },
    )
    .unwrap();
    Scheme {
        parameter_sorts: vec![Sort::ComptimeValue, Sort::Type],
        type_parameters: 2,
        signature: Term::Function {
            parameters: vec![Parameter {
                sort: Sort::Runtime,
                ty: callback,
            }],
            result: Box::new(generic(1)),
        },
    }
}

#[test]
fn open_closure_environments_infer_empty_and_captured_contexts() {
    let scheme = open_environment_scheme();
    for fields in [
        vec![],
        vec![primitive(P::Bool)],
        vec![primitive(P::Char), primitive(P::Bool)],
    ] {
        let callback = Term::contextual_closure(
            Term::ClosureContextValue(fields.clone()),
            Term::Function {
                parameters: vec![],
                result: Box::new(primitive(P::U8)),
            },
        )
        .unwrap();
        let candidate = scheme
            .infer_types(&[callback.clone()], None, Budget::default())
            .unwrap();
        let complete = candidate.finish().unwrap();
        assert_eq!(
            complete.type_arguments,
            vec![Term::ClosureContextValue(fields), primitive(P::U8)]
        );
        let Term::Function { parameters, .. } = &complete.signature else {
            panic!("lost signature")
        };
        assert_eq!(parameters[0].ty, callback);
        assert_eq!(complete.result, primitive(P::U8));
    }
}

#[test]
fn open_environment_partial_context_survives_higher_order_identity() {
    use type_resolution::calls::{CallableContext, InputContext};
    let identity = scheme(vec![generic(0)], generic(0), 1);
    let partial = CallableContext {
        comptime: false,
        environment: None,
        open_environment: true,
        parameters: vec![Some(primitive(P::Bool))],
        result: None,
        result_context: None,
    };
    let candidate = identity
        .infer_contextual_types(
            &[None],
            None,
            Some(&partial),
            &Default::default(),
            Budget::default(),
        )
        .unwrap();
    let forwarded = candidate.parameter_callable_context(0).unwrap().unwrap();
    assert!(forwarded.open_environment);
    assert_eq!(forwarded.parameters, partial.parameters);
    assert!(candidate.finish().is_err());
    for environment in [vec![], vec![primitive(P::U8)]] {
        let actual = Term::contextual_closure(
            Term::ClosureContextValue(environment),
            Term::Function {
                parameters: vec![Parameter {
                    sort: Sort::Runtime,
                    ty: primitive(P::Bool),
                }],
                result: Box::new(primitive(P::Char)),
            },
        )
        .unwrap();
        let complete = identity
            .infer_contextual_types(
                &[Some(actual.clone())],
                None,
                Some(&partial),
                &Default::default(),
                Budget::default(),
            )
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(complete.result, actual);
        let mut candidate = identity
            .infer_partial_types(&[Some(actual.clone())], None, Budget::default())
            .unwrap();
        candidate
            .constrain_result_context(&InputContext::Callable(partial.clone()), Budget::default())
            .unwrap();
        assert_eq!(candidate.finish().unwrap().result, actual);
    }
}

#[test]
fn open_environment_rejections_do_not_change_an_existing_candidate() {
    use type_resolution::calls::{CallableContext, InputContext};
    let identity = scheme(vec![generic(0)], generic(0), 1);
    let actual = Term::contextual_closure(
        Term::ClosureContextValue(vec![primitive(P::Char)]),
        Term::Function {
            parameters: vec![],
            result: Box::new(primitive(P::Bool)),
        },
    )
    .unwrap();
    let mut candidate = identity
        .infer_partial_types(&[Some(actual.clone())], None, Budget::default())
        .unwrap();
    let before = candidate.engine().to_string();
    let bad = CallableContext {
        comptime: false,
        environment: Some(vec![]),
        open_environment: true,
        parameters: vec![],
        result: None,
        result_context: None,
    };
    assert!(
        candidate
            .constrain_result_context(&InputContext::Callable(bad), Budget::default())
            .is_err()
    );
    assert_eq!(candidate.engine().to_string(), before);
    let partial = CallableContext {
        comptime: false,
        environment: None,
        open_environment: true,
        parameters: vec![],
        result: None,
        result_context: None,
    };
    assert!(
        candidate
            .constrain_result_context(
                &InputContext::Callable(partial.clone()),
                Budget {
                    steps: 0,
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert_eq!(candidate.engine().to_string(), before);
    candidate
        .constrain_result_context(&InputContext::Callable(partial), Budget::default())
        .unwrap();
    assert_eq!(candidate.finish().unwrap().result, actual);
}

#[test]
fn open_environment_keeps_shared_context_shape_and_phase_obligations() {
    let mut shared = open_environment_scheme();
    let Term::Function { parameters, .. } = &mut shared.signature else {
        unreachable!()
    };
    parameters.push(parameters[0].clone());
    let callback = |fields: Vec<Term>, ct| {
        Term::contextual_closure(
            Term::ClosureContextValue(fields),
            Term::Function {
                parameters: vec![],
                result: Box::new(primitive(P::Bool)),
            }
            .with_comptime_phase(ct),
        )
        .unwrap()
    };
    let first = callback(vec![primitive(P::Bool), primitive(P::Char)], false);
    for second in [
        callback(vec![], false),
        callback(vec![primitive(P::Char), primitive(P::Bool)], false),
        callback(vec![primitive(P::Bool), primitive(P::Char)], true),
    ] {
        assert!(
            shared
                .infer_types(&[first.clone(), second], None, Budget::default())
                .and_then(|candidate| candidate.finish())
                .is_err()
        );
    }
    let complete = shared
        .infer_types(&[first.clone(), first], None, Budget::default())
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(
        complete.type_arguments[0],
        Term::ClosureContextValue(vec![primitive(P::Bool), primitive(P::Char)])
    );
}

#[test]
fn open_environment_can_forward_a_caller_context_without_capturing_its_binders() {
    let callback = Term::contextual_closure(
        Term::Bound {
            depth: 0,
            index: 0,
            sort: Sort::ComptimeValue,
        },
        Term::Function {
            parameters: vec![],
            result: Box::new(primitive(P::Bool)),
        },
    )
    .unwrap();
    let caller = vec![Parameter {
        sort: Sort::ComptimeValue,
        ty: Term::ClosureContextType,
    }];
    let instance = open_environment_scheme()
        .infer_scoped_types(
            &[Some(callback.clone())],
            None,
            &Default::default(),
            Budget::default(),
            &caller,
        )
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(
        instance.type_arguments,
        vec![
            Term::Bound {
                depth: 0,
                index: 0,
                sort: Sort::ComptimeValue
            },
            primitive(P::Bool)
        ]
    );
    instance
        .signature
        .check_scope(&[vec![Sort::ComptimeValue]])
        .unwrap();
    assert!(instance.signature.check_scope(&[]).is_err());
}

#[test]
fn ordinary_callable_context_still_rejects_nonempty_capture_storage() {
    use type_resolution::calls::CallableContext;
    let identity = scheme(vec![generic(0)], generic(0), 1);
    let partial = CallableContext {
        comptime: false,
        environment: None,
        open_environment: false,
        parameters: vec![],
        result: None,
        result_context: None,
    };
    let actual = Term::Closure {
        environment: vec![primitive(P::Bool)],
        signature: Box::new(Term::Function {
            parameters: vec![],
            result: Box::new(primitive(P::Bool)),
        }),
    };
    assert!(
        identity
            .infer_contextual_types(
                &[Some(actual)],
                None,
                Some(&partial),
                &Default::default(),
                Budget::default()
            )
            .and_then(|candidate| candidate.finish())
            .is_err()
    );
}

#[test]
fn open_environment_preserves_partially_known_fixed_capture_fields() {
    use type_resolution::calls::{CallableContext, InputContext};
    let mut relay = open_environment_scheme();
    let Term::Function { parameters, result } = &mut relay.signature else {
        unreachable!()
    };
    *result = Box::new(parameters[0].ty.clone());
    let mut candidate = relay
        .infer_partial_types(&[None], None, Budget::default())
        .unwrap();
    candidate
        .constrain_result_context(
            &InputContext::Callable(CallableContext {
                comptime: false,
                environment: Some(vec![Some(primitive(P::Char)), None]),
                open_environment: false,
                parameters: vec![],
                result: Some(primitive(P::Bool)),
                result_context: None,
            }),
            Budget::default(),
        )
        .unwrap();
    let context = candidate.parameter_callable_context(0).unwrap().unwrap();
    assert!(!context.open_environment);
    assert_eq!(
        context.environment,
        Some(vec![Some(primitive(P::Char)), None])
    );
    assert_eq!(context.result, Some(primitive(P::Bool)));
    assert!(candidate.finish().is_err());
}

#[test]
fn error_success_inference_preserves_row_equality_obligations() {
    let boolean = primitive(P::Bool);
    let character = primitive(P::Char);
    let s = scheme(
        vec![Term::error_result(
            vec![boolean.clone(), character.clone()],
            generic(0),
        )],
        generic(0),
        1,
    );
    let actual = Term::error_result(
        vec![character.clone(), boolean.clone(), boolean.clone()],
        character.clone(),
    );
    let instance = s
        .infer_types(&[actual], None, Budget::default())
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(instance.type_arguments, vec![character.clone()]);
    for labels in [
        vec![boolean.clone()],
        vec![character.clone()],
        vec![boolean.clone(), primitive(P::Void)],
    ] {
        let actual = Term::error_result(labels, character.clone());
        assert!(
            s.infer_types(&[actual], None, Budget::default())
                .and_then(|candidate| candidate.finish())
                .is_err()
        );
    }
}

#[test]
fn error_success_inference_does_not_guess_unknown_label_parameters() {
    let s = scheme(
        vec![Term::error_result(vec![generic(0)], generic(1))],
        generic(1),
        2,
    );
    let actual = Term::error_result(
        vec![primitive(P::Char), primitive(P::Bool)],
        primitive(P::Bool),
    );
    assert!(
        s.infer_types(&[actual], None, Budget::default())
            .and_then(|candidate| candidate.finish())
            .is_err()
    );
}

#[test]
fn singleton_error_row_infers_label_and_success_independently() {
    let s = scheme(
        vec![Term::error_result(vec![generic(0)], generic(1))],
        generic(0),
        2,
    );
    let actual = Term::error_result(vec![primitive(P::Char)], primitive(P::Bool));
    let instance = s
        .infer_types(&[actual], None, Budget::default())
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(
        instance.type_arguments,
        vec![primitive(P::Char), primitive(P::Bool)]
    );
}

#[test]
fn error_label_set_inference_handles_coalescing_and_unique_uncovered_label() {
    let boolean = primitive(P::Bool);
    let character = primitive(P::Char);
    for (labels, expected) in [
        (vec![boolean.clone()], boolean.clone()),
        (vec![boolean.clone(), character.clone()], character.clone()),
        (
            vec![character.clone(), boolean.clone(), character.clone()],
            character.clone(),
        ),
    ] {
        let s = scheme(
            vec![Term::error_result(
                vec![generic(0), boolean.clone()],
                boolean.clone(),
            )],
            generic(0),
            1,
        );
        let actual = Term::error_result(labels, boolean.clone());
        let instance = s
            .infer_types(&[actual], None, Budget::default())
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(instance.type_arguments, vec![expected]);
    }
}

#[test]
fn error_label_inference_keeps_permutation_ambiguity_and_budget_failure() {
    let s = scheme(
        vec![Term::error_result(
            vec![generic(0), generic(1)],
            primitive(P::Bool),
        )],
        generic(0),
        2,
    );
    for labels in [
        vec![primitive(P::Char), primitive(P::Bool)],
        vec![primitive(P::Bool), primitive(P::Char)],
    ] {
        let actual = Term::error_result(labels, primitive(P::Bool));
        assert!(
            s.infer_types(&[actual], None, Budget::default())
                .and_then(|candidate| candidate.finish())
                .is_err()
        );
    }
    let actual = Term::error_result(vec![primitive(P::Char)], primitive(P::Bool));
    assert!(
        s.infer_types(
            &[actual.clone()],
            None,
            Budget {
                steps: 1,
                ..Budget::default()
            }
        )
        .is_err()
    );
    let instance = s
        .infer_types(&[actual], None, Budget::default())
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(
        instance.type_arguments,
        vec![primitive(P::Char), primitive(P::Char)]
    );
}

#[test]
fn partial_optional_context_preserves_layers_and_recovers_after_failure() {
    use type_resolution::{calls::InputContext as C, ptc::Context};
    let optional = |ty| Term::Optional(Box::new(ty));
    let world = Context::default();
    let consumer = scheme(vec![optional(optional(generic(0)))], generic(0), 1);
    let pending = consumer
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    let shape = pending.parameter_input_context(0).unwrap();
    assert!(matches!(&shape, C::Optional(outer)
        if matches!(outer.as_ref(), C::Optional(inner) if matches!(inner.as_ref(), C::Unknown))));
    assert!(pending.finish().is_err());

    let identity = scheme(vec![generic(0)], generic(0), 1);
    let complete = optional(optional(primitive(P::Bool)));
    let mut candidate = identity
        .infer_partial_types_in_context(&[Some(complete.clone())], None, &world, Budget::default())
        .unwrap();
    assert!(
        candidate
            .constrain_result_context(
                &shape,
                Budget {
                    steps: 1,
                    ..Budget::default()
                }
            )
            .is_err()
    );
    let wrong = C::Optional(Box::new(C::Optional(Box::new(C::Known(primitive(
        P::Char,
    ))))));
    assert!(
        candidate
            .constrain_result_context(&wrong, Budget::default())
            .is_err()
    );
    candidate
        .constrain_result_context(&shape, Budget::default())
        .unwrap();
    assert_eq!(candidate.finish().unwrap().result, complete);

    // A context is a structural constraint, not permission to inject or flatten.
    for wrong in [
        primitive(P::Bool),
        optional(primitive(P::Bool)),
        Term::error_result(vec![primitive(P::Char)], primitive(P::Bool)),
    ] {
        let mut candidate = identity
            .infer_partial_types_in_context(&[Some(wrong)], None, &world, Budget::default())
            .unwrap();
        assert!(
            candidate
                .constrain_result_context(&shape, Budget::default())
                .and_then(|_| candidate.finish())
                .is_err()
        );
    }
    let mut forwarding = identity
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    forwarding
        .constrain_result_context(&shape, Budget::default())
        .unwrap();
    assert!(
        matches!(forwarding.parameter_input_context(0).unwrap(), C::Optional(inner)
        if matches!(inner.as_ref(), C::Optional(_)))
    );
    assert!(forwarding.finish().is_err());
}

#[test]
fn partial_optional_callback_result_survives_forwarding() {
    use type_resolution::{calls::InputContext as C, ptc::Context};
    let optional = |ty| Term::Optional(Box::new(ty));
    let callback = |result| Term::Function {
        parameters: vec![Parameter {
            sort: Sort::Runtime,
            ty: primitive(P::Bool),
        }],
        result: Box::new(result),
    };
    let world = Context::default();
    let consumer = scheme(
        vec![callback(optional(Term::Record(vec![
            (
                "value".into(),
                Term::Bound {
                    depth: 2,
                    index: 0,
                    sort: Sort::Type,
                },
            ),
            ("fixed".into(), primitive(P::U8)),
        ])))],
        generic(0),
        1,
    );
    let pending = consumer
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    let shape = pending.parameter_input_context(0).unwrap();
    let C::Callable(context) = &shape else {
        panic!("callable context lost");
    };
    assert!(context.result.is_none());
    assert!(
        matches!(context.result_context.as_deref(), Some(C::Optional(inner)) if matches!(inner.as_ref(), C::Record(_)))
    );
    let identity = scheme(vec![generic(0)], generic(0), 1);
    let mut forwarding = identity
        .infer_partial_types_in_context(&[None], None, &world, Budget::default())
        .unwrap();
    forwarding
        .constrain_result_context(&shape, Budget::default())
        .unwrap();
    let C::Callable(context) = forwarding.parameter_input_context(0).unwrap() else {
        panic!("forwarded callable lost");
    };
    assert!(matches!(
        context.result_context.as_deref(),
        Some(C::Optional(_))
    ));
    assert!(forwarding.finish().is_err());
    for (fixed, accepted) in [(P::U8, true), (P::Char, false)] {
        let complete = callback(optional(Term::Record(vec![
            ("value".into(), primitive(P::Bool)),
            ("fixed".into(), primitive(fixed)),
        ])));
        let mut candidate = identity
            .infer_partial_types_in_context(
                &[Some(complete.clone())],
                None,
                &world,
                Budget::default(),
            )
            .unwrap();
        let result = candidate
            .constrain_result_context(&shape, Budget::default())
            .and_then(|_| candidate.finish());
        assert_eq!(result.is_ok(), accepted);
        if let Ok(instance) = result {
            assert_eq!(instance.result, complete);
        }
    }
}

#[test]
fn incompatible_optional_record_relation_cannot_export_an_instance() {
    use type_resolution::{calls::InputContext as C, ptc::Context};
    let world = Context::default();
    let signature = scheme(
        vec![],
        Term::Optional(Box::new(Term::Record(vec![
            ("inferred".into(), generic(0)),
            ("fixed".into(), primitive(P::Bool)),
        ]))),
        1,
    );
    let context = |inferred, fixed| {
        C::Optional(Box::new(C::Record(vec![
            ("inferred".into(), C::Known(primitive(inferred))),
            ("fixed".into(), C::Known(primitive(fixed))),
        ])))
    };
    let mut candidate = signature
        .infer_partial_types_in_context(&[], None, &world, Budget::default())
        .unwrap();
    // Immediate refutation and an unsettled final obligation both reject export.
    // Do not require the solver to retain its current Unknown result forever.
    assert!(
        candidate
            .constrain_result_context(&context(P::U8, P::Char), Budget::default())
            .and_then(|_| candidate.finish())
            .is_err()
    );

    // A separate valid candidate must still infer the payload and finish.
    let mut candidate = signature
        .infer_partial_types_in_context(&[], None, &world, Budget::default())
        .unwrap();
    candidate
        .constrain_result_context(&context(P::Char, P::Bool), Budget::default())
        .unwrap();
    assert_eq!(
        candidate.finish().unwrap().type_arguments,
        vec![primitive(P::Char)]
    );
}

#[test]
fn bound_list_head_proposes_element_types_without_an_inverse_equality_rule() {
    use nir::normal_forms::{Head, Kind, Parameter as Input, Role};
    use type_resolution::ptc::{Context, Equality, Formula, Outcome};
    let head = DeclarationId {
        package: 98,
        local: 1,
    };
    let list = |element| Term::NormalForm {
        head,
        sort: Sort::Type,
        arguments: vec![element],
    };
    let mut package = nir::program::Package {
        normal_forms: vec![Head {
            collector: None,
            declaration: head,
            role: Role::TypeList,
            requirements: vec![],
            parameters: vec![Input {
                declaration: DeclarationId {
                    package: 98,
                    local: 2,
                },
                binding: nir::program::LocalId { owner: 1, index: 0 },
                kind: Kind::Type,
                ty: primitive(P::Type),
            }],
        }]
        .into(),
        ..Default::default()
    };
    let context = Context::from_package(&package).unwrap();
    let definition = scheme(vec![list(generic(0))], generic(0), 1);
    let actual = list(primitive(P::Bool));
    for context in [
        context.clone(),
        context.theory_context(),
        context.theory_in_scope(vec![]),
    ] {
        let instance = definition
            .infer_partial_types_in_context(
                &[Some(actual.clone())],
                None,
                &context,
                Budget::default(),
            )
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(instance.type_arguments, vec![primitive(P::Bool)]);
        assert_eq!(instance.result, primitive(P::Bool));
        assert!(
            definition
                .infer_partial_types_in_context(
                    &[Some(actual.clone())],
                    Some(&primitive(P::Char)),
                    &context,
                    Budget::default()
                )
                .and_then(|candidate| candidate.finish())
                .is_err()
        );
    }
    let mut equality_context = context;
    equality_context.assume(Formula::Equal(Equality(
        actual.clone(),
        list(primitive(P::Char)),
    )));
    assert!(!matches!(
        equality_context.prove(
            Formula::Equal(Equality(primitive(P::Bool), primitive(P::Char))),
            Budget::default()
        ),
        Outcome::Entailed(_)
    ));
    package.normal_forms[0].role = Role::Opaque;
    let opaque = Context::from_package(&package).unwrap();
    // Removing builtin classification changes no ordinary inference proposal.
    let instance = definition
        .infer_partial_types_in_context(&[Some(actual)], None, &opaque, Budget::default())
        .and_then(|candidate| candidate.finish())
        .unwrap();
    assert_eq!(instance.type_arguments, vec![primitive(P::Bool)]);
}

#[test]
fn dependent_call_domains_replay_relations_and_preserve_provisional_slots() {
    let ids = [
        DeclarationId {
            package: 501,
            local: 1,
        },
        DeclarationId {
            package: 501,
            local: 2,
        },
    ];
    let head = DeclarationId {
        package: 501,
        local: 3,
    };
    let nominal = |arguments| Term::Nominal {
        declaration: head,
        arguments,
    };
    let domains = [
        primitive(P::Type),
        Term::Rigid {
            declaration: ids[0],
            sort: Sort::Type,
        },
    ];
    let mut source = scheme(
        vec![
            nominal(vec![
                generic(0),
                Term::Bound {
                    depth: 1,
                    index: 1,
                    sort: Sort::ComptimeValue,
                },
            ]),
            generic(2),
        ],
        generic(2),
        3,
    );
    source.parameter_sorts = vec![Sort::Type, Sort::ComptimeValue, Sort::Type];
    let original = source.signature.clone();
    let mut context = type_resolution::ptc::Context::default();
    context.admit_nominal_constructor(head);
    let actual = [
        Some(nominal(vec![primitive(P::Type), primitive(P::Bool)])),
        Some(primitive(P::U8)),
    ];
    let infer = |actual: &[Option<Term>], expected: Option<&Term>, budget| {
        source.infer_declared_sparse_types_mode(
            &ids,
            &domains,
            actual,
            expected,
            None,
            &context,
            budget,
            false,
            &[],
        )
    };
    let candidate = infer(&actual, None, Budget::default()).unwrap();
    assert_eq!(candidate.type_argument_sort(1).unwrap(), Sort::Type);
    let result = candidate.finish().unwrap();
    assert_eq!(
        result.type_arguments,
        vec![primitive(P::Type), primitive(P::Bool), primitive(P::U8)]
    );
    assert_eq!(result.result, primitive(P::U8));
    assert!(
        infer(&actual, Some(&primitive(P::Bool)), Budget::default())
            .and_then(|value| value.finish())
            .is_err()
    );
    assert!(
        infer(
            &actual,
            None,
            Budget {
                steps: 1,
                max_depth: 1
            }
        )
        .is_err()
    );
    assert!(
        infer(&[None, None], None, Budget::default())
            .unwrap()
            .finish()
            .is_err()
    );
    assert!(
        infer(&actual, None, Budget::default())
            .unwrap()
            .finish()
            .is_ok()
    );
    assert_eq!(source.signature, original);
}

#[test]
fn dependent_call_domain_staging_preserves_caller_type_bindings() {
    let ids = [
        DeclarationId {
            package: 502,
            local: 1,
        },
        DeclarationId {
            package: 502,
            local: 2,
        },
    ];
    let head = DeclarationId {
        package: 502,
        local: 3,
    };
    let nominal = |arguments| Term::Nominal {
        declaration: head,
        arguments,
    };
    let mut source = scheme(
        vec![nominal(vec![
            generic(0),
            Term::Bound {
                depth: 1,
                index: 1,
                sort: Sort::ComptimeValue,
            },
        ])],
        primitive(P::Bool),
        2,
    );
    source.parameter_sorts = vec![Sort::Type, Sort::ComptimeValue];
    let domains = [
        primitive(P::Type),
        Term::Rigid {
            declaration: ids[0],
            sort: Sort::Type,
        },
    ];
    let local = Term::Bound {
        depth: 0,
        index: 0,
        sort: Sort::Type,
    };
    let actual = [Some(nominal(vec![primitive(P::Type), local.clone()]))];
    let mut context = type_resolution::ptc::Context::default();
    context.admit_nominal_constructor(head);
    let result = source
        .infer_declared_sparse_types_mode(
            &ids,
            &domains,
            &actual,
            None,
            None,
            &context,
            Budget::default(),
            false,
            &[(Sort::Type, Some(primitive(P::Type)))],
        )
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(result.type_arguments, vec![primitive(P::Type), local]);
    assert!(
        source
            .infer_declared_sparse_types_mode(
                &ids,
                &domains,
                &actual,
                None,
                None,
                &context,
                Budget::default(),
                false,
                &[]
            )
            .is_err()
    );
}

#[test]
fn dependent_value_contexts_follow_completed_domains_without_erasing_evidence() {
    use type_resolution::calls::InputContext as C;
    let ids = [
        DeclarationId {
            package: 503,
            local: 1,
        },
        DeclarationId {
            package: 503,
            local: 2,
        },
    ];
    let head = DeclarationId {
        package: 503,
        local: 3,
    };
    let nominal = |arguments| Term::Nominal {
        declaration: head,
        arguments,
    };
    let mut consumer = scheme(
        vec![nominal(vec![
            generic(0),
            Term::Bound {
                depth: 1,
                index: 1,
                sort: Sort::ComptimeValue,
            },
        ])],
        primitive(P::Bool),
        2,
    );
    consumer.parameter_sorts = vec![Sort::Type, Sort::ComptimeValue];
    let domains = [
        primitive(P::Type),
        Term::Rigid {
            declaration: ids[0],
            sort: Sort::Type,
        },
    ];
    let mut world = type_resolution::ptc::Context::default();
    world.admit_nominal_constructor(head);
    let pending = consumer
        .infer_declared_sparse_types_mode(
            &ids,
            &domains,
            &[None],
            None,
            None,
            &world,
            Budget::default(),
            false,
            &[],
        )
        .unwrap();
    let hint = pending.parameter_input_context(0).unwrap();
    assert!(matches!(&hint, C::Nominal {arguments, ..}
        if matches!(arguments.as_slice(), [C::Unknown, C::UnknownDependentValue])));
    assert!(pending.finish().is_err());

    let complete = nominal(vec![primitive(P::Type), primitive(P::Bool)]);
    let shapes = [
        (complete.clone(), hint.clone()),
        (
            Term::Optional(Box::new(complete.clone())),
            C::Optional(Box::new(hint.clone())),
        ),
        (
            Term::Tuple(vec![complete.clone()]),
            C::Tuple(vec![hint.clone()]),
        ),
        (
            Term::Record(vec![("item".into(), complete.clone())]),
            C::Record(vec![("item".into(), hint.clone())]),
        ),
    ];
    let producer = scheme(vec![generic(0)], generic(0), 1);
    for (ty, shape) in shapes {
        let mut candidate = producer
            .infer_partial_types_in_context(&[Some(ty.clone())], None, &world, Budget::default())
            .unwrap();
        assert!(
            candidate
                .constrain_result_context(
                    &shape,
                    Budget {
                        steps: 1,
                        ..Budget::default()
                    }
                )
                .is_err()
        );
        candidate
            .constrain_result_context(&shape, Budget::default())
            .unwrap();
        assert_eq!(candidate.finish().unwrap().result, ty);
    }
    // A known value is a constraint, even when another call has completed its
    // corresponding dependent input to Type. It is never weakened to a hole.
    let wrong = C::Nominal {
        declaration: head,
        arguments: vec![C::Known(primitive(P::Type)), C::Known(Term::Bool(true))],
    };
    let mut candidate = producer
        .infer_partial_types_in_context(&[Some(complete)], None, &world, Budget::default())
        .unwrap();
    assert!(
        candidate
            .constrain_result_context(&wrong, Budget::default())
            .and_then(|_| candidate.finish().map(|_| ()))
            .is_err()
    );
}

#[test]
fn missing_tuple_collection_domains_do_not_manufacture_values_or_poison_retry() {
    use type_resolution::{calls::InputContext as C, ptc::Context};
    let head = DeclarationId {
        package: 97,
        local: 1,
    };
    let list_head = DeclarationId {
        package: 97,
        local: 2,
    };
    let domain = Term::NormalForm {
        head: list_head,
        sort: Sort::Type,
        arguments: vec![primitive(P::Type)],
    };
    let mut world = Context::default();
    world.admit_tuple_head(head);
    world.admit_list_inference_head(list_head);
    let producer = scheme(vec![generic(0)], generic(0), 1);
    for fields in [vec![], vec![primitive(P::Bool)]] {
        let mut candidate = producer
            .infer_partial_types_in_context(&[None], None, &world, Budget::default())
            .unwrap();
        let mut context = C::NormalTuple {
            head,
            list_domain: None,
            fields: fields.iter().cloned().map(C::Known).collect(),
        };
        let failure = candidate
            .constrain_result_context(&context, Budget::default())
            .unwrap_err();
        assert!(
            failure
                .to_string()
                .contains("requires a declared collection domain")
        );
        assert_eq!(candidate.parameter_type(0).unwrap(), None);
        let C::NormalTuple { list_domain, .. } = &mut context else {
            unreachable!()
        };
        *list_domain = Some(domain.clone());
        candidate
            .constrain_result_context(&context, Budget::default())
            .unwrap();
        assert_eq!(
            candidate.finish().unwrap().result,
            Term::NormalForm {
                head,
                sort: Sort::Type,
                arguments: vec![Term::NominalValue {
                    ty: Box::new(domain.clone()),
                    variant: None,
                    fields,
                }],
            }
        );
    }
}

#[test]
fn repeated_value_constraints_share_traversal_fuel_and_preserve_failed_trials() {
    use type_resolution::{calls::Error, matching::MatchError};
    let mut source = scheme(vec![], primitive(P::Bool), 1);
    source.parameter_sorts = vec![Sort::ComptimeValue];
    let mut candidate = source
        .infer_partial_types(&[], None, Budget::default())
        .unwrap();
    let retained = Term::TupleValue(vec![Term::Bool(false); 64]);
    let mut different = retained.clone();
    let Term::TupleValue(fields) = &mut different else {
        unreachable!()
    };
    fields[63] = Term::Bool(true);
    candidate
        .constrain_type_argument(0, &retained, Budget::default())
        .unwrap();
    let mut cost = 10_000;
    nir::type_computations::charge_term(&retained, &mut cost).unwrap();
    cost = 10_000 - cost;
    // The first two payload checks fit; the relation traversal must consume
    // this same budget rather than receiving a hidden fresh allowance.
    for steps in 2 * cost..4 * cost {
        assert!(
            matches!(
                candidate.constrain_type_argument(
                    0,
                    &different,
                    Budget {
                        steps,
                        ..Budget::default()
                    }
                ),
                Err(Error::Match(MatchError::BudgetExhausted))
            ),
            "steps={steps}"
        );
        assert_eq!(candidate.type_argument(0).unwrap(), Some(retained.clone()));
    }
    assert!(matches!(
        candidate.constrain_type_argument(0, &different, Budget::default()),
        Err(Error::InvalidSignature)
    ));
    assert_eq!(candidate.type_argument(0).unwrap(), Some(retained.clone()));
    candidate
        .constrain_type_argument(0, &retained, Budget::default())
        .unwrap();
    assert_eq!(candidate.finish().unwrap().type_arguments, vec![retained]);
}

#[test]
fn runtime_dependency_clause_parameter_infers_and_checks_identity() {
    use type_resolution::calls::Error;
    use type_resolution::ptc::Context;
    let box_head = DeclarationId {
        package: 94,
        local: 1,
    };
    let alloc_ty = Term::Nominal {
        declaration: DeclarationId {
            package: 94,
            local: 2,
        },
        arguments: vec![],
    };
    let box_tpl = Term::Nominal {
        declaration: box_head,
        arguments: vec![
            generic(0),
            generic(1),
            Term::Bound {
                depth: 1,
                index: 2,
                sort: Sort::Runtime,
            },
        ],
    };
    let mut source = scheme(vec![box_tpl.clone(), box_tpl], primitive(P::Void), 3);
    source.parameter_sorts = vec![Sort::Type, Sort::Type, Sort::Runtime];

    let mut context = Context::default();
    context.admit_nominal_constructor(box_head);

    let rt_a = Term::Runtime(RuntimeId {
        instance: 4,
        local: 1,
    });
    let rt_b = Term::Runtime(RuntimeId {
        instance: 4,
        local: 2,
    });
    let box_with = |rt: Term| Term::Nominal {
        declaration: box_head,
        arguments: vec![primitive(P::I32), alloc_ty.clone(), rt],
    };

    let instance = source
        .infer_partial_types_in_context(
            &[Some(box_with(rt_a.clone())), Some(box_with(rt_a.clone()))],
            None,
            &context,
            Budget::default(),
        )
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(
        instance.type_arguments,
        vec![primitive(P::I32), alloc_ty.clone(), rt_a.clone()]
    );

    let mismatch = source
        .infer_partial_types_in_context(
            &[Some(box_with(rt_a.clone())), Some(box_with(rt_b.clone()))],
            None,
            &context,
            Budget::default(),
        )
        .unwrap()
        .finish();
    assert!(mismatch.is_err());

    let mut direct = source
        .infer_partial_types_in_context(&[None, None], None, &context, Budget::default())
        .unwrap();
    direct
        .constrain_type_argument(2, &rt_a, Budget::default())
        .unwrap();
    assert!(matches!(
        direct.constrain_type_argument(2, &rt_b, Budget::default()),
        Err(Error::InvalidSignature)
    ));
    direct
        .constrain_type_argument(2, &rt_a, Budget::default())
        .unwrap();
    assert_eq!(direct.type_argument(2).unwrap(), Some(rt_a));
}
