use nir::program::{Implementation, ImplementationPhases, Package};
use nir::{DeclarationId, ImplSlotKey, ImplTypeHead, Primitive, Sort, Term};
use ptc::{Budget, Context};
use type_resolution::implementation::{ImplementationHead, Index, TypeAssessment};

fn decl(package: u64, local: u32) -> DeclarationId {
    DeclarationId { package, local }
}

fn nominal(id: DeclarationId) -> Term {
    Term::Nominal {
        declaration: id,
        arguments: vec![],
    }
}

fn rigid(id: DeclarationId) -> Term {
    Term::Rigid {
        declaration: id,
        sort: Sort::Type,
    }
}

fn head(
    declaration: DeclarationId,
    interface: DeclarationId,
    subject: Term,
    type_parameters: Vec<DeclarationId>,
) -> ImplementationHead {
    ImplementationHead {
        parameter_types: vec![],
        type_parameters,
        requirements: vec![],
        declaration,
        interface: Some(interface),
        interface_arguments: vec![],
        subject,
    }
}

#[test]
fn sharded_impl_slot_and_blanket_lookup_avoids_scanning_unrelated_slots() {
    let trait_id = decl(1, 1);
    let mut index = Index::default();

    // Populate 64 distinct nominal types for the same trait so an unsharded
    // scan of all trait impls would blow through a tight budget.
    let target_type = decl(1, 100);
    let target_impl = decl(1, 1000);
    for i in 0..64u32 {
        let ty_id = decl(1, 100 + i);
        let impl_id = decl(1, 1000 + i);
        index
            .insert(
                head(impl_id, trait_id, nominal(ty_id), vec![]),
                Budget::default(),
            )
            .unwrap();
    }

    // Add one blanket impl for the trait.
    let blanket_param = decl(1, 5000);
    let blanket_impl = decl(1, 2000);
    index
        .insert(
            head(
                blanket_impl,
                trait_id,
                rigid(blanket_param),
                vec![blanket_param],
            ),
            Budget::default(),
        )
        .unwrap();

    let target_slot = ImplSlotKey::new(trait_id, ImplTypeHead::Nominal(target_type));
    assert_eq!(index.slot_declarations(target_slot), vec![target_impl]);
    assert_eq!(index.blanket_declarations(trait_id), vec![blanket_impl]);
    assert_eq!(index.slots().len(), 64);
    assert_eq!(index.blankets().get(&trait_id).map(Vec::len), Some(1));

    // Sharded candidate lookup touches only `slots[target_slot]` + `blankets[trait_id]`,
    // NOT the other 63 concrete slots of `trait_id`.
    let mut tight_budget = Budget {
        steps: 40,
        ..Budget::default()
    };
    let candidates = index
        .candidates_metered(
            Some(trait_id),
            &[],
            &nominal(target_type),
            &mut tight_budget,
        )
        .expect("sharded lookup should fit in tight budget");
    let spent = 40 - tight_budget.steps;
    assert!(
        spent < 25,
        "expected O(1) sharded slot lookup without scanning 63 unrelated slots, spent {spent}"
    );
    assert_eq!(candidates.declarations(), &[target_impl, blanket_impl]);
}

#[test]
fn slot_and_blanket_fingerprints_are_header_only_and_order_independent() {
    let trait_id = decl(2, 1);
    let ty_a = decl(2, 10);
    let ty_b = decl(2, 11);
    let impl_a = decl(2, 100);
    let impl_b = decl(2, 101);
    let blanket_param = decl(2, 500);
    let blanket_impl = decl(2, 102);

    let slot_a = ImplSlotKey::new(trait_id, ImplTypeHead::Nominal(ty_a));
    let slot_b = ImplSlotKey::new(trait_id, ImplTypeHead::Nominal(ty_b));
    let blanket_slot = ImplSlotKey::new(trait_id, ImplTypeHead::Blanket);

    // Index 1: insert A, then B, then blanket.
    let mut index_1 = Index::default();
    index_1
        .insert(
            head(impl_a, trait_id, nominal(ty_a), vec![]),
            Budget::default(),
        )
        .unwrap();
    index_1
        .insert(
            head(impl_b, trait_id, nominal(ty_b), vec![]),
            Budget::default(),
        )
        .unwrap();
    index_1
        .insert(
            head(
                blanket_impl,
                trait_id,
                rigid(blanket_param),
                vec![blanket_param],
            ),
            Budget::default(),
        )
        .unwrap();

    // Index 2: insert in reverse order (simulating unchanged headers / edited method bodies).
    let mut index_2 = Index::default();
    index_2
        .insert(
            head(
                blanket_impl,
                trait_id,
                rigid(blanket_param),
                vec![blanket_param],
            ),
            Budget::default(),
        )
        .unwrap();
    index_2
        .insert(
            head(impl_b, trait_id, nominal(ty_b), vec![]),
            Budget::default(),
        )
        .unwrap();
    index_2
        .insert(
            head(impl_a, trait_id, nominal(ty_a), vec![]),
            Budget::default(),
        )
        .unwrap();

    // Slot and blanket fingerprints match identically across orderings and body edits.
    assert_eq!(
        index_1.slot_fingerprint(slot_a),
        index_2.slot_fingerprint(slot_a)
    );
    assert_eq!(
        index_1.slot_fingerprint(slot_b),
        index_2.slot_fingerprint(slot_b)
    );
    assert_eq!(
        index_1.blanket_fingerprint(trait_id),
        index_2.blanket_fingerprint(trait_id)
    );
    assert_eq!(
        index_1.slot_fingerprint(blanket_slot),
        index_1.blanket_fingerprint(trait_id)
    );
    assert_ne!(
        index_1.slot_fingerprint(slot_a),
        index_1.slot_fingerprint(slot_b)
    );

    // Adding an impl to an unrelated type `ty_c` does NOT change `slot_a` or `blanket` fingerprints.
    let ty_c = decl(2, 12);
    let impl_c = decl(2, 103);
    index_2
        .insert(
            head(impl_c, trait_id, nominal(ty_c), vec![]),
            Budget::default(),
        )
        .unwrap();
    assert_eq!(
        index_1.slot_fingerprint(slot_a),
        index_2.slot_fingerprint(slot_a)
    );
    assert_eq!(
        index_1.blanket_fingerprint(trait_id),
        index_2.blanket_fingerprint(trait_id)
    );

    // Changing a header requirement on `impl_a` DOES change `slot_a`'s fingerprint.
    let mut index_3 = Index::default();
    let mut modified_a = head(impl_a, trait_id, nominal(ty_a), vec![]);
    modified_a
        .requirements
        .push(nir::program::TypePredicate::Bool(true));
    index_3.insert(modified_a, Budget::default()).unwrap();
    assert_ne!(
        index_1.slot_fingerprint(slot_a),
        index_3.slot_fingerprint(slot_a)
    );
}

#[test]
fn named_implementations_excluded_from_global_slots_coherence_and_implicit_candidates() {
    let trait_id = decl(3, 1);
    let ty_foo = decl(3, 2);
    let anon_impl = decl(3, 10);
    let named_fast = decl(3, 11);
    let named_slow = decl(3, 12);

    let foo_slot = ImplSlotKey::new(trait_id, ImplTypeHead::Nominal(ty_foo));

    let mut index = Index::default();
    index
        .insert(
            head(anon_impl, trait_id, nominal(ty_foo), vec![]),
            Budget::default(),
        )
        .unwrap();
    let fp_before_named = index.slot_fingerprint(foo_slot);

    // Register two overlapping named impls for the EXACT same `(trait_id, ty_foo)`.
    index
        .insert_named(
            "fast_impl",
            head(named_fast, trait_id, nominal(ty_foo), vec![]),
            Budget::default(),
        )
        .unwrap();
    index
        .insert_named_phase(
            "slow_impl",
            head(named_slow, trait_id, nominal(ty_foo), vec![]),
            hir::ImplementationPhase::Runtime,
            Budget::default(),
        )
        .unwrap();

    // Named impls do NOT enter global `slots` / `blankets` and do NOT change `slot_fingerprint`.
    assert_eq!(index.slot_declarations(foo_slot), vec![anon_impl]);
    assert_eq!(index.slot_fingerprint(foo_slot), fp_before_named);
    assert!(index.is_named_implementation(named_fast));
    assert!(index.is_named_implementation(named_slow));
    assert!(!index.is_named_implementation(anon_impl));
    assert_eq!(index.named_name(named_fast), Some("fast_impl"));
    assert_eq!(index.named_name(named_slow), Some("slow_impl"));

    // Global implicit candidate lookup returns ONLY `anon_impl`.
    let candidates = index
        .candidates(Some(trait_id), &[], &nominal(ty_foo), Budget::default())
        .unwrap();
    assert_eq!(candidates.declarations(), &[anon_impl]);

    // Global coherence succeeds cleanly with zero overlap errors.
    let ctx = Context::default();
    let report = index.check_type_coherence_by_interface(&ctx, Budget::default());
    assert!(index.verify_type_coherence_by_interface(&report, &ctx, Budget::default()));

    // Direct explicit matching by declaration ID succeeds for matching subject and excludes mismatch.
    let matched = index
        .match_named_subject(named_fast, &nominal(ty_foo), &ctx, Budget::default())
        .unwrap();
    assert!(matches!(matched, Some(TypeAssessment::Applicable(_))));

    let mismatched = index
        .match_named_subject(
            named_fast,
            &Term::Primitive(Primitive::I32),
            &ctx,
            Budget::default(),
        )
        .unwrap();
    assert!(matches!(mismatched, Some(TypeAssessment::Excluded(_))));

    // Round-trip via `Index::from_package_metered` also keeps named impls excluded from global slots.
    let mut pkg = Package::default();
    let make_imp = |id| Implementation {
        phases: ImplementationPhases {
            runtime: true,
            comptime: false,
        },
        parameter_types: vec![],
        associated: vec![],
        associated_initializers: vec![],
        interface_arguments: vec![],
        capabilities: vec![],
        type_parameters: vec![],
        requirements: vec![],
        declaration: id,
        subject: nominal(ty_foo),
        interface: Some(trait_id),
        methods: vec![],
    };
    pkg.implementations.push(make_imp(anon_impl));
    pkg.implementations.push(make_imp(named_fast));
    pkg.set_impl_slot_key(anon_impl, foo_slot);
    pkg.set_named_implementation(named_fast, "fast_impl");

    let rebuilt = Index::from_package_metered(&pkg, &mut Budget::default()).unwrap();
    assert_eq!(rebuilt.slot_declarations(foo_slot), vec![anon_impl]);
    assert!(rebuilt.is_named_implementation(named_fast));
    assert_eq!(
        rebuilt
            .candidates(Some(trait_id), &[], &nominal(ty_foo), Budget::default())
            .unwrap()
            .declarations(),
        &[anon_impl]
    );
}
