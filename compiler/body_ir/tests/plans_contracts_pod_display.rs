use body_ir::*;
use pattern_automata::{
    Binding, BitInterval, BitValue, CharInterval, CompileBudget, DagBuilder, ErrorTag, FiniteInt,
    IntInterval, LenInterval, LowerPoint, Place, SwitchKind, TypeDesc, UpperPoint, VariantTag,
};
use semantic_pool::{RuntimeAtom, ThreadId};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::thread;

fn closed(core: TermId) -> TypeRef {
    TypeRef {
        core,
        env: RuntimeEnvId::EMPTY,
    }
}

fn span(s: u32, e: u32) -> SourceRange {
    SourceRange::new(s, e)
}

#[test]
fn compact_match_plan_flattens_all_switch_kinds_and_places() {
    let pool = SemanticPool::new();
    let tid = ThreadId(0);

    let mut dag_builder = DagBuilder::new(CompileBudget::default());
    let fail = dag_builder.fail().unwrap();
    let leaf0 = dag_builder
        .leaf(
            0,
            vec![Binding {
                name: "x".to_string(),
                place: Place::root()
                    .tuple_field(0)
                    .record_field("field_a")
                    .optional_inner()
                    .error_ok_inner()
                    .variant_tuple_field(VariantTag::named("SomeTag"), 2)
                    .variant_record_field(VariantTag::discrete(-7), "payload")
                    .list_elem(1)
                    .list_rest(2)
                    .bit_slice(0, 8, TypeDesc::BitVec(8))
                    .case_payload(9),
            }],
        )
        .unwrap();
    let leaf1 = dag_builder.leaf(1, Vec::new()).unwrap();
    let bind0 = dag_builder
        .bind(
            0,
            vec![Binding {
                name: "y".to_string(),
                place: Place::root().error_err_inner(),
            }],
            leaf0,
        )
        .unwrap();
    let guard0 = dag_builder
        .guard_check(
            3,
            vec![Binding {
                name: "g".to_string(),
                place: Place::root(),
            }],
            bind0,
            leaf1,
        )
        .unwrap();

    let sw_bool = dag_builder
        .switch(
            Place::root(),
            SwitchKind::Bool {
                on_false: fail,
                on_true: guard0,
            },
        )
        .unwrap();
    let sw_opt = dag_builder
        .switch(
            Place::root(),
            SwitchKind::Optional {
                on_null: leaf1,
                on_present: sw_bool,
            },
        )
        .unwrap();
    let mut err_cases = BTreeMap::new();
    err_cases.insert(ErrorTag::new("AllocErr"), leaf1);
    let sw_err = dag_builder
        .switch(
            Place::root(),
            SwitchKind::Error {
                on_ok: sw_opt,
                cases: err_cases,
                default_err: Some(fail),
            },
        )
        .unwrap();
    let mut enum_cases = BTreeMap::new();
    enum_cases.insert(VariantTag::named("Alpha"), sw_err);
    enum_cases.insert(VariantTag::discrete(i128::MIN + 5), leaf1);
    let sw_enum = dag_builder
        .switch(
            Place::root(),
            SwitchKind::Enum {
                cases: enum_cases,
                default: Some(fail),
            },
        )
        .unwrap();
    let sw_int = dag_builder
        .switch(
            Place::root(),
            SwitchKind::Int {
                cases: vec![
                    (
                        IntInterval {
                            lo: LowerPoint::NegInf,
                            hi: UpperPoint::Finite(FiniteInt::from_i128(-10)),
                        },
                        sw_enum,
                    ),
                    (
                        IntInterval {
                            lo: LowerPoint::Finite(FiniteInt::from_u128(u128::MAX - 1)),
                            hi: UpperPoint::PosInf,
                        },
                        leaf1,
                    ),
                ],
                default: Some(fail),
            },
        )
        .unwrap();
    let sw_char = dag_builder
        .switch(
            Place::root(),
            SwitchKind::Char {
                cases: vec![(CharInterval { lo: 'a', hi: 'z' }, sw_int)],
                default: Some(fail),
            },
        )
        .unwrap();
    let sw_len = dag_builder
        .switch(
            Place::root(),
            SwitchKind::ListLen {
                cases: vec![
                    (LenInterval::exact(0), leaf1),
                    (LenInterval::at_least(1), sw_char),
                ],
                default: None,
            },
        )
        .unwrap();
    let sw_bits = dag_builder
        .switch(
            Place::root(),
            SwitchKind::BitSlice {
                lo: 0,
                hi: 72,
                cases: vec![(
                    BitInterval::new(
                        BitValue::from_u64(72, 0x1234).unwrap(),
                        BitValue::from_u64(72, 0xFFFF).unwrap(),
                    ),
                    sw_len,
                )],
                default: Some(fail),
            },
        )
        .unwrap();
    let root_node = dag_builder
        .switch(
            Place::root(),
            SwitchKind::Case {
                id: 7,
                is_predicate: true,
                on_miss: fail,
                on_hit: sw_bits,
            },
        )
        .unwrap();
    let dag = dag_builder.finalize(root_node);

    let mut plan = CompactMatchPlan::from_decision_dag(
        closed(TermId::I64),
        MatchPlanFlags::EXHAUSTIVE | MatchPlanFlags::EXACT,
        &dag,
        &[2, 5],
        |s| pool.intern_sym(tid, s),
    );
    let place_idx = plan.encode_place(&Place::root(), &mut |s| pool.intern_sym(tid, s));
    plan.list_views.push(CompactListViewOps {
        place_extra: place_idx,
        protocol: DeclId(10),
        mode_raw: ListObservationMode::StableProtocol as u8,
        flags: CompactListViewOps::FLAG_BY_VALUE,
        _pad: 0,
        size_type: TermId::USIZE,
        element_type: TermId::U8,
        rest_type: OptTermId::NONE,
        length_method: DeclId(11).some(),
        element_method: DeclId(12).some(),
        rest_method: OptDeclId::NONE,
    });
    let bind_idx = ExtraIdx::from_usize(plan.dag_extra.len());
    plan.dag_extra.extend_from_slice(&[1, 0]);
    plan.case_views.push(CompactCaseViewOps {
        id: 7,
        place_extra: place_idx,
        declaration: DeclId(20),
        bindings_extra: bind_idx,
        payload_type: TermId::BOOL,
        is_predicate: 1,
        _pad: [0; 3],
    });
    plan.view_calls.push(body_ir::CompactViewCall {
        place_extra: place_idx,
        kind: body_ir::view_call_kind::CASE,
        flags: 0,
        _pad: 0,
        key: 7,
        observe_local: LocalIdx(0),
        call_expr_raw: 42,
    });

    let pref = plan.as_ref();
    assert_eq!(pref.dag_nodes.len(), dag.node_count());
    assert_eq!(pref.unreachable_arms, &[2, 5]);
    assert_eq!(pref.view_calls.len(), 1);
    assert_eq!(pref.view_calls[0].key, 7);
    assert_eq!(pref.view_calls[0].call_expr_raw, 42);
    assert!(pref.flags.contains(MatchPlanFlags::EXHAUSTIVE));
    assert!(pref.list_views[0].by_value());
    assert!(!pref.list_views[0].endless());
    assert_eq!(
        pref.list_views[0].mode(),
        Some(ListObservationMode::StableProtocol)
    );
    assert!(pref.case_views[0].is_predicate());
    assert_eq!(
        pref.case_views[0]
            .bindings(pref.dag_extra)
            .collect::<Vec<_>>(),
        vec![LocalIdx(0)]
    );

    // Verify root is Case -> BitSlice -> ListLen -> Char -> Int -> Enum -> Error -> Optional -> Bool -> GuardCheck -> Bind -> Leaf
    let mut visited_kinds = Vec::new();
    for i in 0..pref.dag_nodes.len() {
        match pref.node_view(i as u32) {
            CompactDagNodeView::Fail => visited_kinds.push("fail"),
            CompactDagNodeView::Leaf { bindings_raw, .. } => {
                visited_kinds.push("leaf");
                for b in decode_bindings(bindings_raw) {
                    if pool.sym_str(b.name) == "x" {
                        let steps: Vec<_> = pref.place_steps(b.place_extra).collect();
                        assert_eq!(steps.len(), 10);
                        assert!(matches!(steps[0], CompactPlaceStep::TupleField(0)));
                        assert!(matches!(steps[9], CompactPlaceStep::CasePayload(9)));
                    }
                }
            }
            CompactDagNodeView::Bind { .. } => visited_kinds.push("bind"),
            CompactDagNodeView::GuardCheck { guard_id, .. } => {
                assert_eq!(guard_id, 3);
                visited_kinds.push("guard");
            }
            CompactDagNodeView::Switch { kind, .. } => match kind {
                CompactSwitchView::Bool { .. } => visited_kinds.push("bool"),
                CompactSwitchView::Optional { .. } => visited_kinds.push("opt"),
                CompactSwitchView::Error { .. } => {
                    assert_eq!(kind.error_cases().unwrap().len(), 1);
                    visited_kinds.push("err");
                }
                CompactSwitchView::Enum { .. } => {
                    let cases: Vec<_> = kind.enum_cases().unwrap().collect();
                    assert_eq!(cases.len(), 2);
                    assert!(
                        cases
                            .iter()
                            .any(|(t, _)| *t == CompactVariantTag::Discrete(i128::MIN + 5))
                    );
                    visited_kinds.push("enum");
                }
                CompactSwitchView::Int { .. } => {
                    let cases: Vec<_> = kind.int_cases().unwrap().collect();
                    assert_eq!(cases.len(), 2);
                    assert_eq!(cases[0].lo, LowerPoint::NegInf);
                    assert_eq!(cases[1].hi, UpperPoint::PosInf);
                    visited_kinds.push("int");
                }
                CompactSwitchView::Char { .. } => {
                    let cases: Vec<_> = kind.char_cases().unwrap().collect();
                    assert_eq!(cases[0].lo, 'a');
                    assert_eq!(cases[0].hi, 'z');
                    visited_kinds.push("char");
                }
                CompactSwitchView::ListLen { .. } => {
                    let cases: Vec<_> = kind.list_len_cases().unwrap().collect();
                    assert_eq!(cases[0].max_inclusive, Some(0));
                    assert_eq!(cases[1].max_inclusive, None);
                    visited_kinds.push("len");
                }
                CompactSwitchView::BitSlice { lo, hi, .. } => {
                    assert_eq!((lo, hi), (0, 72));
                    let cases: Vec<_> = kind.bit_slice_cases().unwrap().collect();
                    assert_eq!(cases[0].width, 72);
                    assert_eq!(cases[0].lo_words_u32[0], 0x1234);
                    visited_kinds.push("bits");
                }
                CompactSwitchView::Case {
                    id, is_predicate, ..
                } => {
                    assert_eq!(id, 7);
                    assert!(is_predicate);
                    visited_kinds.push("case");
                }
                CompactSwitchView::Unknown(u) => panic!("unknown switch {u}"),
            },
            CompactDagNodeView::Unknown(u) => panic!("unknown node {u}"),
        }
    }
    for req in [
        "fail", "leaf", "bind", "guard", "bool", "opt", "err", "enum", "int", "char", "len",
        "bits", "case",
    ] {
        assert!(
            visited_kinds.contains(&req),
            "missing {req} in {visited_kinds:?}"
        );
    }
}

#[test]
fn cmtt_hygienic_splice_and_full_pod_roundtrip_and_display() {
    let pool = SemanticPool::new();
    let tid = ThreadId(0);
    let sym_in = pool.intern_sym(tid, "input_x");
    let sym_tmp = pool.intern_sym(tid, "tmp");
    let sym_lbl = pool.intern_sym(tid, "positive_check");
    let sym_case = pool.intern_sym(tid, "fast_path");
    let env_custom = pool.intern_env(tid, &[RuntimeAtom::local(5, 0)]);

    // Build a CMTT BodyFragment: `let tmp = input_x + 1; tmp`
    let mut fb = BodyIrBuilder::new(
        AnalUnitId(100),
        DeclId(100),
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        span(10, 30),
    );
    let f_port_local = fb.push_local(LocalMeta::new(
        closed(TermId::I64),
        sym_in.some(),
        LocalFlags::empty(),
        0,
    ));
    let f_tmp_local = fb.push_local(LocalMeta::new(
        closed(TermId::I64),
        sym_tmp.some(),
        LocalFlags::empty(),
        1,
    ));
    let f_e_port = fb.emit_local(f_port_local, closed(TermId::I64), span(15, 20));
    let f_e_one = fb.emit_lit_i64(1, closed(TermId::I64), span(23, 24));
    let f_e_add = fb.emit_int_binary(
        IntegerOp::Add,
        f_e_port,
        f_e_one,
        closed(TermId::I64),
        span(15, 24),
    );
    let f_e_let = fb.emit_let(f_tmp_local, f_e_add, closed(TermId::UNIT), span(11, 25));
    let f_e_read = fb.emit_local(f_tmp_local, closed(TermId::I64), span(26, 29));
    let f_root = fb.emit_block(&[f_e_let], f_e_read, closed(TermId::I64), span(10, 30));
    let frag = BodyFragment {
        ir: fb.finish(f_root),
        context: Box::new([FragmentContextEntry {
            local: f_port_local,
            ty: closed(TermId::I64),
        }]),
        ports: Box::new([FragmentPortEntry {
            name: sym_in,
            fragment_local: f_port_local,
            default_caller_local: LocalIdx::NONE,
        }]),
        capture_outer_locals: Box::new([]),
        result_ty: closed(TermId::I64),
    };

    // Build outer function with contracts, env_params, match_plan, quote_fragment, and hygienic splice!
    let mut b = BodyIrBuilder::new(
        AnalUnitId(200),
        DeclId(200),
        FunctionPhase::Runtime,
        SafetyLevel::Verified,
        ContractBoundary::Public,
        span(0, 200),
    );
    let caller_x = b.push_param(closed(TermId::I64), sym_in.some(), false);
    let snap_x = b.push_local(LocalMeta::new(
        closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let env_alloc = b.push_env_param(
        DeclId(201),
        0,
        TypeRef {
            core: TermId::TY_PTR_U8,
            env: env_custom,
        },
        OptSymId::NONE,
    );
    let e_alloc = b.emit_local(
        env_alloc,
        TypeRef {
            core: TermId::TY_PTR_U8,
            env: env_custom,
        },
        span(1, 5),
    );
    b.push_runtime_delivery(0, e_alloc);
    b.push_return_empty_replacement(span(180, 190), DeclId(202));

    let frag_idx = b.push_quote_fragment(frag.clone());

    // Hygienically splice `frag` binding `input_x -> caller_x`!
    let spliced_root = b.splice_fragment(&frag, &[(sym_in, caller_x)], span(50, 60));

    // Attach contracts referencing expressions in the same BodyIr pool.
    let e_zero = b.emit_lit_i64(0, closed(TermId::I64), span(61, 62));
    let e_x = b.emit_local(caller_x, closed(TermId::I64), span(63, 64));
    let e_req = b.emit_binary(
        RawOp::SCALAR_GE,
        e_x,
        e_zero,
        closed(TermId::BOOL),
        span(61, 64),
    );
    let e_post = b.emit_binary(
        RawOp::SCALAR_GT,
        spliced_root,
        e_zero,
        closed(TermId::BOOL),
        span(65, 68),
    );
    let e_eff_empty = b.emit_mem_effect_atomic(
        AtomicMemoryEffectKind::Empty,
        ExprId::NONE,
        ExprId::NONE,
        closed(TermId::MEMORY_EFFECT),
        span(70, 75),
    );
    let e_mv = b.emit_memory_view_root(
        MemoryRootKind::Heap,
        closed(TermId::MEMORY_VIEW),
        span(76, 80),
    );

    b.set_preconditions(&[e_req]);
    b.set_postconditions(&[e_post]);
    b.set_decreases(&[e_x]);
    b.set_result_reachability(&[ReachabilityEntry {
        view: e_mv,
        source: span(76, 80),
        success_only: false,
    }]);
    b.add_entry_snapshot(caller_x, snap_x);
    b.add_default(0, e_zero);
    b.set_outcomes_conditional(
        vec![
            CompactOutcomeCase {
                label: sym_case.some(),
                condition: e_req,
                effect: e_eff_empty,
                source: span(70, 75),
            },
            CompactOutcomeCase {
                label: OptSymId::NONE,
                condition: ExprId::NONE,
                effect: e_eff_empty,
                source: span(75, 80),
            },
        ],
        span(70, 80),
    );
    b.add_predicate_label(e_req, sym_lbl);

    // Attach a compact match plan too.
    let mut db = DagBuilder::new(CompileBudget::default());
    let l0 = db.leaf(0, Vec::new()).unwrap();
    let dag = db.finalize(l0);
    let mp = CompactMatchPlan::from_decision_dag(
        closed(TermId::I64),
        MatchPlanFlags::EXHAUSTIVE,
        &dag,
        &[],
        |s| pool.intern_sym(tid, s),
    );
    let mp_idx = b.push_match_plan(mp);
    let pw = b.pat_wild(span(90, 91));
    let e_match = b.emit_match(
        spliced_root,
        mp_idx,
        &[MatchArmRef {
            pattern: pw,
            guard: ExprId::NONE,
            body: spliced_root,
        }],
        closed(TermId::I64),
        span(85, 95),
    );
    let e_quote_ref = b.emit_quote_expr(
        frag_idx,
        &[PortBinding {
            port: sym_in,
            local: caller_x,
        }],
        closed(TermId::UNIT),
        span(96, 99),
    );
    let root = b.emit_block(&[e_quote_ref], e_match, closed(TermId::I64), span(0, 200));
    let body = b.finish(root);

    // Verify hygienic splice:
    // - `caller_x` was LocalIdx(0), `snap_x` LocalIdx(1), `env_alloc` LocalIdx(2)
    // - spliced fragment's internal `tmp` got fresh LocalIdx(3), NEVER colliding with caller locals!
    assert_eq!(body.locals.len(), 4);
    assert_eq!(body.locals[3].name, sym_tmp.some());
    // - spliced spans are generated provenance entries resolving back to original spans!
    let spliced_span = body.span(spliced_root);
    assert!(source_range_expansion_index(spliced_span).is_some());
    assert_eq!(
        resolve_original_source_range(spliced_span, &body.expansions),
        Some(span(10, 30))
    );

    // Zero-copy Pod round-trip!
    let pod_bytes = write_body_ir_aligned(&body);
    let body_ref = BodyIrRef::from_bytes(pod_bytes.as_bytes()).expect("valid Pod bytes");
    let reconstructed = body_ref.to_owned();
    assert_eq!(body, reconstructed);

    // Verify Display output is identical between owned BodyIr and zero-copy Pod BodyIrRef!
    struct NamedDecls;
    impl DeclNameResolver for NamedDecls {
        fn fmt_decl(&self, decl: DeclId, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "pkg.fn_{}", decl.0)
        }
    }
    let s_owned = BodyIrDisplay::with_decl_resolver(body.as_ref(), &pool, &NamedDecls).to_string();
    let s_pod = BodyIrDisplay::with_decl_resolver(body_ref, &pool, &NamedDecls).to_string();
    assert_eq!(s_owned, s_pod);
    assert!(s_owned.contains("pkg.fn_200"));
    assert!(s_owned.contains("\"positive_check\""));
    assert!(s_owned.contains("\"fast_path\""));
}

#[test]
fn pod_corruption_and_alignment_rejected_cleanly() {
    let mut b = BodyIrBuilder::new(
        AnalUnitId(1),
        DeclId(1),
        FunctionPhase::Runtime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        span(0, 10),
    );
    let root = b.emit_lit_i64(42, closed(TermId::I64), span(0, 2));
    let body = b.finish(root);
    let aligned = write_body_ir_aligned(&body);
    let raw = aligned.as_bytes();

    // 1. Truncated header
    assert_eq!(
        BodyIrRef::from_bytes(&raw[..16]).unwrap_err(),
        PodError::Truncated
    );

    // 2. Misaligned slice (offset +1 breaks 8-byte alignment)
    assert_eq!(
        BodyIrRef::from_bytes(&raw[1..]).unwrap_err(),
        PodError::Misaligned
    );

    // 3. Bad magic
    let mut bad_magic = raw.to_vec();
    bad_magic[0] = b'X';
    let bad_magic = AlignedPodBytes::from_slice(&bad_magic);
    assert_eq!(
        BodyIrRef::from_bytes(bad_magic.as_bytes()).unwrap_err(),
        PodError::BadMagic(*b"XDIR")
    );

    // 4. Unsupported version
    let mut bad_ver = raw.to_vec();
    bad_ver[4..8].copy_from_slice(&99u32.to_le_bytes());
    let bad_ver = AlignedPodBytes::from_slice(&bad_ver);
    assert_eq!(
        BodyIrRef::from_bytes(bad_ver.as_bytes()).unwrap_err(),
        PodError::UnsupportedVersion(99)
    );

    // 5. Truncated payload (claiming total_bytes larger than buffer)
    let truncated = AlignedPodBytes::from_slice(&raw[..raw.len() - 8]);
    assert_eq!(
        BodyIrRef::from_bytes(truncated.as_bytes()).unwrap_err(),
        PodError::Truncated
    );
}

#[test]
fn body_ir_budget_backpressure_and_wakeup() {
    let budget = Arc::new(BodyIrBudget::new(1024));
    assert_eq!(budget.max_bytes(), 1024);
    assert_eq!(budget.in_flight_bytes(), 0);

    // Oversized single body still makes progress when in_flight == 0
    {
        let big = budget
            .try_acquire(2048)
            .expect("empty budget admits oversized body");
        assert_eq!(budget.in_flight_bytes(), 2048);
        assert!(budget.is_over_budget());
        assert!(budget.try_acquire(1).is_none());
        drop(big);
    }
    assert_eq!(budget.in_flight_bytes(), 0);
    assert_eq!(budget.peak_bytes(), 2048);

    // Multi-threaded blocking acquire woken by release
    let lease = budget.try_acquire(900).unwrap();
    let b_clone = Arc::clone(&budget);
    let waiter = thread::spawn(move || {
        let l2 = b_clone.acquire_blocking(500);
        assert_eq!(l2.bytes(), 500);
        drop(l2);
    });
    // Release first lease -> wakes waiter immediately.
    drop(lease);
    waiter.join().unwrap();
    assert_eq!(budget.in_flight_bytes(), 0);
}
