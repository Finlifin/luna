//! Tests for zero-copy mounted read-only `.flimg` lanes (`lane 128..=254`),
//! `LayoutWorld`, `TypeIdWorld`, `PtcWorld`, and `InferenceArena`.

use rustc_hash::FxHashMap;
use semantic_pool::*;

#[test]
fn mounted_readonly_lane_zero_copy_lookup_and_dedup() {
    // Build a synthetic read-only `.flimg` image on lane 128 containing:
    // - symbol `"JsonDoc"`
    // - nullary nominal `JsonDoc` (DeclId(500))
    // - parameterized nominal `Vec<JsonDoc>` (DeclId(501)) referencing the local DiskTermId
    // - an imported term and a structural remap entry
    let mut b = MountedImageBuilder::new(0);
    assert_eq!(b.lane(), MMAP_LANE_BASE);

    let (_disk_sym, mounted_sym) = b.push_sym("JsonDoc");
    assert_eq!(mounted_sym.lane(), MMAP_LANE_BASE);

    // Compute exact deterministic hashes matching SemanticPool's hash scheme.
    let mut h_doc = StableHasher::new(hash::domains::TERM);
    h_doc.write_u8(RawTag::NOMINAL_NULLARY.0);
    h_doc.write_u32(500);
    let hash_doc = h_doc.finish();

    let (disk_doc, mounted_doc) = b.push_anchored_term(RawTag::NOMINAL_NULLARY, 500, &[], hash_doc);
    assert!(mounted_doc.is_mounted());
    assert_eq!(mounted_doc.lane(), MMAP_LANE_BASE);

    let mut h_vec_doc = StableHasher::new(hash::domains::TERM);
    h_vec_doc.write_u8(RawTag::NOMINAL.0);
    h_vec_doc.write_u32(501);
    h_vec_doc.write_u32(1);
    h_vec_doc.write_u64(hash_doc);
    let hash_vec_doc = h_vec_doc.finish();

    let (_disk_vec_doc, mounted_vec_doc) =
        b.push_anchored_term(RawTag::NOMINAL, 0, &[501, 1, disk_doc.0], hash_vec_doc);

    // Also test mounted `RuntimeEnvId`, `add_term_import`, `add_sym_import`, `add_decl_import`.
    let imp_term = b.add_term_import(TermId::TY_PTR_U8);
    let imp_sym = b.add_sym_import(SymId::EMPTY);
    let imp_decl = b.add_decl_import(DeclId(999));
    let mut env_h = StableHasher::new(hash::domains::RUNTIME_ENV);
    env_h.write_u64(1);
    env_h.write_u32(3); // Local
    env_h.write_u32(42);
    env_h.write_u32(7);
    let (_disk_env, mounted_env) = b.push_env(
        &[3, 42, 7],
        1,
        RuntimeEnvFlags::HAS_LOCAL.bits(),
        env_h.finish(),
    );

    let img = b.finish();
    assert_eq!(img.resolve_disk_term(imp_term), TermId::TY_PTR_U8);
    assert_eq!(img.resolve_disk_sym(imp_sym), SymId::EMPTY);
    assert_eq!(img.resolve_disk_decl(imp_decl), DeclId(999));

    let pool = SemanticPool::with_mounted_images(4, vec![img]);
    let tid = ThreadId::MAIN;

    // Mounted RuntimeEnvId deduplicates directly to lane 128!
    assert_eq!(
        pool.intern_env(tid, &[RuntimeAtom::local(42, 7)]),
        mounted_env
    );
    assert_eq!(
        pool.env_atoms(mounted_env).as_slice(),
        &[RuntimeAtom::local(42, 7)]
    );

    // 1. Direct read of mounted handles works through the exact same read path!
    assert_eq!(pool.sym_str(mounted_sym), "JsonDoc");
    assert_eq!(
        pool.view(mounted_doc),
        TermData::Nominal {
            decl: DeclId(500),
            args: smallvec::SmallVec::new(),
        }
    );
    assert_eq!(
        pool.view(mounted_vec_doc),
        TermData::Nominal {
            decl: DeclId(501),
            args: smallvec::smallvec![mounted_doc],
        }
    );

    // 2. Dynamic interning deduplicates directly to the mounted read-only lane!
    assert_eq!(pool.intern_sym(tid, "JsonDoc"), mounted_sym);
    let interned_doc = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: DeclId(500),
            args: &[],
        },
    );
    assert_eq!(interned_doc, mounted_doc);

    let interned_vec_doc = pool.intern_term(
        ThreadId(2),
        &TermKey::Nominal {
            decl: DeclId(501),
            args: &[interned_doc],
        },
    );
    assert_eq!(interned_vec_doc, mounted_vec_doc);

    // S-expression display must match a purely dynamic pool byte-for-byte.
    let dyn_pool = SemanticPool::new();
    let d_doc = dyn_pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: DeclId(500),
            args: &[],
        },
    );
    let d_vec = dyn_pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: DeclId(501),
            args: &[d_doc],
        },
    );
    assert_eq!(
        format!("{}", TermDisplay(&pool, mounted_vec_doc)),
        format!("{}", TermDisplay(&dyn_pool, d_vec))
    );
    assert_eq!(
        pool.stable_hash(mounted_vec_doc),
        dyn_pool.stable_hash(d_vec)
    );
}

// ── Test World Implementing LayoutWorld + TypeIdWorld ────────────────────────

struct MockWorld<'a> {
    pool: &'a SemanticPool,
    target: Option<TargetData>,
    nf_roles: FxHashMap<DeclId, NormalFormRole>,
    nominal_kinds: FxHashMap<DeclId, NominalKind>,
    nominal_layouts: FxHashMap<TermId, NominalLayoutIds>,
    struct_infos: FxHashMap<TermId, ConcreteStructInfoIds>,
    field_indices: FxHashMap<(TermId, SymId), usize>,
    packages: FxHashMap<PackageId, PackageMetadata>,
    paths: FxHashMap<DeclId, (PackageId, Vec<SymId>)>,
    global_digests: FxHashMap<GlobalRuntimeId, [u8; 32]>,
    drop_nominals: FxHashMap<TermId, bool>,
    option_case_types: rustc_hash::FxHashSet<TermId>,
}

impl LayoutWorld for MockWorld<'_> {
    fn pool(&self) -> &SemanticPool {
        self.pool
    }

    fn target(&self) -> Option<TargetData> {
        self.target
    }

    fn normal_form_role(&mut self, head: DeclId) -> Option<NormalFormRole> {
        self.nf_roles.get(&head).copied()
    }

    fn has_option_case_impl(&mut self, ty: TermId) -> bool {
        self.option_case_types.contains(&ty)
    }

    fn nominal_implements_drop(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<bool>, LayoutError> {
        Ok(self.drop_nominals.get(&ty).copied())
    }

    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind> {
        self.nominal_kinds.get(&decl).copied()
    }

    fn nominal_layout(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<NominalLayoutIds>, LayoutError> {
        Ok(self.nominal_layouts.get(&ty).cloned())
    }

    fn nominal_field_index(
        &mut self,
        ty: TermId,
        field: SymId,
        _fuel: &mut usize,
    ) -> Result<FieldLookup, LayoutError> {
        Ok(match self.field_indices.get(&(ty, field)) {
            Some(&idx) => FieldLookup::Index(idx),
            None => FieldLookup::NotFound,
        })
    }
}

impl TypeIdWorld for MockWorld<'_> {
    fn package_metadata(&self, pkg: PackageId) -> Option<&PackageMetadata> {
        self.packages.get(&pkg)
    }

    fn declaration_path(&self, decl: DeclId) -> Option<CanonicalPathRef<'_>> {
        self.paths.get(&decl).map(|(pkg, segs)| CanonicalPathRef {
            package: *pkg,
            segments: segs.as_slice(),
        })
    }

    fn stable_since_attr(&mut self, _decl: DeclId) -> Result<Option<SymId>, TypeIdError> {
        Ok(None)
    }

    fn global_runtime_origin_digest(&mut self, origin: GlobalRuntimeId) -> Option<[u8; 32]> {
        self.global_digests.get(&origin).copied()
    }

    fn concrete_struct_info(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<ConcreteStructInfoIds>, LayoutError> {
        Ok(self.struct_infos.get(&ty).cloned())
    }

    fn concrete_enum_info(
        &mut self,
        _ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<ConcreteEnumInfoIds>, LayoutError> {
        Ok(None)
    }
}

#[test]
fn error_row_type_ids_use_canonical_paths_across_sessions() {
    // Each invocation has its own pool and declaration numbering. The three
    // nominal types are zero-sized so only their paths and arguments distinguish them.
    fn session(names: [&str; 2], result: TermId) -> ([u128; 2], [u128; 2]) {
        let pool = SemanticPool::new();
        let tid = ThreadId::MAIN;
        let package = PackageId(1);
        let decls = [DeclId(10), DeclId(11), DeclId(12)];
        let [first, second, envelope] = decls;
        let nominal =
            |decl, args: &[TermId]| pool.intern_term(tid, &TermKey::Nominal { decl, args });
        let errors = [nominal(first, &[]), nominal(second, &[])];
        let row = pool.intern_term(
            tid,
            &TermKey::ErrorResult {
                errors: &errors,
                result,
            },
        );
        let wrapped = nominal(envelope, &[row]);
        let mut world = MockWorld {
            pool: &pool,
            target: Some(TargetData::x86_64()),
            nf_roles: Default::default(),
            nominal_kinds: decls
                .map(|decl| (decl, NominalKind::Struct))
                .into_iter()
                .collect(),
            nominal_layouts: [errors[0], errors[1], wrapped]
                .map(|ty| (ty, NominalLayoutIds::Struct(smallvec::smallvec![])))
                .into_iter()
                .collect(),
            struct_infos: Default::default(),
            field_indices: Default::default(),
            packages: FxHashMap::from_iter([(
                package,
                PackageMetadata {
                    name: "example".into(),
                    version: "1.0.0".into(),
                },
            )]),
            paths: decls
                .into_iter()
                .zip([names[0], names[1], "Envelope"])
                .map(|(decl, name)| (decl, (package, vec![pool.intern_sym(tid, name)])))
                .collect(),
            global_digests: Default::default(),
            drop_nominals: Default::default(),
            option_case_types: Default::default(),
        };
        let mut fuel = 10_000;
        let mut id = |ty| {
            compute_type_id(&mut world, TypeRef::from_closed(ty), &mut fuel)
                .unwrap()
                .get()
        };
        (errors.map(&mut id), [row, wrapped].map(id))
    }

    let ([read, write], ids) = session(["ReadErr", "WriteErr"], TermId::U8);
    assert_ne!(read, write);
    let (leaves, renumbered) = session(["WriteErr", "ReadErr"], TermId::U8);
    assert_eq!(leaves, [write, read]);
    assert_eq!(ids, renumbered);

    let (_, changed_label) = session(["ReadErr", "FlushErr"], TermId::U8);
    let (_, changed_result) = session(["ReadErr", "WriteErr"], TermId::I8);
    for i in 0..ids.len() {
        assert_ne!(ids[i], changed_label[i]);
        assert_ne!(ids[i], changed_result[i]);
    }
}

#[test]
fn layout_and_type_id_kernels_without_nir_package() {
    let pool = SemanticPool::new();
    let tid = ThreadId::MAIN;

    let pkg_std = PackageId(1);
    let s_node = pool.intern_sym(tid, "Node");
    let s_val = pool.intern_sym(tid, "val");
    let s_next = pool.intern_sym(tid, "next");
    let s_vec = pool.intern_sym(tid, "Vec");

    let node_decl = DeclId(10);
    let cyc_decl = DeclId(11);
    let vec_decl = DeclId(12);
    let tuple_decl = DeclId(13);
    let list_decl = DeclId(14);
    let array_decl = DeclId(15);

    let node_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: node_decl,
            args: &[],
        },
    );
    let ptr_node = pool.intern_term(tid, &TermKey::Pointer(node_ty));
    let opt_ptr_node = pool.intern_term(tid, &TermKey::Optional(ptr_node));

    let cyc_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: cyc_decl,
            args: &[],
        },
    );

    let default_alloc = GlobalRuntimeId(0);
    let default_alloc_term = pool.intern_term(tid, &TermKey::RuntimeGlobal(default_alloc));
    let vec_default = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[TermId::U8, default_alloc_term],
        },
    );

    let mut world = MockWorld {
        pool: &pool,
        target: Some(TargetData::x86_64()),
        nf_roles: FxHashMap::from_iter([
            (tuple_decl, NormalFormRole::Tuple),
            (list_decl, NormalFormRole::List),
            (array_decl, NormalFormRole::Array),
        ]),
        nominal_kinds: FxHashMap::from_iter([
            (node_decl, NominalKind::Struct),
            (cyc_decl, NominalKind::Struct),
            (vec_decl, NominalKind::Struct),
        ]),
        nominal_layouts: FxHashMap::from_iter([
            (
                node_ty,
                NominalLayoutIds::Struct(smallvec::smallvec![TermId::U8, opt_ptr_node]),
            ),
            (
                cyc_ty,
                NominalLayoutIds::Struct(smallvec::smallvec![cyc_ty]),
            ),
            (
                vec_default,
                NominalLayoutIds::Struct(smallvec::smallvec![
                    TermId::TY_PTR_U8,
                    TermId::USIZE,
                    TermId::USIZE
                ]),
            ),
        ]),
        struct_infos: FxHashMap::from_iter([
            (
                node_ty,
                ConcreteStructInfoIds {
                    packed: PackedMode::None,
                    fields: smallvec::smallvec![(s_val, TermId::U8), (s_next, opt_ptr_node)],
                },
            ),
            (
                vec_default,
                ConcreteStructInfoIds {
                    packed: PackedMode::None,
                    fields: smallvec::smallvec![
                        (s_val, TermId::TY_PTR_U8),
                        (s_next, TermId::USIZE)
                    ],
                },
            ),
        ]),
        field_indices: FxHashMap::from_iter([((node_ty, s_val), 0), ((node_ty, s_next), 1)]),
        packages: FxHashMap::from_iter([(
            pkg_std,
            PackageMetadata {
                name: "std".into(),
                version: "0.1.0".into(),
            },
        )]),
        paths: FxHashMap::from_iter([
            (node_decl, (pkg_std, vec![s_node])),
            (vec_decl, (pkg_std, vec![s_vec])),
        ]),
        global_digests: FxHashMap::from_iter([(
            default_alloc,
            content_sha256(b"std.mem.DefaultAllocator.default"),
        )]),
        drop_nominals: FxHashMap::from_iter([(vec_default, true)]),
        option_case_types: rustc_hash::FxHashSet::default(),
    };

    let mut fuel = 10_000;

    // Without `OptionCase`, `?*Node` uses an explicit tag (`{ i1, ptr }` -> 16B, align 8),
    // matching actual LLVM codegen; nested optionals keep every layer distinct (`??u8` = 3B).
    let opt_ptr_l = compute_layout_and_niche(&mut world, opt_ptr_node, &mut fuel).unwrap();
    assert_eq!(opt_ptr_l.layout, TypeLayout { size: 16, align: 8 });
    assert!(opt_ptr_l.niche.is_none());
    assert!(!compute_has_niche(&mut world, ptr_node, &mut fuel).unwrap());

    // `struct Node { val: u8, next: ?*Node }` -> 24 bytes, align 8, field `next` at offset 8.
    let node_l = compute_layout(&mut world, node_ty, &mut fuel).unwrap();
    assert_eq!(node_l, TypeLayout { size: 24, align: 8 });
    assert_eq!(
        compute_field_offset(&mut world, node_ty, s_val, &mut fuel).unwrap(),
        0
    );
    assert_eq!(
        compute_field_offset(&mut world, node_ty, s_next, &mut fuel).unwrap(),
        8
    );

    // With `OptionCase`, `?T` elides the outer discriminant tag (`size_of(?T) == size_of(T)`).
    let handle_decl = DeclId(25);
    let handle_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: handle_decl,
            args: &[],
        },
    );
    let opt_handle = pool.intern_term(tid, &TermKey::Optional(handle_ty));
    world.nominal_kinds.insert(handle_decl, NominalKind::Struct);
    world.nominal_layouts.insert(
        handle_ty,
        NominalLayoutIds::Struct(smallvec::smallvec![TermId::U64]),
    );
    world.option_case_types.insert(handle_ty);
    assert_eq!(
        compute_layout(&mut world, opt_handle, &mut fuel).unwrap(),
        TypeLayout { size: 8, align: 8 }
    );
    assert!(compute_has_niche(&mut world, handle_ty, &mut fuel).unwrap());

    // Nested optionals (Issue 0016 L1): `?u8`=2B, `??u8`=3B, `???u8`=4B, `?bool`=2B.
    let opt_u8 = pool.intern_term(tid, &TermKey::Optional(TermId::U8));
    let opt2_u8 = pool.intern_term(tid, &TermKey::Optional(opt_u8));
    let opt3_u8 = pool.intern_term(tid, &TermKey::Optional(opt2_u8));
    let opt_bool = pool.intern_term(tid, &TermKey::Optional(TermId::BOOL));
    assert_eq!(
        compute_layout(&mut world, opt_u8, &mut fuel).unwrap(),
        TypeLayout { size: 2, align: 1 }
    );
    assert_eq!(
        compute_layout(&mut world, opt2_u8, &mut fuel).unwrap(),
        TypeLayout { size: 3, align: 1 }
    );
    assert_eq!(
        compute_layout(&mut world, opt3_u8, &mut fuel).unwrap(),
        TypeLayout { size: 4, align: 1 }
    );
    assert_eq!(
        compute_layout(&mut world, opt_bool, &mut fuel).unwrap(),
        TypeLayout { size: 2, align: 1 }
    );

    // Unit enum tag widths (Issue 0016 L2): 1->0B, 2..=256->1B, 257..=65536->2B, 65537->4B.
    for (i, (count, expected)) in [
        (1usize, TypeLayout { size: 0, align: 1 }),
        (2, TypeLayout { size: 1, align: 1 }),
        (255, TypeLayout { size: 1, align: 1 }),
        (256, TypeLayout { size: 1, align: 1 }),
        (257, TypeLayout { size: 2, align: 2 }),
        (258, TypeLayout { size: 2, align: 2 }),
        (65_536, TypeLayout { size: 2, align: 2 }),
        (65_537, TypeLayout { size: 4, align: 4 }),
    ]
    .into_iter()
    .enumerate()
    {
        let ed = DeclId(300 + i as u32);
        let ety = pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: ed,
                args: &[],
            },
        );
        world.nominal_kinds.insert(ed, NominalKind::Enum);
        world
            .nominal_layouts
            .insert(ety, NominalLayoutIds::EnumUnit(count));
        assert_eq!(
            compute_layout(&mut world, ety, &mut fuel).unwrap(),
            expected
        );
    }

    // Payload enum layouts (Issue 0016 L3): bool/u8->2B(a1), u16->4B(a2), u32->8B(a4), u64->16B(a8).
    for (i, (pay_ty, expected)) in [
        (TermId::BOOL, TypeLayout { size: 2, align: 1 }),
        (TermId::U8, TypeLayout { size: 2, align: 1 }),
        (TermId::U16, TypeLayout { size: 4, align: 2 }),
        (TermId::U32, TypeLayout { size: 8, align: 4 }),
        (TermId::U64, TypeLayout { size: 16, align: 8 }),
    ]
    .into_iter()
    .enumerate()
    {
        let ed = DeclId(320 + i as u32);
        let ety = pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: ed,
                args: &[],
            },
        );
        world.nominal_kinds.insert(ed, NominalKind::Enum);
        world.nominal_layouts.insert(
            ety,
            NominalLayoutIds::EnumAggregate(vec![
                smallvec::smallvec![],
                smallvec::smallvec![pay_ty],
            ]),
        );
        assert_eq!(
            compute_layout(&mut world, ety, &mut fuel).unwrap(),
            expected
        );
    }

    // By-value cycle rejected cleanly.
    assert_eq!(
        compute_layout(&mut world, cyc_ty, &mut fuel),
        Err(LayoutError::Cycle(cyc_ty))
    );

    // Comptime-only rejected cleanly.
    assert_eq!(
        compute_layout(&mut world, TermId::TYPE, &mut fuel),
        Err(LayoutError::ComptimeOnly(TermId::TYPE))
    );

    // Role-based Tuple NF (`Tuple<meta.List<Type>[u8, u64]>`) layout without name special-casing!
    let list_of_type = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: list_decl,
            sort: Sort::Type,
            args: &[TermId::TYPE],
        },
    );
    let list_val = pool.intern_term(
        tid,
        &TermKey::ValNominal {
            ty: list_of_type,
            variant: None,
            fields: &[TermId::U8, TermId::U64],
        },
    );
    let tuple_nf = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: tuple_decl,
            sort: Sort::Type,
            args: &[list_val],
        },
    );
    assert_eq!(
        compute_layout(&mut world, tuple_nf, &mut fuel).unwrap(),
        TypeLayout { size: 16, align: 8 }
    );

    // Canonical `ValListConcat` Tuple NF (`Tuple<.Es = [u8, u64]>`, Issue 0018 Q3).
    let list_concat_val = pool.intern_term(
        tid,
        &TermKey::ValListConcat {
            ty: list_of_type,
            parts: &[TermId::U8, TermId::U64],
        },
    );
    let tuple_nf_concat = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: tuple_decl,
            sort: Sort::Type,
            args: &[list_concat_val],
        },
    );
    assert_eq!(
        compute_layout(&mut world, tuple_nf_concat, &mut fuel).unwrap(),
        TypeLayout { size: 16, align: 8 }
    );
    let empty_list_val = pool.intern_term(
        tid,
        &TermKey::ValListConcat {
            ty: list_of_type,
            parts: &[],
        },
    );
    let tuple_nf_empty = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: tuple_decl,
            sort: Sort::Type,
            args: &[empty_list_val],
        },
    );
    assert_eq!(
        compute_layout(&mut world, tuple_nf_empty, &mut fuel).unwrap(),
        TypeLayout { size: 0, align: 1 }
    );
    let tuple_nf_unresolved = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: tuple_decl,
            sort: Sort::Type,
            args: &[TermId::ANY_TYPE],
        },
    );
    assert_eq!(
        compute_layout(&mut world, tuple_nf_unresolved, &mut fuel),
        Err(LayoutError::Unresolved(tuple_nf_unresolved))
    );

    // A symbolic field does not hide known siblings from cleanup analysis.
    // Physical layout still needs the complete instantiated tuple.
    let symbolic = pool.intern_term(
        tid,
        &TermKey::ValListConcat {
            ty: list_of_type,
            parts: &[list_val, TermId::ANY_TYPE, node_ty],
        },
    );
    assert_eq!(
        layout::tuple_storage_fields(&mut world, &[symbolic])
            .unwrap()
            .as_slice(),
        &[TermId::U8, TermId::U64, TermId::ANY_TYPE, node_ty]
    );
    let open_tuple = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: tuple_decl,
            sort: Sort::Type,
            args: &[symbolic],
        },
    );
    assert_eq!(
        compute_layout(&mut world, open_tuple, &mut fuel),
        Err(LayoutError::Unresolved(open_tuple))
    );

    // Array NF (`Array<u16, 5>`) -> 10 bytes, align 2.
    let arr_ty = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: array_decl,
            sort: Sort::Type,
            args: &[TermId::U16, pool.intern_term(tid, &TermKey::ValIntI32(5))],
        },
    );
    assert_eq!(
        compute_layout(&mut world, arr_ty, &mut fuel).unwrap(),
        TypeLayout { size: 10, align: 2 }
    );

    // `needs_drop`: Vec needs drop, Node does not.
    assert!(compute_needs_drop(&mut world, vec_default, &mut fuel).unwrap());
    assert!(!compute_needs_drop(&mut world, node_ty, &mut fuel).unwrap());

    // `type_id`: recursive pointer graph terminates deterministically!
    let id_node = compute_type_id(&mut world, TypeRef::from_closed(node_ty), &mut fuel).unwrap();
    let id_node2 = compute_type_id(&mut world, TypeRef::from_closed(node_ty), &mut fuel).unwrap();
    assert_eq!(id_node, id_node2);

    // `type_id` succeeds for DefaultAllocator container (`RuntimeGlobal`) and differs from Node.
    let id_vec = compute_type_id(&mut world, TypeRef::from_closed(vec_default), &mut fuel).unwrap();
    assert_ne!(id_vec, id_node);

    // Equivalent runtime holes and closed origins must hash alike.
    let runtime = |index| {
        pool.intern_term(
            tid,
            &TermKey::Hole {
                index,
                sort: Sort::Runtime,
            },
        )
    };
    let of = |arg| {
        pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: vec_decl,
                args: &[TermId::U8, arg],
            },
        )
    };
    let projection = pool.intern_term(
        tid,
        &TermKey::RuntimeField {
            base: default_alloc_term,
            field_index: 3,
        },
    );
    for ty in [of(runtime(0)), of(runtime(1)), of(projection)] {
        world
            .nominal_layouts
            .insert(ty, world.nominal_layouts[&vec_default].clone());
        world
            .struct_infos
            .insert(ty, world.struct_infos[&vec_default].clone());
    }
    let global = RuntimeAtom::global(default_alloc);
    let global_env = pool.intern_env(tid, &[global]);
    let field_env = pool.intern_env(tid, &[global, RuntimeAtom::field(0, 3)]);
    let mut id = |ty, env| compute_type_id(&mut world, TypeRef::new(ty, env), &mut fuel);
    assert_eq!(id(of(runtime(0)), global_env).unwrap(), id_vec);
    let projected = id(of(runtime(1)), field_env).unwrap();
    assert_eq!(projected, id(of(projection), RuntimeEnvId::EMPTY).unwrap());
    assert_ne!(id_vec, projected);
    assert!(matches!(
        id(of(runtime(1)), global_env),
        Err(TypeIdError::OpenGeneric(_))
    ));
    let mixed = pool.intern_env(tid, &[global, RuntimeAtom::local(1, 0)]);
    assert_eq!(
        id(of(runtime(1)), mixed),
        Err(TypeIdError::NonGlobalRuntimeOrigin(mixed))
    );

    // A local identity cannot be exported even if the core is closed.
    let local_env = pool.intern_env(tid, &[RuntimeAtom::local(1, 0)]);
    let err = compute_type_id(&mut world, TypeRef::new(vec_default, local_env), &mut fuel);
    assert_eq!(err, Err(TypeIdError::NonGlobalRuntimeOrigin(local_env)));
}

#[test]
fn inference_arena_checkpoint_rollback_and_freeze_barrier() {
    let pool = SemanticPool::new();
    let tid = ThreadId::MAIN;
    let mut bump = BumpArena::new();

    {
        let mut infer = InferenceArena::new(&bump);
        let m0 = infer.fresh_meta(Sort::Type, false);
        let m1 = infer.fresh_meta(Sort::Type, true);
        let t_m0 = infer.meta_term(m0);
        let t_m1 = infer.meta_term(m1);

        // Speculative trial + rollback restores unassigned state with zero clones.
        let cp = infer.checkpoint();
        let t_i32 = infer.frozen(TypeRef::from_closed(TermId::I32));
        infer.assign(m0, t_i32).unwrap();
        assert_eq!(infer.assigned(m0), Some(t_i32));
        infer.rollback(cp);
        assert_eq!(infer.assigned(m0), None);

        // Freezing an unresolved meta returns `Err(Unresolved)` without polluting `pool`.
        let before = pool.stats().dynamic_terms;
        let b0 = pool.intern_term(
            tid,
            &TermKey::Bound {
                depth: 0,
                index: 0,
                sort: Sort::Type,
            },
        );
        let template = pool.intern_term(tid, &TermKey::Optional(b0));
        let inst = infer.instantiate(template, RuntimeEnvId::EMPTY, &[t_m0]);
        assert_eq!(
            infer.freeze(&pool, tid, inst),
            Err(InferenceError::Unresolved(m0))
        );
        assert_eq!(pool.stats().dynamic_terms, before + 2); // only `b0` and `template`

        // Cycle detection in meta assignments.
        let cp_cyc = infer.checkpoint();
        infer.assign(m0, t_m1).unwrap();
        infer.assign(m1, t_m0).unwrap();
        assert_eq!(
            infer.freeze(&pool, tid, t_m0),
            Err(InferenceError::Cycle(m0))
        );
        infer.rollback(cp_cyc);

        // Assign m0 := u8, freeze produces canonical `?u8` (`TermId::TY_OPT_U8`).
        let t_u8 = infer.frozen(TypeRef::from_closed(TermId::U8));
        infer.assign(m0, t_u8).unwrap();
        let frozen = infer.freeze(&pool, tid, inst).unwrap();
        assert_eq!(frozen, TypeRef::from_closed(TermId::TY_OPT_U8));
    }

    bump.reset();
}

#[test]
fn issue_0207_i686_linux_scalar_and_struct_alignment() {
    let pool = SemanticPool::new();
    let tid = ThreadId::MAIN;

    let pair_u64_decl = DeclId(900);
    let pair_f64_decl = DeclId(901);
    let s_tag = pool.intern_sym(tid, "tag");
    let s_val = pool.intern_sym(tid, "val");
    let pair_u64_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: pair_u64_decl,
            args: &[],
        },
    );
    let pair_f64_ty = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: pair_f64_decl,
            args: &[],
        },
    );

    let make_world = |target: TargetData| MockWorld {
        pool: &pool,
        target: Some(target),
        nf_roles: FxHashMap::default(),
        nominal_kinds: FxHashMap::from_iter([
            (pair_u64_decl, NominalKind::Struct),
            (pair_f64_decl, NominalKind::Struct),
        ]),
        nominal_layouts: FxHashMap::from_iter([
            (
                pair_u64_ty,
                NominalLayoutIds::Struct(smallvec::smallvec![TermId::U8, TermId::U64]),
            ),
            (
                pair_f64_ty,
                NominalLayoutIds::Struct(smallvec::smallvec![TermId::U8, TermId::F64]),
            ),
        ]),
        struct_infos: FxHashMap::default(),
        field_indices: FxHashMap::from_iter([
            ((pair_u64_ty, s_tag), 0),
            ((pair_u64_ty, s_val), 1),
            ((pair_f64_ty, s_tag), 0),
            ((pair_f64_ty, s_val), 1),
        ]),
        packages: FxHashMap::default(),
        paths: FxHashMap::default(),
        global_digests: FxHashMap::default(),
        drop_nominals: FxHashMap::default(),
        option_case_types: rustc_hash::FxHashSet::default(),
    };

    let mut fuel = 10_000;

    // System V i386 Linux: `i64`/`u64`/`f64` have 4-byte ABI alignment; `{ u8, u64 }` and
    // `{ u8, f64 }` have size 12, align 4, field `val` offset 4.
    let i686_target = TargetData::for_triple("i686-unknown-linux-gnu").unwrap();
    assert_eq!(i686_target, TargetData::i686_linux());
    let mut w_i686 = make_world(i686_target);
    assert_eq!(
        compute_layout(&mut w_i686, TermId::U64, &mut fuel).unwrap(),
        TypeLayout { size: 8, align: 4 }
    );
    assert_eq!(
        compute_layout(&mut w_i686, TermId::I64, &mut fuel).unwrap(),
        TypeLayout { size: 8, align: 4 }
    );
    assert_eq!(
        compute_layout(&mut w_i686, TermId::F64, &mut fuel).unwrap(),
        TypeLayout { size: 8, align: 4 }
    );
    assert_eq!(
        compute_layout(&mut w_i686, pair_u64_ty, &mut fuel).unwrap(),
        TypeLayout { size: 12, align: 4 }
    );
    assert_eq!(
        compute_field_offset(&mut w_i686, pair_u64_ty, s_val, &mut fuel).unwrap(),
        4
    );
    assert_eq!(
        compute_layout(&mut w_i686, pair_f64_ty, &mut fuel).unwrap(),
        TypeLayout { size: 12, align: 4 }
    );
    assert_eq!(
        compute_field_offset(&mut w_i686, pair_f64_ty, s_val, &mut fuel).unwrap(),
        4
    );

    // x86_64 Linux & Win32 MSVC keep 8-byte ABI alignment for `i64`/`u64`/`f64`.
    for triple in ["x86_64-unknown-linux-gnu", "i686-pc-windows-msvc"] {
        let mut w = make_world(TargetData::for_triple(triple).unwrap());
        assert_eq!(
            compute_layout(&mut w, pair_u64_ty, &mut fuel).unwrap(),
            TypeLayout { size: 16, align: 8 },
            "triple {triple}"
        );
        assert_eq!(
            compute_field_offset(&mut w, pair_u64_ty, s_val, &mut fuel).unwrap(),
            8,
            "triple {triple}"
        );
        assert_eq!(
            compute_layout(&mut w, pair_f64_ty, &mut fuel).unwrap(),
            TypeLayout { size: 16, align: 8 },
            "triple {triple}"
        );
    }
}
