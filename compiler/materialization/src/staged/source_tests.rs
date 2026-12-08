use super::*;
use std::sync::Arc;

fn source() -> n::Package {
    let boolean = Term::Primitive(nir::Primitive::Bool);
    n::Package {
        quote_templates: vec![n::Function {
            interface: nir::program::FunctionDeclaration {
                source: nir::program::SourceRange { start: 0, end: 0 },
                declaration: Id {
                    package: 1,
                    local: 1,
                },
                name: "retained".into(),
                phase: n::FunctionPhase::Runtime,
                inline: false,
                pure: true,
                is_unsafe: false,
                type_parameters: vec![],
                requirements: vec![n::TypePredicate::Bool(false)],
                capabilities: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                parameters: vec![],
                env_parameters: vec![],
                defaults: vec![],
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(boolean.clone()),
                },
            },
            body: n::Expr {
                source: n::SourceRange { start: 0, end: 1 },
                ty: boolean,
                kind: K::Literal(n::Literal::Bool(true)),
            },
            runtime_deliveries: Default::default(),
        }]
        .into(),
        ..Default::default()
    }
}

#[test]
fn retained_source_shares_ownership_without_promoting_templates() {
    let package = Arc::new(source());
    let weak = Arc::downgrade(&package);
    let owner = DeclarationSnapshot::new(package.clone());
    assert!(Snapshot::capture(DeclarationSource::Snapshot(&owner), &mut 0).is_err());
    let mut fuel = 1;
    let retained = Snapshot::capture(DeclarationSource::Snapshot(&owner), &mut fuel).unwrap();
    assert_eq!(fuel, 0);
    assert!(Arc::ptr_eq(retained.source.package(), &package));
    assert!(retained.source.package().functions.is_empty());
    assert_eq!(
        retained.source.package().quote_templates,
        package.quote_templates
    );
    drop(owner);
    drop(package);
    assert!(weak.upgrade().is_some());
    drop(retained);
    assert!(weak.upgrade().is_none());
}

#[test]
fn capture_copies_borrowed_declarations_and_reuses_an_owned_world() {
    let mut package = source();
    let before = package.clone();
    let retained = Snapshot::capture(DeclarationSource::Borrowed(&package), &mut 10_000).unwrap();
    assert_eq!(retained.source.package().as_ref(), &package);
    assert!(!std::ptr::eq(retained.source.package().as_ref(), &package));
    assert_eq!(package, before);

    package.dispatch_instances.push(n::DispatchInstance {
        interface: Id {
            package: 1,
            local: 2,
        },
        interface_arguments: vec![],
        subject: Term::Primitive(nir::Primitive::Bool),
        implementation: Id {
            package: 1,
            local: 3,
        },
        arguments: vec![],
        methods: vec![],
        associated: vec![],
        associated_initializers: vec![],
    });
    let owner = DeclarationSnapshot::new(Arc::new(package));
    let mut fuel = 1;
    let captured = Snapshot::capture(DeclarationSource::Snapshot(&owner), &mut fuel).unwrap();
    assert_eq!(fuel, 0);
    assert!(Arc::ptr_eq(captured.source.package(), owner.package()));
    assert_eq!(owner.package().dispatch_instances.len(), 1);
    let copied =
        Snapshot::capture(DeclarationSource::Borrowed(owner.package()), &mut 10_000).unwrap();
    assert!(copied.source.package().dispatch_instances.is_empty());
    assert_eq!(
        captured.source.package().quote_templates,
        copied.source.package().quote_templates
    );
}

#[test]
fn borrowed_capture_meters_unrelated_declarations_without_penalizing_shared_owners() {
    let mut package = source();
    package.structs.push(n::Struct {
        declaration: Id {
            package: 1,
            local: 9,
        },
        name: "Metadata".into(),
        type_parameters: vec![],
        parameter_types: vec![],
        requirements: vec![],
        capabilities: vec![],
        fields: vec![("field".repeat(1000), Term::Primitive(nir::Primitive::Bool))],
        packed: nir::program::PackedMode::None,
    });
    let before = package.clone();
    let failure = Snapshot::capture(DeclarationSource::Borrowed(&package), &mut 100)
        .err()
        .expect("the copy includes unused declaration metadata");
    assert_eq!(failure, nir::copy_budget::CopyBudgetExhausted::Steps);
    assert_eq!(package, before);
    let copied = Snapshot::capture(DeclarationSource::Borrowed(&package), &mut 10_000).unwrap();
    assert_eq!(copied.source.package().as_ref(), &package);
    let owner = DeclarationSnapshot::new(Arc::new(package));
    let retained = Snapshot::capture(DeclarationSource::Snapshot(&owner), &mut 1).unwrap();
    assert!(Arc::ptr_eq(owner.package(), retained.source.package()));
}

#[test]
fn staged_memo_canonicalizes_alpha_locals_and_source_ranges() {
    let boolean = Term::Primitive(nir::Primitive::Bool);
    let void = Term::Primitive(nir::Primitive::Void);
    let make_block = |owner: u32, index: u32, start: u32| {
        let local = n::LocalId { owner, index };
        n::Expr {
            source: n::SourceRange {
                start,
                end: start + 10,
            },
            ty: boolean.clone(),
            kind: K::Block {
                statements: vec![n::Expr {
                    source: n::SourceRange {
                        start: start + 1,
                        end: start + 5,
                    },
                    ty: void.clone(),
                    kind: K::Let {
                        binding: local,
                        value: Box::new(n::Expr {
                            source: n::SourceRange {
                                start: start + 2,
                                end: start + 4,
                            },
                            ty: boolean.clone(),
                            kind: K::Literal(n::Literal::Bool(true)),
                        }),
                    },
                }],
                result: Some(Box::new(n::Expr {
                    source: n::SourceRange {
                        start: start + 6,
                        end: start + 9,
                    },
                    ty: boolean.clone(),
                    kind: K::Local(local),
                })),
            },
        }
    };

    let a = make_block(1, 42, 100);
    let b = make_block(9, 7, 500);
    let key_a = canonicalize_expr_for_memo(&a).expect("closed block should canonicalize");
    let key_b = canonicalize_expr_for_memo(&b).expect("alpha-equivalent block should canonicalize");
    assert_eq!(key_a, key_b);

    // Free local must never be memoized.
    let free_local = n::Expr {
        source: n::SourceRange { start: 0, end: 1 },
        ty: boolean.clone(),
        kind: K::Local(n::LocalId { owner: 1, index: 0 }),
    };
    assert!(canonicalize_expr_for_memo(&free_local).is_none());

    // Source restamping updates root and child nodes.
    let mut stamped = n::Expr {
        source: n::SourceRange { start: 1, end: 2 },
        ty: Term::Optional(Box::new(boolean.clone())),
        kind: K::OptionalPresent(Box::new(n::Expr {
            source: n::SourceRange { start: 3, end: 4 },
            ty: boolean,
            kind: K::Literal(n::Literal::Bool(false)),
        })),
    };
    let target = n::SourceRange {
        start: 77,
        end: 88,
    };
    restamp_expr_source(&mut stamped, target);
    assert_eq!(stamped.source, target);
    if let K::OptionalPresent(inner) = &stamped.kind {
        assert_eq!(inner.source, target);
    } else {
        panic!("expected OptionalPresent");
    }
}
