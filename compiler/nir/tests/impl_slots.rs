use nir::program::{Implementation, ImplementationPhases, Package};
use nir::{DeclarationId, ImplSlotKey, ImplTypeHead, Primitive, Sort, Term, type_head};

fn decl(package: u64, local: u32) -> DeclarationId {
    DeclarationId { package, local }
}

fn make_impl(
    declaration: DeclarationId,
    interface: Option<DeclarationId>,
    subject: Term,
) -> Implementation {
    Implementation {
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
        declaration,
        subject,
        interface,
        methods: vec![],
    }
}

#[test]
fn type_head_shards_all_term_categories_deterministically() {
    let vec_decl = decl(1, 10);
    let tuple_nf = decl(1, 20);
    let trait_obj = decl(1, 30);

    assert_eq!(
        type_head(&Term::Nominal {
            declaration: vec_decl,
            arguments: vec![Term::Primitive(Primitive::I32)],
        }),
        ImplTypeHead::Nominal(vec_decl)
    );
    assert_eq!(
        type_head(&Term::NormalForm {
            head: tuple_nf,
            sort: Sort::Type,
            arguments: vec![],
        }),
        ImplTypeHead::Nominal(tuple_nf)
    );
    assert_eq!(
        type_head(&Term::TraitObject {
            interface: trait_obj,
            arguments: vec![],
        }),
        ImplTypeHead::Nominal(trait_obj)
    );
    assert_eq!(
        type_head(&Term::Primitive(Primitive::I32)),
        ImplTypeHead::Primitive(Primitive::I32)
    );
    assert_eq!(
        type_head(&Term::Tuple(vec![Term::Primitive(Primitive::Bool)])),
        ImplTypeHead::Tuple
    );
    assert_eq!(
        type_head(&Term::Pointer(Box::new(Term::Primitive(Primitive::U8)))),
        ImplTypeHead::Pointer
    );
    let fn_ty = Term::Function {
        parameters: vec![],
        result: Box::new(Term::Primitive(Primitive::Unit)),
    };
    assert_eq!(type_head(&fn_ty), ImplTypeHead::Function);
    assert_eq!(
        type_head(&Term::PureFunction(Box::new(fn_ty.clone()))),
        ImplTypeHead::Function
    );
    assert_eq!(
        type_head(&Term::UnsafeFunction(Box::new(fn_ty.clone()))),
        ImplTypeHead::Function
    );
    assert_eq!(
        type_head(&Term::ComptimeFunction(Box::new(fn_ty.clone()))),
        ImplTypeHead::Function
    );
    assert_eq!(
        type_head(&Term::Closure {
            environment: vec![],
            signature: Box::new(fn_ty),
        }),
        ImplTypeHead::Function
    );

    // Blanket / non-nominal-head forms route to ImplTypeHead::Blanket.
    assert_eq!(
        type_head(&Term::Rigid {
            declaration: decl(1, 99),
            sort: Sort::Type,
        }),
        ImplTypeHead::Blanket
    );
    assert_eq!(
        type_head(&Term::Hole {
            index: 0,
            sort: Sort::Type,
        }),
        ImplTypeHead::Blanket
    );
    assert_eq!(
        type_head(&Term::Optional(Box::new(Term::Primitive(Primitive::I32)))),
        ImplTypeHead::Blanket
    );

    // Stable 64-bit slot IDs are deterministic and distinguish different heads.
    assert_ne!(
        ImplTypeHead::Primitive(Primitive::BitVec(8)).stable_id(),
        ImplTypeHead::Primitive(Primitive::BitVec(16)).stable_id()
    );
    assert_ne!(
        ImplTypeHead::Nominal(vec_decl).stable_id(),
        ImplTypeHead::Nominal(tuple_nf).stable_id()
    );
    assert_ne!(
        ImplTypeHead::Tuple.stable_id(),
        ImplTypeHead::Pointer.stable_id()
    );
    assert_ne!(
        ImplTypeHead::Function.stable_id(),
        ImplTypeHead::Blanket.stable_id()
    );
}

#[test]
fn package_excludes_named_impls_from_global_impl_slots_and_preserves_metadata() {
    let trait_sort = decl(1, 1);
    let vec_decl = decl(1, 2);

    let anon_vec_impl_id = decl(1, 100);
    let named_vec_impl_id = decl(1, 101);
    let blanket_impl_id = decl(1, 102);
    let inherent_impl_id = decl(1, 103);

    let vec_ty = Term::Nominal {
        declaration: vec_decl,
        arguments: vec![],
    };
    let rigid_t = Term::Rigid {
        declaration: decl(1, 500),
        sort: Sort::Type,
    };

    let mut package = Package::default();
    package.implementations.push(make_impl(
        anon_vec_impl_id,
        Some(trait_sort),
        vec_ty.clone(),
    ));
    package.implementations.push(make_impl(
        named_vec_impl_id,
        Some(trait_sort),
        vec_ty.clone(),
    ));
    package
        .implementations
        .push(make_impl(blanket_impl_id, Some(trait_sort), rigid_t));
    package
        .implementations
        .push(make_impl(inherent_impl_id, None, vec_ty));

    let vec_slot = ImplSlotKey::new(trait_sort, ImplTypeHead::Nominal(vec_decl));
    let blanket_slot = ImplSlotKey::new(trait_sort, ImplTypeHead::Blanket);
    assert!(!vec_slot.is_blanket());
    assert!(blanket_slot.is_blanket());

    package.set_impl_slot_key(anon_vec_impl_id, vec_slot);
    package.set_impl_slot_key(blanket_impl_id, blanket_slot);
    package.set_named_implementation(named_vec_impl_id, "sort_for_ord_vec");

    assert_eq!(
        package.named_implementation(named_vec_impl_id),
        Some("sort_for_ord_vec")
    );
    assert!(package.is_named_implementation(named_vec_impl_id));
    assert!(!package.is_named_implementation(anon_vec_impl_id));

    // Named impls and inherent impls produce None for global ImplSlotKey.
    assert_eq!(
        package.implementation_slot_key(&package.implementations[0]),
        Some(vec_slot)
    );
    assert_eq!(
        package.implementation_slot_key(&package.implementations[1]),
        None
    );
    assert_eq!(
        package.implementation_slot_key(&package.implementations[2]),
        Some(blanket_slot)
    );
    assert_eq!(
        package.implementation_slot_key(&package.implementations[3]),
        None
    );

    // Slot queries return ONLY matching anonymous implementations.
    let vec_candidates = package.anonymous_implementations_for_slot(vec_slot);
    assert_eq!(vec_candidates.len(), 1);
    assert_eq!(vec_candidates[0].declaration, anon_vec_impl_id);

    let blanket_candidates = package.blanket_implementations_for_trait(trait_sort);
    assert_eq!(blanket_candidates.len(), 1);
    assert_eq!(blanket_candidates[0].declaration, blanket_impl_id);

    // S-expression Display includes both named-implementations and impl-slot-keys.
    let slot_sexp = vec_slot.to_string();
    assert!(slot_sexp.starts_with("(impl-slot (trait "));
    assert!(slot_sexp.contains("(head (nominal "));
    assert!(blanket_slot.to_string().contains("(head blanket)"));

    let pkg_sexp = package.to_string();
    assert!(pkg_sexp.contains("(named-implementations (named-impl "));
    assert!(pkg_sexp.contains("\"sort_for_ord_vec\""));
    assert!(pkg_sexp.contains("(impl-slot-keys (entry "));

    // Copy budget clone preserves named_implementations and impl_slot_keys.
    let mut fuel = 10_000;
    let cloned = nir::copy_budget::clone_declaration_source(&package, &mut fuel).unwrap();
    assert_eq!(
        cloned.named_implementation(named_vec_impl_id),
        Some("sort_for_ord_vec")
    );
    assert_eq!(cloned.impl_slot_key(anon_vec_impl_id), Some(vec_slot));
}
