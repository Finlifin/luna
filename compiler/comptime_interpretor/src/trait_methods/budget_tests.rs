use super::*;
use nir::program::{MethodContract, Trait, TraitPhase};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn id(local: u32) -> DeclarationId {
    DeclarationId { package: 96, local }
}

#[test]
fn method_host_unwind_and_refill_cannot_leave_budget_or_selection() {
    let signature = Term::ComptimeFunction(Box::new(Term::Function {
        parameters: vec![],
        result: Box::new(Term::Primitive(Primitive::Bool)),
    }));
    let package = Package {
        traits: vec![Trait {
            declaration: id(1),
            self_parameter: id(2),
            name: "Predicate".into(),
            comptime_only: true,
            type_parameters: vec![],
            parameter_types: vec![],
            requirements: vec![],
            capabilities: vec![],
            parents: vec![],
            associated: vec![],
            methods: vec![MethodContract {
                source: nir::program::SourceRange { start: 0, end: 0 },
                declaration: id(3),
                name: "accept".into(),
                phase: TraitPhase::Comptime,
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
                signature: signature.clone().into(),
                requirements: vec![],
                default: None,
            }],
        }]
        .into(),
        ..Default::default()
    };
    let source = SourceRange { start: 1, end: 2 };
    let subject = Term::Primitive(Primitive::Bool);
    for unwinds in [false, true] {
        let calls = std::cell::Cell::new(0);
        let resolver = |_: &Expr, fuel: &mut u64| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                *fuel = u64::MAX;
                if unwinds {
                    panic!("method host interrupted");
                }
            } else {
                *fuel -= 1;
            }
            Err(Error {
                kind: ErrorKind::UnmaterializedDispatch,
                source: Some(source),
            })
        };
        let mut vm = Interpreter::for_comptime(&package, Budget::default())
            .unwrap()
            .with_method_resolver(&resolver);
        let select = |vm: &mut Interpreter<'_>| {
            vm.select_trait_method(
                View {
                    interface: id(1),
                    interface_arguments: &[],
                    subject: &subject,
                    member: id(3),
                    method_arguments: &[],
                    output: &signature,
                    source,
                },
                true,
            )
            .map(|_| ())
        };
        let result = catch_unwind(AssertUnwindSafe(|| select(&mut vm)));
        if unwinds {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap().unwrap_err().kind, ErrorKind::StepsExhausted);
        }
        assert_eq!(vm.remaining_steps(), 0);
        assert!(vm.resolved_method_bodies.is_empty());
        assert_eq!(calls.get(), 1);
        vm.budget.steps = Budget::default().steps;
        assert_eq!(
            select(&mut vm).unwrap_err().kind,
            ErrorKind::UnmaterializedDispatch
        );
        assert_eq!(calls.get(), 2);
        assert!(vm.remaining_steps() < Budget::default().steps);
        assert!(vm.resolved_method_bodies.is_empty());
    }
}

#[test]
fn first_class_trait_method_preserves_open_ordinary_contract_bounds_and_rejects_invalid_bounds() {
    use nir::program::{
        FunctionPhase, Implementation, ImplementationPhases, MethodInstance, TraitRequirement,
        TypePredicate,
    };
    let inner_signature = Term::Function {
        parameters: vec![nir::Parameter {
            sort: nir::Sort::Type,
            ty: Term::Primitive(Primitive::Type),
        }],
        result: Box::new(Term::Primitive(Primitive::Bool)),
    };
    let signature = Term::ComptimeFunction(Box::new(inner_signature.clone()));
    let bound = |index| Term::Bound {
        depth: 0,
        index,
        sort: nir::Sort::Type,
    };
    let make_package = |requirement_bound_index: usize| {
        let mut package = Package {
            traits: vec![Trait {
                declaration: id(1),
                self_parameter: id(2),
                name: "Picker".into(),
                comptime_only: true,
                type_parameters: vec![],
                parameter_types: vec![],
                requirements: vec![],
                capabilities: vec![],
                parents: vec![],
                associated: vec![],
                methods: vec![MethodContract {
                    source: SourceRange { start: 0, end: 0 },
                    declaration: id(3),
                    name: "pick".into(),
                    phase: TraitPhase::Comptime,
                    is_quote: false,
                    is_optional: false,
                    pure: false,
                    is_unsafe: false,
                    is_spec: false,
                    type_arguments: vec![],
                    type_parameters: vec![],
                    capabilities: vec![TraitRequirement {
                        interface: id(1),
                        interface_arguments: vec![],
                        subject: bound(0),
                    }],
                    program: Default::default(),
                    parameter_bindings: vec![LocalId {
                        owner: 96,
                        index: 1,
                    }],
                    by_value_receiver: false,
                    by_reference_receiver: false,
                    signature: signature.clone().into(),
                    requirements: vec![TypePredicate::Equal(
                        bound(requirement_bound_index),
                        Term::Primitive(Primitive::Bool),
                    )],
                    default: None,
                }],
            }]
            .into(),
            implementations: vec![Implementation {
                declaration: id(4),
                interface: Some(id(1)),
                subject: Term::Primitive(Primitive::Bool),
                interface_arguments: vec![],
                type_parameters: vec![],
                parameter_types: vec![],
                requirements: vec![],
                capabilities: vec![],
                methods: vec![("pick".into(), id(10))],
                associated: vec![],
                associated_initializers: vec![],
                phases: ImplementationPhases {
                    runtime: false,
                    comptime: true,
                },
            }]
            .into(),
            functions: vec![nir::program::Function {
                interface: nir::program::FunctionDeclaration {
                    source: SourceRange { start: 0, end: 0 },
                    declaration: id(10),
                    name: "pick_impl".into(),
                    phase: FunctionPhase::Comptime,
                    inline: false,
                    pure: false,
                    is_unsafe: false,
                    type_parameters: vec![],
                    parameters: vec![LocalId {
                        owner: 96,
                        index: 0,
                    }],
                    env_parameters: vec![],
                    signature: inner_signature.clone(),
                    defaults: vec![],
                    preconditions: vec![],
                    postconditions: vec![],
                    outcomes: None,
                    result_reachability: vec![],
                    requirements: vec![TypePredicate::Equal(
                        bound(0),
                        Term::Primitive(Primitive::Bool),
                    )],
                    capabilities: vec![TraitRequirement {
                        interface: id(1),
                        interface_arguments: vec![],
                        subject: bound(0),
                    }],
                    result_binding: None,
                    result_type_binder: None,
                    result_guarantees: vec![],
                    entry_snapshots: vec![],
                },
                body: Expr {
                    source: SourceRange { start: 0, end: 0 },
                    ty: Term::Primitive(Primitive::Bool),
                    kind: nir::program::ExprKind::Literal(nir::program::Literal::Bool(true)),
                },
                runtime_deliveries: Default::default(),
            }]
            .into(),
            ..Default::default()
        };
        package
            .dispatch_instances
            .push(nir::program::DispatchInstance {
                interface: id(1),
                subject: Term::Primitive(Primitive::Bool),
                interface_arguments: vec![],
                implementation: id(4),
                arguments: vec![],
                methods: vec![MethodInstance {
                    member: id(3),
                    body: id(10),
                    arguments: vec![],
                    method_arguments: vec![],
                }],
                associated: vec![],
                associated_initializers: vec![],
            });
        package
    };

    let source = SourceRange { start: 1, end: 2 };
    let subject = Term::Primitive(Primitive::Bool);
    let view = View {
        interface: id(1),
        interface_arguments: &[],
        subject: &subject,
        member: id(3),
        method_arguments: &[],
        output: &signature,
        source,
    };

    let valid_package = make_package(0);
    let mut vm = Interpreter::for_comptime(&valid_package, Budget::default()).unwrap();
    let prepared = vm.prepare_trait_method(view, false, false).unwrap();
    assert!(matches!(
        prepared,
        Preparation::Ready(Selection::Function { declaration, .. }) if declaration == id(10)
    ));

    let invalid_package = make_package(1);
    let mut vm = Interpreter::for_comptime(&invalid_package, Budget::default()).unwrap();
    let err = vm
        .prepare_trait_method(view, false, false)
        .err()
        .expect("out-of-scope bound in method contract must fail");
    assert_eq!(err.kind, ErrorKind::Type, "{err:?}");
}
