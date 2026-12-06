use super::*;
use nir::program::{Function, FunctionPhase, Struct};

fn id(local: u32) -> DeclarationId {
    DeclarationId { package: 81, local }
}

fn boolean() -> Term {
    Term::Primitive(Primitive::Bool)
}

fn ty(local: u32) -> Term {
    Term::Nominal {
        declaration: id(local),
        arguments: vec![],
    }
}

fn structure(local: u32, fields: Vec<(&str, Term)>) -> Struct {
    Struct {
        declaration: id(local),
        name: format!("Generated{local}"),
        type_parameters: vec![],
        parameter_types: vec![],
        capabilities: vec![],
        requirements: vec![],
        fields: fields
            .into_iter()
            .map(|(name, ty)| (name.into(), ty))
            .collect(),
        packed: nir::program::PackedMode::None,
    }
}

fn package() -> Package {
    let binding = LocalId { owner: 1, index: 0 };
    Package {
        structs: vec![structure(10, vec![("flag", boolean())])].into(),
        functions: vec![Function {
            interface: nir::program::FunctionDeclaration {
                source: nir::program::SourceRange { start: 0, end: 0 },
                declaration: id(1),
                name: "read".into(),
                phase: FunctionPhase::Comptime,
                inline: false,
                pure: false,
                is_unsafe: false,
                type_parameters: vec![],
                requirements: vec![],
                capabilities: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                parameters: vec![binding],
                env_parameters: vec![],
                defaults: vec![],
                signature: Term::Function {
                    parameters: vec![nir::Parameter {
                        sort: nir::Sort::Runtime,
                        ty: boolean(),
                    }],
                    result: Box::new(boolean()),
                },
            },
            body: Expr {
                source: SourceRange { start: 1, end: 2 },
                ty: boolean(),
                kind: K::Local(binding),
            },
            runtime_deliveries: Default::default(),
        }]
        .into(),
        ..Default::default()
    }
}

#[test]
fn install_retains_existing_calls_storage_and_events_and_admits_forward_pointer_fields() {
    let package = package();
    let definitions = [
        structure(20, vec![("next", Term::Pointer(Box::new(ty(21))))]),
        structure(
            21,
            vec![
                ("previous", Term::Pointer(Box::new(ty(20)))),
                ("flag", boolean()),
            ],
        ),
    ];
    let later = [structure(22, vec![("entry", ty(20))])];
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let storage = memory::Storage::new(Value::Bool(true));
    let reference = ValueReference::from_storage(storage.clone());
    assert_eq!(
        vm.invoke(id(1), vec![Value::ComptimeReference(reference.clone())])
            .unwrap(),
        Value::Bool(true)
    );
    let events = vm.events().to_vec();
    let before = vm.remaining_steps();
    vm.install_generated_structs(&definitions).unwrap();
    assert!(vm.remaining_steps() < before);
    assert_eq!(vm.events(), events);
    assert_eq!(
        vm.invoke(id(1), vec![Value::ComptimeReference(reference.clone())])
            .unwrap(),
        Value::Bool(true)
    );
    assert_eq!(storage.read().unwrap(), Value::Bool(true));
    assert_eq!(
        vm.reflect_struct(&ty(20)).unwrap().fields[0].ty,
        Term::Pointer(Box::new(ty(21)))
    );
    assert_eq!(vm.reflect_struct(&ty(10)).unwrap().fields[0].ty, boolean());
    vm.install_generated_structs(&later).unwrap();
    assert_eq!(vm.reflect_struct(&ty(22)).unwrap().fields[0].ty, ty(20));
}

#[test]
fn failed_batches_preserve_the_old_catalog_and_allow_corrected_retry() {
    let package = package();
    let invalid = [
        structure(20, vec![("flag", boolean())]),
        structure(21, vec![("unknown", ty(99))]),
    ];
    let repaired = [
        structure(20, vec![("flag", boolean())]),
        structure(21, vec![("known", ty(20))]),
    ];
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let before = vm.remaining_steps();
    assert!(vm.install_generated_structs(&invalid).is_err());
    assert!(vm.remaining_steps() < before);
    assert!(vm.reflect_struct(&ty(20)).is_err());
    assert!(vm.reflect_struct(&ty(21)).is_err());
    assert!(vm.reflect_struct(&ty(10)).is_ok());
    vm.install_generated_structs(&repaired).unwrap();
    assert!(vm.reflect_struct(&ty(20)).is_ok());
    assert!(vm.reflect_struct(&ty(21)).is_ok());
}

#[test]
fn collisions_open_inputs_and_duplicate_fields_never_replace_published_identity() {
    let package = package();
    let mut generic = structure(20, vec![]);
    generic.type_parameters.push(id(100));
    let batches = [
        vec![structure(10, vec![])],
        vec![structure(1, vec![])],
        vec![structure(20, vec![]), structure(20, vec![])],
        vec![generic],
        vec![structure(
            20,
            vec![("same", boolean()), ("same", boolean())],
        )],
        vec![structure(20, vec![("value", Term::Bool(true))])],
        vec![structure(
            20,
            vec![(
                "open",
                Term::Rigid {
                    declaration: id(100),
                    sort: nir::Sort::Type,
                },
            )],
        )],
    ];
    for batch in &batches {
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        assert!(vm.install_generated_structs(batch).is_err());
        assert_eq!(vm.reflect_struct(&ty(10)).unwrap().fields.len(), 1);
        assert!(vm.reflect_struct(&ty(20)).is_err());
    }
}

#[test]
fn exhausted_installation_and_solver_unwind_keep_the_old_world() {
    let package = package();
    let definitions = [
        structure(20, vec![("flag", boolean())]),
        structure(21, vec![("known", ty(20))]),
    ];
    let mut observed_failure = false;
    let mut observed_success = false;
    for steps in 1..256 {
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        vm.budget.steps = steps;
        let success = vm.install_generated_structs(&definitions).is_ok();
        observed_failure |= !success;
        observed_success |= success;
        assert!(vm.remaining_steps() <= steps);
        assert_eq!(vm.structs.contains_key(&id(20)), success);
        assert_eq!(vm.structs.contains_key(&id(21)), success);
        vm.budget.steps = 100_000;
        if !success {
            vm.install_generated_structs(&definitions).unwrap();
        }
        assert!(vm.reflect_struct(&ty(21)).is_ok());
    }
    assert!(observed_failure && observed_success);
    let mut conditional = definitions.clone();
    conditional[1]
        .requirements
        .push(nir::program::TypePredicate::Equal(
            boolean(),
            Term::Primitive(Primitive::Char),
        ));
    let solver =
        |_: &nir::program::TypePredicate| -> ContractOutcome { panic!("host solver aborted") };
    let mut vm = Interpreter::for_comptime(&package, Budget::default())
        .unwrap()
        .with_type_solver(&solver);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        vm.install_generated_structs(&conditional)
    }));
    assert!(result.is_err());
    assert!(!vm.structs.contains_key(&id(20)));
    assert!(!vm.structs.contains_key(&id(21)));
    assert!(vm.structs.contains_key(&id(10)));
    let mut runtime = Interpreter::new(&package, Budget::default()).unwrap();
    assert_eq!(
        runtime
            .install_generated_structs(&definitions)
            .unwrap_err()
            .kind,
        ErrorKind::PhaseMismatch
    );
}

#[test]
fn empty_structs_still_check_formation_and_large_contract_preflight() {
    let package = package();
    let mut rejected = structure(20, vec![]);
    rejected
        .requirements
        .push(nir::program::TypePredicate::Bool(false));
    let rejected = [rejected];
    let mut large = structure(20, vec![]);
    large.requirements.push(nir::program::TypePredicate::And(
        vec![nir::program::TypePredicate::Bool(true); 2000],
    ));
    let large = [large];
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    assert_eq!(
        vm.install_generated_structs(&rejected).unwrap_err().kind,
        ErrorKind::TypeContractRejected
    );
    assert!(!vm.structs.contains_key(&id(20)));
    vm.budget.steps = 128;
    assert_eq!(
        vm.install_generated_structs(&large).unwrap_err().kind,
        ErrorKind::StepsExhausted
    );
    assert!(!vm.structs.contains_key(&id(20)));
    assert!(vm.structs.contains_key(&id(10)));
}

#[test]
fn a_small_install_does_not_recharge_the_existing_struct_catalog() {
    let added = [structure(10_000, vec![("flag", boolean())])];
    let mut costs = Vec::new();
    for count in [1, 4096] {
        let package = Package {
            structs: (1..=count)
                .map(|local| structure(local, vec![("flag", boolean())]))
                .collect(),
            ..Default::default()
        };
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let before = vm.remaining_steps();
        vm.install_generated_structs(&added).unwrap();
        costs.push(before - vm.remaining_steps());
        assert_eq!(vm.structs.len(), count as usize + 1);
        assert!(vm.reflect_struct(&ty(count)).is_ok());
    }
    assert!(
        costs[0] > 0 && costs[1] <= costs[0] + 32,
        "installation costs: {costs:?}"
    );
}

#[test]
fn repeated_installation_and_late_failure_preserve_prior_batches_with_a_bounded_allowance() {
    let package = Package {
        structs: (1..=4096)
            .map(|local| structure(local, vec![("flag", boolean())]))
            .collect(),
        ..Default::default()
    };
    let additions: Vec<_> = (10_000..10_128)
        .map(|local| structure(local, vec![("flag", boolean())]))
        .collect();
    let failed = [
        structure(20_000, vec![("previous", ty(10_127))]),
        structure(20_001, vec![("unknown", ty(99_999))]),
    ];
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    vm.budget.steps = 10_000;
    for definition in &additions {
        vm.install_generated_structs(std::slice::from_ref(definition))
            .unwrap();
    }
    let count = vm.structs.len();
    assert_eq!(count, 4096 + additions.len());
    assert!(vm.install_generated_structs(&failed).is_err());
    assert_eq!(vm.structs.len(), count);
    assert!(!vm.structs.contains_key(&id(20_000)));
    assert!(!vm.structs.contains_key(&id(20_001)));
    assert!(vm.reflect_struct(&ty(1)).is_ok());
    assert!(vm.reflect_struct(&ty(10_000)).is_ok());
    assert!(vm.reflect_struct(&ty(10_127)).is_ok());
}

#[test]
fn publisher_commit_is_called_once_after_admission_and_failure_uninstalls_the_batch() {
    let package = package();
    let definitions = [structure(20, vec![("flag", boolean())])];
    let invalid = [structure(21, vec![("unknown", ty(99))])];
    let calls = std::cell::Cell::new(0);
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let rejected = vm.install_generated_structs_with(&invalid, || {
        calls.set(calls.get() + 1);
        Ok::<_, &str>(())
    });
    assert!(matches!(
        rejected,
        Err(StructPublicationError::Admission(_))
    ));
    assert_eq!(calls.get(), 0);
    let rejected = vm.install_generated_structs_with(&definitions, || {
        calls.set(calls.get() + 1);
        Err::<(), _>("publisher\n\"rejected")
    });
    assert!(matches!(rejected, Err(StructPublicationError::Commit(_))));
    assert!(
        rejected
            .unwrap_err()
            .to_string()
            .contains("publisher\\n\\\"rejected")
    );
    assert_eq!(calls.get(), 1);
    assert!(!vm.structs.contains_key(&id(20)));
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        vm.install_generated_structs_with(&definitions, || -> Result<(), ()> {
            calls.set(calls.get() + 1);
            panic!("publisher failed");
        })
    }));
    assert!(panic.is_err());
    assert_eq!(calls.get(), 2);
    assert!(!vm.structs.contains_key(&id(20)));
    let receipt = vm
        .install_generated_structs_with(&definitions, || {
            calls.set(calls.get() + 1);
            Ok::<_, ()>(37)
        })
        .unwrap();
    assert_eq!(receipt, 37);
    assert_eq!(calls.get(), 3);
    assert!(vm.reflect_struct(&ty(20)).is_ok());
    assert!(vm.reflect_struct(&ty(10)).is_ok());
}

#[test]
fn owned_publication_retains_dynamic_batches_and_releases_them_with_the_vm() {
    let package = package();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let first = {
        let definitions: Arc<[Struct]> = vec![
            structure(20, vec![("next", Term::Pointer(Box::new(ty(21))))]),
            structure(21, vec![("flag", boolean())]),
        ]
        .into();
        let witness = Arc::downgrade(&definitions);
        vm.install_owned_generated_structs_with(definitions, || Ok::<_, ()>(()))
            .unwrap();
        witness
    };
    assert!(first.upgrade().is_some());
    assert_eq!(
        vm.reflect_struct(&ty(20)).unwrap().fields[0].ty,
        Term::Pointer(Box::new(ty(21)))
    );
    let second = {
        let definitions: Arc<[Struct]> = vec![structure(22, vec![("prior", ty(21))])].into();
        let witness = Arc::downgrade(&definitions);
        vm.install_owned_generated_structs_with(definitions, || Ok::<_, ()>(()))
            .unwrap();
        witness
    };
    assert_eq!(vm.reflect_struct(&ty(22)).unwrap().fields[0].ty, ty(21));
    assert!(vm.reflect_struct(&ty(10)).is_ok());
    drop(vm);
    assert!(first.upgrade().is_none());
    assert!(second.upgrade().is_none());
}

#[test]
fn owned_publication_releases_rejected_batches_and_keeps_previous_types() {
    let package = package();
    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
    let calls = std::cell::Cell::new(0);
    for failure in 0..3 {
        let definitions: Arc<[Struct]> = vec![structure(
            20,
            vec![("flag", if failure == 0 { ty(99) } else { boolean() })],
        )]
        .into();
        let witness = Arc::downgrade(&definitions);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            vm.install_owned_generated_structs_with(definitions, || -> Result<(), &str> {
                calls.set(calls.get() + 1);
                if failure == 2 {
                    panic!("publisher failed")
                }
                Err("publisher rejected")
            })
        }));
        match failure {
            0 => assert!(matches!(
                outcome,
                Ok(Err(StructPublicationError::Admission(_)))
            )),
            1 => assert!(matches!(
                outcome,
                Ok(Err(StructPublicationError::Commit(_)))
            )),
            _ => assert!(outcome.is_err()),
        }
        assert!(witness.upgrade().is_none());
        assert!(!vm.structs.contains_key(&id(20)));
        assert!(vm.reflect_struct(&ty(10)).is_ok());
    }
    assert_eq!(calls.get(), 2);
    vm.install_owned_generated_structs_with(
        vec![structure(20, vec![("flag", boolean())])].into(),
        || Ok::<_, ()>(()),
    )
    .unwrap();
    assert!(vm.reflect_struct(&ty(20)).is_ok());
}

#[test]
fn source_session_shares_layouts_but_isolates_generated_struct_publication() {
    let package = Arc::new(package());
    let mut session = CodeSession::new(package.clone());
    let mut first =
        Interpreter::for_comptime_in_session(&package, &mut session, &mut Budget::default())
            .unwrap();
    let base = first.structs.base.clone();
    assert!(std::ptr::eq(
        &**first.structs.get(&id(10)).unwrap(),
        &package.structs[0]
    ));
    first
        .install_owned_generated_structs_with(
            vec![structure(20, vec![("flag", boolean())])].into(),
            || Ok::<_, ()>(()),
        )
        .unwrap();
    assert!(first.reflect_struct(&ty(20)).is_ok());
    let mut next =
        Interpreter::for_comptime_in_session(&package, &mut session, &mut Budget::default())
            .unwrap();
    assert!(Arc::ptr_eq(&base, &next.structs.base));
    assert!(next.reflect_struct(&ty(20)).is_err());
    assert!(
        next.install_owned_generated_structs_with(vec![structure(21, vec![])].into(), || Err::<
            (),
            _,
        >(
            "publisher rejected"
        ),)
            .is_err()
    );
    assert!(!next.structs.contains_key(&id(21)));
    assert_eq!(next.reflect_struct(&ty(10)).unwrap().fields.len(), 1);
    assert!(
        next.install_owned_generated_structs_with(
            vec![structure(10, vec![])].into(),
            || Ok::<_, ()>(()),
        )
        .is_err()
    );
    assert_eq!(next.reflect_struct(&ty(10)).unwrap().fields.len(), 1);
}
