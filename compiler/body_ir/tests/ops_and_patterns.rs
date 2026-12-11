use body_ir::*;
use semantic_pool::{RuntimeAtom, ThreadId};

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
fn roundtrip_all_expr_op_families() {
    let pool = SemanticPool::new();
    let tid = ThreadId(0);
    let sym_hello = pool.intern_sym(tid, "hello \"world\"\n");
    let sym_foo = pool.intern_sym(tid, "foo");
    let sym_num = pool.intern_sym(tid, "12345678901234567890");
    let sym_port = pool.intern_sym(tid, "x_port");
    let env1 = pool.intern_env(tid, &[RuntimeAtom::local(1, 0)]);

    let mut b = BodyIrBuilder::new(
        AnalUnitId(42),
        DeclId(7),
        FunctionPhase::Runtime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        span(0, 500),
    );
    let p0 = b.push_param(closed(TermId::I64), sym_foo.some(), false);
    let l1 = b.push_local(LocalMeta::new(
        closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let loop_lbl = b.push_local(LocalMeta::new(
        closed(TermId::UNIT),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        1,
    ));

    let ty_i64 = closed(TermId::I64);
    let ty_bool = closed(TermId::BOOL);
    let ty_unit = closed(TermId::UNIT);
    let ty_type = closed(TermId::TYPE);

    // --- Group A: literals, locals, functions, frozen/staged values ---
    let e_unit = b.emit_unit(ty_unit, span(1, 2));
    let e_bool = b.emit_lit_bool(true, ty_bool, span(2, 3));
    let e_char = b.emit_lit_char('λ', closed(TermId::CHAR), span(3, 4));
    let e_f16 = b.emit_lit_f16(0x3c00, closed(TermId::F16), span(4, 5));
    let e_bf16 = b.emit_lit_bf16(0x3f80, closed(TermId::BF16), span(5, 6));
    let e_f32 = b.emit_lit_f32(1.5f32.to_bits(), closed(TermId::F32), span(6, 7));
    let e_f64 = b.emit_lit_f64((-2.25f64).to_bits(), closed(TermId::F64), span(7, 8));
    let e_i64 = b.emit_lit_i64(-999_999_999_999, ty_i64, span(8, 9));
    let e_u64 = b.emit_lit_u64(u64::MAX - 5, closed(TermId::U64), span(9, 10));
    let e_str = b.emit_lit_str(sym_hello, closed(TermId::STR), span(10, 11));
    let e_sym = b.emit_lit_sym(sym_foo, closed(TermId::SYMBOL), span(11, 12));
    let e_term = b.emit_lit_term(TermId::VAL_INT_1, closed(TermId::INTEGER), span(12, 13));
    let e_pnum = b.emit_lit_pending_num(true, true, sym_num, closed(TermId::FLOAT), span(13, 14));
    let e_local = b.emit_local(p0, ty_i64, span(14, 15));
    let e_fn = b.emit_function(DeclId(99), ty_unit, span(15, 16));
    let e_tyval = b.emit_type_value(
        TypeRef {
            core: TermId::U8,
            env: env1,
        },
        ty_type,
        span(16, 17),
    );
    let e_ctval = b.emit_comptime_value(closed(TermId::VAL_TRUE), ty_bool, span(17, 18));
    let e_stval = b.emit_staged_value(closed(TermId::VAL_INT_0), ty_i64, span(18, 19));

    // --- Group B: optional, error results, algebraic effects ---
    let e_opt_some = b.emit_optional_present(e_i64, closed(TermId::TY_OPT_U8), span(20, 21));
    let e_opt_none = b.emit_optional_absent(closed(TermId::TY_OPT_U8), span(21, 22));
    let e_err_conv = b.emit_error_convert(ErrorConversion::Embed, e_i64, ty_i64, span(22, 23));
    let e_eff_res = b.emit_effect_resume(e_i64, ty_i64, span(23, 24));
    let eff_op = EffectOp {
        declaration: DeclId(300),
        arguments: ExtraSlice { start: 10, len: 2 },
    };
    let e_eff_comp = b.emit_effect_computation(&[eff_op], e_i64, ty_i64, span(24, 25));
    let e_eff_run = b.emit_effect_run(e_eff_comp, &[0, 2], ty_i64, span(25, 26));
    let e_eff_req = b.emit_effect_request(
        eff_op,
        EffectAbi::DirectPassing,
        3,
        ty_i64,
        &[e_i64, e_u64],
        ty_i64,
        span(26, 27),
    );
    let pat_w = b.pat_wild(span(27, 28));
    let arm_h = MatchArmRef {
        pattern: pat_w,
        guard: e_bool,
        body: e_eff_res,
    };
    let e_eff_handle = b.emit_effect_handle(
        e_eff_comp,
        &[EffectHandlerInput {
            operation: eff_op,
            abi: EffectAbi::Capturing,
            is_inline: false,
            fallback: Some(1),
            signature: ty_i64,
            arms: &[arm_h],
        }],
        &[eff_op],
        ty_i64,
        span(28, 29),
    );

    // --- Group C: bindings, control flow, calls, intrinsic, dyn ---
    let e_let = b.emit_let(l1, e_i64, ty_unit, span(30, 31));
    let e_let_pat = b.emit_let_pattern(pat_w, e_i64, e_bool, e_unit, ty_unit, span(31, 32));
    let e_assign_local = b.emit_assign(l1, &[], e_local, ty_unit, span(32, 33));
    let e_assign_place = b.emit_assign(
        l1,
        &[
            PlaceField {
                owner: FieldOwner::Nominal(DeclId(50)),
                index: 1,
            },
            PlaceField {
                owner: FieldOwner::Anonymous,
                index: 0,
            },
        ],
        e_local,
        ty_unit,
        span(33, 34),
    );
    let e_if = b.emit_if(e_bool, e_i64, e_local, ty_i64, span(34, 35));
    let e_match = b.emit_match(e_i64, MatchPlanIdx::NONE, &[arm_h], ty_i64, span(35, 36));
    let e_brk = b.emit_break(loop_lbl, closed(TermId::NEVER), span(36, 37));
    let e_cont = b.emit_continue(loop_lbl, closed(TermId::NEVER), span(37, 38));
    let e_loop = b.emit_loop(loop_lbl, e_brk, ty_unit, span(38, 39));
    let e_ret = b.emit_return(e_i64, closed(TermId::NEVER), span(39, 40));
    let e_disc = b.emit_discard(e_i64, ty_unit, span(40, 41));
    let e_unsafe = b.emit_unsafe_scope(e_i64, ty_i64, span(41, 42));
    let e_call_simple = b.emit_call(
        e_fn,
        &[
            CallArgument::value_arg(0, e_i64),
            CallArgument::value_arg(1, e_local),
        ],
        &[],
        &[],
        ty_i64,
        span(42, 43),
    );
    let e_call_full = b.emit_call(
        e_fn,
        &[CallArgument {
            passing: ArgumentPassing::ComptimeReferenceNoRebind,
            is_default: true,
            parameter: 2,
            value: e_local,
        }],
        &[e_u64],
        &[p0],
        ty_i64,
        span(43, 44),
    );
    let e_intr = b.emit_intrinsic(
        DeclId(400),
        5,
        Some(IntrinsicBinding {
            comptime: true,
            operation_id: 77,
            sig_kind: IntrinsicSigKind::Concrete,
            sig_term: TermId::F64,
        }),
        &[e_f64],
        closed(TermId::F64),
        span(44, 45),
    );
    let e_dyn_cast = b.emit_dyn_cast(
        e_local,
        DeclId(410),
        ExtraSlice { start: 1, len: 1 },
        ty_i64,
        true,
        &[e_u64],
        &[TypeRef {
            core: TermId::U64,
            env: env1,
        }],
        ty_i64,
        span(45, 46),
    );
    let e_dyn_call = b.emit_dyn_call(
        e_dyn_cast,
        DeclId(410),
        ExtraSlice { start: 1, len: 1 },
        DeclId(411),
        false,
        &[CallArgument::value_arg(0, e_i64)],
        &[p0],
        ty_i64,
        span(46, 47),
    );
    let e_call_prep = b.emit_call_prep(&[e_let], e_call_simple, ty_i64, span(47, 48));

    // --- Group D: aggregates, projections, closures, callable instances ---
    let e_tup = b.emit_tuple(&[e_i64, e_bool], ty_unit, span(50, 51));
    let e_arr = b.emit_array(&[e_i64, e_local], ty_unit, span(51, 52));
    let e_tlist = b.emit_type_list(&[e_tyval], ty_unit, span(52, 53));
    let e_rec = b.emit_record(DeclId(50), &[e_i64, e_bool], ty_unit, span(53, 54));
    let e_arec = b.emit_anon_record(&[e_i64], ty_unit, span(54, 55));
    let e_obj = b.emit_object(
        &[
            ObjectEntry {
                name: OptSymId::NONE,
                value: e_i64,
            },
            ObjectEntry {
                name: sym_foo.some(),
                value: e_str,
            },
        ],
        closed(TermId::OBJECT),
        span(55, 56),
    );
    let e_var_u = b.emit_variant(DeclId(60), 0, &[], ty_unit, span(56, 57));
    let e_var_p = b.emit_variant(DeclId(60), 2, &[e_i64], ty_unit, span(57, 58));
    let e_fld_fast = b.emit_field(e_rec, OptDeclId::NONE, 1, ty_bool, span(58, 59));
    let e_fld_expl = b.emit_field(e_rec, DeclId(50).some(), 0, ty_i64, span(59, 60));
    let e_afld_fast = b.emit_anon_field(e_arec, OptSymId::NONE, 0, ty_i64, span(60, 61));
    let e_afld_expl = b.emit_anon_field(e_arec, sym_foo.some(), 0, ty_i64, span(61, 62));
    let e_nfld = b.emit_named_field(e_arec, sym_foo, ty_i64, span(62, 63));
    let e_clos = b.emit_closure(
        &[p0],
        &[CaptureSpec {
            binding: l1,
            ty: ty_i64,
            initializer: e_i64,
        }],
        e_local,
        ty_unit,
        span(63, 64),
    );
    let e_fn_inst = b.emit_function_instance(
        DeclId(99),
        ExtraSlice { start: 4, len: 2 },
        ty_unit,
        span(64, 65),
    );
    let e_tm = b.emit_trait_method(
        DeclId(70),
        DeclId(71),
        ExtraSlice { start: 0, len: 1 },
        ExtraSlice { start: 2, len: 1 },
        ty_i64,
        ty_unit,
        span(65, 66),
    );
    let e_av = b.emit_associated_value(
        DeclId(70),
        DeclId(72),
        ExtraSlice { start: 0, len: 0 },
        ty_i64,
        ty_i64,
        span(66, 67),
    );
    let e_ct_inst = b.emit_comptime_fn_instance(
        DeclId(80),
        &ClauseOperandsInput {
            statements: vec![e_let],
            arguments: vec![e_tyval],
            observations: vec![(0, TermId::U8)],
        },
        ty_unit,
        span(67, 68),
    );
    let nf_arg_complex = NormalFormArgumentInput::List {
        source: span(68, 69),
        items: vec![
            NormalFormArgumentInput::Value(e_tyval),
            NormalFormArgumentInput::ListSpread(e_tlist),
            NormalFormArgumentInput::Literal {
                source: span(68, 69),
                value: ContextualLiteral::Integer {
                    spelling: sym_num,
                    negative: true,
                },
            },
            NormalFormArgumentInput::Tuple {
                source: span(68, 69),
                items: vec![NormalFormArgumentInput::Literal {
                    source: span(68, 69),
                    value: ContextualLiteral::Symbol(sym_foo),
                }],
            },
            NormalFormArgumentInput::If {
                source: span(68, 69),
                condition: e_bool,
                then_input: Box::new(NormalFormArgumentInput::Literal {
                    source: span(68, 69),
                    value: ContextualLiteral::Unit,
                }),
                else_input: Box::new(NormalFormArgumentInput::Literal {
                    source: span(68, 69),
                    value: ContextualLiteral::Null,
                }),
            },
            NormalFormArgumentInput::Block {
                source: span(68, 69),
                statements: vec![e_let],
                result: Some(Box::new(NormalFormArgumentInput::Value(e_i64))),
            },
            NormalFormArgumentInput::Match {
                source: span(68, 69),
                value: e_i64,
                arms: vec![NormalMatchArmInput {
                    pattern: pat_w,
                    guard: ExprId::NONE,
                    body: NormalFormArgumentInput::Literal {
                        source: span(68, 69),
                        value: ContextualLiteral::Float {
                            spelling: sym_num,
                            negative: false,
                        },
                    },
                }],
            },
        ],
    };
    let nf_plan = NormalFormInputPlanInput {
        order: vec![0],
        bindings: vec![p0],
        preparations: vec![NormalFormPreparation {
            before: 0,
            expression: e_let,
        }],
    };
    let e_planned = b.emit_planned_fn_instance(
        DeclId(81),
        &[nf_arg_complex.clone()],
        Some(&nf_plan),
        ty_unit,
        span(68, 69),
    );
    let e_bmeta = b.emit_build_metadata(
        0xDEAD_BEEF_CAFE_BABE,
        e_sym,
        &[BuildMetadataEntry {
            key: sym_foo,
            id: 0x1234_5678_9ABC_DEF0,
            term: TermId::STR.some(),
        }],
        ty_unit,
        span(69, 70),
    );

    // --- Group E: arithmetic, comparisons, logic, bit vectors ---
    let e_ineg = b.emit_int_neg(e_i64, ty_i64, span(70, 71));
    let mut int_bin_ids = Vec::new();
    for &iop in &[
        IntegerOp::Add,
        IntegerOp::Subtract,
        IntegerOp::Multiply,
        IntegerOp::DivideTrunc,
        IntegerOp::RemainderTrunc,
        IntegerOp::Equal,
        IntegerOp::NotEqual,
        IntegerOp::Less,
        IntegerOp::LessEqual,
        IntegerOp::Greater,
        IntegerOp::GreaterEqual,
    ] {
        int_bin_ids.push((
            iop,
            b.emit_int_binary(iop, e_i64, e_local, ty_i64, span(71, 72)),
        ));
    }
    let e_fneg = b.emit_float_neg(e_f64, closed(TermId::F64), span(72, 73));
    let mut flt_bin_ids = Vec::new();
    for &fop in &[
        FloatOp::Add,
        FloatOp::Subtract,
        FloatOp::Multiply,
        FloatOp::Divide,
        FloatOp::Remainder,
    ] {
        flt_bin_ids.push((
            fop,
            b.emit_float_binary(fop, e_f64, e_f64, closed(TermId::F64), span(73, 74)),
        ));
    }
    let e_seq = b.emit_binary(RawOp::SCALAR_EQ, e_i64, e_local, ty_bool, span(74, 75));
    let e_teq = b.emit_binary(RawOp::TEMPLATE_EQ, e_fn, e_fn, ty_bool, span(75, 76));
    let e_sle = b.emit_binary(RawOp::SCALAR_LE, e_i64, e_local, ty_bool, span(76, 77));
    let e_slt = b.emit_binary(RawOp::SCALAR_LT, e_i64, e_local, ty_bool, span(77, 78));
    let e_sgt = b.emit_binary(RawOp::SCALAR_GT, e_i64, e_local, ty_bool, span(78, 79));
    let e_sge = b.emit_binary(RawOp::SCALAR_GE, e_i64, e_local, ty_bool, span(79, 80));
    let e_beq = b.emit_binary(RawOp::BIT_EQ, e_i64, e_local, ty_bool, span(80, 81));
    let e_not = b.emit_not(e_bool, ty_bool, span(81, 82));
    let e_and = b.emit_binary(RawOp::AND, e_bool, e_not, ty_bool, span(82, 83));
    let e_or = b.emit_binary(RawOp::OR, e_bool, e_not, ty_bool, span(83, 84));
    let conv_ids: Vec<_> = UnaryConvOp::ALL
        .iter()
        .map(|&op| (op, b.emit_unary_conv(op, e_i64, ty_i64, span(84, 85))))
        .collect();
    let e_bidx = b.emit_binary(RawOp::BIT_INDEX, e_u64, e_i64, ty_bool, span(85, 86));
    let e_bcat = b.emit_binary(
        RawOp::BIT_CONCAT,
        e_u64,
        e_u64,
        closed(TermId::BV64),
        span(86, 87),
    );
    let e_bslice_short = b.emit_bit_slice(e_u64, 4, 12, closed(TermId::BV8), span(87, 88));
    let e_bslice_wide = b.emit_bit_slice(e_u64, 70_000, 70_008, closed(TermId::BV8), span(88, 89));
    let e_bwin = b.emit_bit_window(e_u64, e_i64, e_local, closed(TermId::BV8), span(89, 90));
    let e_bassign = b.emit_bit_assign(
        l1,
        &[PlaceField {
            owner: FieldOwner::Anonymous,
            index: 0,
        }],
        closed(TermId::BV64),
        0,
        8,
        e_u64,
        ty_unit,
        span(90, 91),
    );
    let bit_sels = [
        BitSelection::Static { start: 0, end: 8 },
        BitSelection::Index(e_i64),
        BitSelection::Window {
            start: e_i64,
            end: e_local,
            width: 4,
        },
    ];
    let e_bupd = b.emit_bit_update(
        l1,
        &[],
        closed(TermId::BV64),
        &bit_sels,
        e_u64,
        ty_unit,
        span(91, 92),
    );
    let e_addr = b.emit_address_of(e_local, closed(TermId::TY_PTR_U8), span(92, 93));
    let e_bwrite_ptr = b.emit_bit_write_ptr(e_addr, &bit_sels, e_u64, ty_unit, span(93, 94));

    // --- Group F: runtime pointers ---
    let e_caddr = b.emit_const_address(DeclId(90), e_i64, closed(TermId::TY_PTR_U8), span(94, 95));
    let e_saddr = b.emit_static_address(DeclId(91), closed(TermId::TY_PTR_U8), span(95, 96));
    let e_rptr = b.emit_read_ptr(e_addr, ty_i64, span(96, 97));
    let e_wptr = b.emit_write_ptr(e_addr, e_i64, ty_unit, span(97, 98));
    let e_pfld = b.emit_ptr_field(
        e_addr,
        DeclId(50).some(),
        2,
        closed(TermId::TY_PTR_U8),
        span(98, 99),
    );
    let e_pafld = b.emit_ptr_anon_field(
        e_addr,
        sym_foo.some(),
        1,
        closed(TermId::TY_PTR_U8),
        span(99, 100),
    );

    // --- Group G: type constructors & normal forms (ZERO Tuple/List special casing!) ---
    let ty_unary_ids: Vec<_> = TypeUnaryOp::ALL
        .iter()
        .map(|&op| (op, b.emit_type_unary(op, e_tyval, ty_type, span(100, 101))))
        .collect();
    let e_toty = b.emit_trait_object_type(DeclId(70), &[e_tyval], ty_type, span(101, 102));
    let e_clty = b.emit_closure_type(&[e_tyval], e_tyval, ty_type, span(102, 103));
    let e_fnty = b.emit_function_type(
        true,
        &[true, false, true],
        &[e_tyval, e_tyval, e_tyval],
        ty_type,
        span(103, 104),
    );
    let e_fnrty = b.emit_function_result_type(e_fnty, e_tyval, ty_type, span(104, 105));
    let e_nomty = b.emit_nominal_type(
        DeclId(50),
        &[NormalFormPreparation {
            before: 0,
            expression: e_let,
        }],
        Some(&[p0]),
        Some(&[0]),
        &[NormalFormArgumentInput::Value(e_tyval)],
        ty_type,
        span(105, 106),
    );
    let e_wti = b.emit_with_type_inputs(
        &[TypeProjectionInput {
            slot: 0,
            path: vec![TypeComponent::OptionalPayload, TypeComponent::Pointee],
        }],
        &[],
        &[DeclId(10)],
        &[NormalFormArgumentInput::Value(e_tyval)],
        e_tyval,
        ty_type,
        span(106, 107),
    );
    let e_cta = b.emit_check_type_alias(
        DeclId(55),
        &[],
        None,
        None,
        &[NormalFormArgumentInput::Value(e_tyval)],
        e_tyval,
        ty_type,
        span(107, 108),
    );
    // Generic normal-form type (same mechanism for builtin Tuple & user NF heads)
    let e_nfty_tuple = b.emit_normal_form_type(
        DeclId(1),
        &[nf_arg_complex.clone()],
        Some(&nf_plan),
        ty_type,
        span(108, 109),
    );
    let e_nfty_user = b.emit_normal_form_type(
        DeclId(500),
        &[nf_arg_complex],
        Some(&nf_plan),
        ty_type,
        span(108, 109),
    );
    let e_anf = b.emit_apply_normal_form(
        e_fn,
        &[DeclId(11)],
        &[NormalFormArgumentInput::Value(e_tyval)],
        None,
        ty_type,
        span(109, 110),
    );
    let e_tequal = b.emit_type_equal(e_tyval, e_nfty_user, ty_bool, span(110, 111));

    // --- Group H: all 26 ReflectUnary + all query families + construction ---
    let reflect_ids: Vec<_> = ReflectUnaryOp::ALL
        .iter()
        .map(|&op| {
            (
                op,
                b.emit_reflect_unary(op, e_tyval, ty_type, span(111, 112)),
            )
        })
        .collect();
    let implicit_ids: Vec<_> = ImplicitQueryKind::ALL
        .iter()
        .map(|&k| (k, b.emit_implicit_query(k, e_unit, ty_unit, span(112, 113))))
        .collect();
    let enum_struct_ids: Vec<_> = EnumStructureQuery::ALL
        .iter()
        .map(|&q| {
            (
                q,
                b.emit_enum_structure(e_tyval, q, ty_unit, span(113, 114)),
            )
        })
        .collect();
    let type_kind_ids: Vec<_> = TypeKindQuery::ALL
        .iter()
        .map(|&k| (k, b.emit_type_kind(k, e_tyval, ty_bool, span(114, 115))))
        .collect();
    let type_qual_ids: Vec<_> = TypeQualifier::ALL
        .iter()
        .map(|&q| {
            (
                q,
                b.emit_type_qualified(q, e_tyval, ty_bool, span(115, 116)),
            )
        })
        .collect();
    let type_layout_ids: Vec<_> = TypeLayoutQuery::ALL
        .iter()
        .map(|&q| {
            (
                q,
                b.emit_type_layout(q, e_tyval, closed(TermId::USIZE), span(116, 117)),
            )
        })
        .collect();
    let obj_edit_ids: Vec<_> = ObjectEditKind::ALL
        .iter()
        .map(|&k| {
            (
                k,
                b.emit_object_edit(e_obj, k, closed(TermId::OBJECT), span(117, 118)),
            )
        })
        .collect();
    let obj_query_ids: Vec<_> = ObjectQueryKind::ALL
        .iter()
        .map(|&k| (k, b.emit_object_query(e_obj, k, ty_unit, span(118, 119))))
        .collect();
    let text_query_ids: Vec<_> = TextQueryKind::ALL
        .iter()
        .map(|&k| {
            (
                k,
                b.emit_text_query(e_str, k, closed(TermId::U64), span(119, 120)),
            )
        })
        .collect();
    let e_tl_idx = b.emit_binary(
        RawOp::TYPE_LIST_INDEX,
        e_tlist,
        e_i64,
        ty_type,
        span(120, 121),
    );
    let e_lcat = b.emit_binary(
        RawOp::LIST_CONCAT,
        e_tlist,
        e_tlist,
        ty_unit,
        span(121, 122),
    );
    let e_tapp = b.emit_binary(RawOp::TUPLE_APPEND, e_tup, e_i64, ty_unit, span(122, 123));
    let e_thf = b.emit_binary(
        RawOp::TYPE_HAS_FIELD,
        e_tyval,
        e_sym,
        ty_bool,
        span(123, 124),
    );
    let e_tft = b.emit_binary(
        RawOp::TYPE_FIELD_TYPE,
        e_tyval,
        e_sym,
        ty_type,
        span(124, 125),
    );
    let e_sft = b.emit_binary(
        RawOp::STRUCT_FIELD_TYPE,
        e_tyval,
        e_sym,
        ty_type,
        span(125, 126),
    );
    let e_fptr = b.emit_binary(
        RawOp::FIELD_PTR,
        e_addr,
        e_sym,
        closed(TermId::TY_PTR_U8),
        span(126, 127),
    );
    let e_fval = b.emit_binary(RawOp::FIELD_VALUE, e_rec, e_sym, ty_i64, span(127, 128));
    let e_cstruct = b.emit_construct_struct(e_tup, ty_unit, span(128, 129));
    let e_cenum = b.emit_construct_enum(e_sym, e_tup, ty_unit, span(129, 130));
    let e_vft = b.emit_variant_field_type(e_tyval, e_sym, e_sym, ty_type, span(130, 131));
    let e_cfe = b.emit_comptime_field_entry(e_rec, e_sym, e_tyval, ty_unit, span(131, 132));
    let e_evfp = b.emit_enum_variant_field_ptr(
        e_addr,
        e_sym,
        e_sym,
        closed(TermId::TY_PTR_U8),
        span(132, 133),
    );
    let e_cerr = b.emit_compile_error(e_str, closed(TermId::NEVER), span(133, 134));
    let e_ediag = b.emit_diagnostic(e_tup, ty_unit, span(134, 135));
    let build_ids: Vec<_> = BuildNominalKind::ALL
        .iter()
        .map(|&k| (k, b.emit_build_nominal(k, e_tup, ty_type, span(135, 136))))
        .collect();
    let e_pubdef = b.emit_publish_local_def(DeclId(600), &[(p0, e_i64)], ty_unit, span(136, 137));

    // --- Group I: predicates, memory spec views/effects, CMTT quote/splice ---
    let e_pred = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::Invariant),
        e_bool,
        ty_unit,
        span(137, 138),
    );
    let e_mv_root = b.emit_memory_view_root(
        MemoryRootKind::Heap,
        closed(TermId::MEMORY_VIEW),
        span(138, 139),
    );
    let e_mv_empty = b.emit_memory_view_empty(closed(TermId::MEMORY_VIEW), span(139, 140));
    let mem_unary_ids: Vec<_> = MemSpecUnaryOp::ALL
        .iter()
        .map(|&op| {
            (
                op,
                b.emit_mem_spec_unary(op, e_addr, closed(TermId::MEMORY_VIEW), span(140, 141)),
            )
        })
        .collect();
    let e_mrc =
        b.emit_mem_ref_cell_view(e_addr, e_i64, closed(TermId::MEMORY_VIEW), span(141, 142));
    let e_mvu = b.emit_mem_view_union(
        &[e_mv_root, e_mv_empty],
        closed(TermId::MEMORY_VIEW),
        span(142, 143),
    );
    let mem_eff_ids: Vec<_> = AtomicMemoryEffectKind::ALL
        .iter()
        .map(|&k| {
            (
                k,
                b.emit_mem_effect_atomic(
                    k,
                    e_mv_root,
                    e_mrc,
                    closed(TermId::MEMORY_EFFECT),
                    span(143, 144),
                ),
            )
        })
        .collect();
    let e_mej = b.emit_mem_effect_join(
        mem_eff_ids[0].1,
        mem_eff_ids[1].1,
        closed(TermId::MEMORY_EFFECT),
        span(144, 145),
    );
    let e_msep = b.emit_mem_separated(e_mv_root, e_mrc, ty_bool, span(145, 146));
    let e_reach = b.emit_assert_reachability(
        e_addr,
        &[e_mv_root],
        closed(TermId::TY_PTR_U8),
        span(146, 147),
    );
    let e_quote = b.emit_quote_expr(
        FragmentIdx(0),
        &[PortBinding {
            port: sym_port,
            local: p0,
        }],
        ty_unit,
        span(147, 148),
    );
    let e_splice = b.emit_splice_expr(
        e_quote,
        &[PortBinding {
            port: sym_port,
            local: l1,
        }],
        ty_unit,
        span(148, 149),
    );

    let root = b.emit_block(
        &[
            e_unit,
            e_bool,
            e_char,
            e_f16,
            e_bf16,
            e_f32,
            e_f64,
            e_i64,
            e_u64,
            e_str,
            e_sym,
            e_term,
            e_pnum,
            e_local,
            e_fn,
            e_tyval,
            e_ctval,
            e_stval,
            e_opt_some,
            e_opt_none,
            e_err_conv,
            e_eff_res,
            e_eff_comp,
            e_eff_run,
            e_eff_req,
            e_eff_handle,
            e_let,
            e_let_pat,
            e_assign_local,
            e_assign_place,
            e_if,
            e_match,
            e_cont,
            e_loop,
            e_ret,
            e_disc,
            e_unsafe,
            e_call_simple,
            e_call_full,
            e_intr,
            e_dyn_cast,
            e_dyn_call,
            e_call_prep,
            e_tup,
            e_arr,
            e_tlist,
            e_rec,
            e_arec,
            e_obj,
            e_var_u,
            e_var_p,
            e_fld_fast,
            e_fld_expl,
            e_afld_fast,
            e_afld_expl,
            e_nfld,
            e_clos,
            e_fn_inst,
            e_tm,
            e_av,
            e_ct_inst,
            e_planned,
            e_bmeta,
            e_ineg,
            e_fneg,
            e_seq,
            e_teq,
            e_sle,
            e_slt,
            e_sgt,
            e_sge,
            e_beq,
            e_and,
            e_or,
            e_bidx,
            e_bcat,
            e_bslice_short,
            e_bslice_wide,
            e_bwin,
            e_bassign,
            e_bupd,
            e_bwrite_ptr,
            e_caddr,
            e_saddr,
            e_rptr,
            e_wptr,
            e_pfld,
            e_pafld,
            e_toty,
            e_clty,
            e_fnty,
            e_fnrty,
            e_nomty,
            e_wti,
            e_cta,
            e_nfty_tuple,
            e_nfty_user,
            e_anf,
            e_tequal,
            e_tl_idx,
            e_lcat,
            e_tapp,
            e_thf,
            e_tft,
            e_sft,
            e_fptr,
            e_fval,
            e_cstruct,
            e_cenum,
            e_vft,
            e_cfe,
            e_evfp,
            e_cerr,
            e_ediag,
            e_pubdef,
            e_pred,
            e_mvu,
            e_mej,
            e_msep,
            e_reach,
            e_splice,
        ],
        e_i64,
        ty_i64,
        span(0, 500),
    );

    let body = b.finish(root);

    // Spot-check decoded views across every single op family!
    assert!(matches!(body.expr_view(e_unit), ExprView::Unit));
    assert!(matches!(body.expr_view(e_bool), ExprView::LitBool(true)));
    assert!(matches!(body.expr_view(e_char), ExprView::LitChar('λ')));
    assert!(
        matches!(body.expr_view(e_f64), ExprView::LitF64(bits) if f64::from_bits(bits) == -2.25)
    );
    assert!(matches!(
        body.expr_view(e_i64),
        ExprView::LitI64(-999_999_999_999)
    ));
    assert!(matches!(body.expr_view(e_u64), ExprView::LitU64(v) if v == u64::MAX - 5));
    assert!(
        matches!(body.expr_view(e_pnum), ExprView::LitPendingNum { is_float: true, negative: true, spelling } if spelling == sym_num)
    );
    assert!(
        matches!(body.expr_view(e_tyval), ExprView::TypeValue(tr) if tr.core == TermId::U8 && tr.env == env1)
    );
    assert!(
        matches!(body.expr_view(e_err_conv), ExprView::ErrorConvert { conversion: ErrorConversion::Embed, value } if value == e_i64)
    );
    assert!(
        matches!(body.expr_view(e_call_simple), ExprView::CallSimple { callee, arguments } if callee == e_fn && arguments.len() == 2)
    );
    assert!(
        matches!(body.expr_view(e_call_full), ExprView::Call { callee, arguments, env_arguments, parameter_bindings }
        if callee == e_fn && arguments.len() == 1 && env_arguments.len() == 1 && parameter_bindings.len() == 1
        && arguments.get(0).unwrap().passing == ArgumentPassing::ComptimeReferenceNoRebind
        && arguments.get(0).unwrap().is_default)
    );
    assert!(
        matches!(body.expr_view(e_intr), ExprView::Intrinsic { family: DeclId(400), variant: 5, binding: Some(bind), inputs }
        if bind.comptime && bind.operation_id == 77 && bind.sig_kind == IntrinsicSigKind::Concrete && inputs.len() == 1)
    );
    assert!(
        matches!(body.expr_view(e_fld_fast), ExprView::Field { value, declaration, index: 1 } if value == e_rec && declaration.is_none())
    );
    assert!(
        matches!(body.expr_view(e_fld_expl), ExprView::Field { value, declaration, index: 0 } if value == e_rec && declaration.get() == Some(DeclId(50)))
    );
    assert!(matches!(
        body.expr_view(e_bslice_short),
        ExprView::BitSlice {
            start: 4,
            end: 12,
            ..
        }
    ));
    assert!(matches!(
        body.expr_view(e_bslice_wide),
        ExprView::BitSlice {
            start: 70_000,
            end: 70_008,
            ..
        }
    ));
    assert_eq!(body.op(e_bslice_short), RawOp::BIT_SLICE);
    assert_eq!(body.op(e_bslice_wide), RawOp::BIT_SLICE_WIDE);

    for (expected, id) in int_bin_ids {
        assert!(matches!(body.expr_view(id), ExprView::IntBinary { op, .. } if op == expected));
    }
    for (expected, id) in flt_bin_ids {
        assert!(matches!(body.expr_view(id), ExprView::FloatBinary { op, .. } if op == expected));
    }
    for (expected, id) in conv_ids {
        assert!(matches!(body.expr_view(id), ExprView::UnaryConv { op, .. } if op == expected));
    }
    for (expected, id) in ty_unary_ids {
        assert!(matches!(body.expr_view(id), ExprView::TypeUnary { op, .. } if op == expected));
    }
    for (expected, id) in reflect_ids {
        assert!(matches!(body.expr_view(id), ExprView::ReflectUnary { op, .. } if op == expected));
    }
    for (expected, id) in implicit_ids {
        assert!(
            matches!(body.expr_view(id), ExprView::ImplicitQuery { kind, .. } if kind == expected)
        );
    }
    for (expected, id) in enum_struct_ids {
        assert!(
            matches!(body.expr_view(id), ExprView::EnumStructure { query, .. } if query == expected)
        );
    }
    for (expected, id) in type_kind_ids {
        assert!(matches!(body.expr_view(id), ExprView::TypeKind { kind, .. } if kind == expected));
    }
    for (expected, id) in type_qual_ids {
        assert!(
            matches!(body.expr_view(id), ExprView::TypeQualified { qualifier, .. } if qualifier == expected)
        );
    }
    for (expected, id) in type_layout_ids {
        assert!(
            matches!(body.expr_view(id), ExprView::TypeLayout { query, .. } if query == expected)
        );
    }
    for (expected, id) in obj_edit_ids {
        assert!(
            matches!(body.expr_view(id), ExprView::ObjectEdit { operation, .. } if operation == expected)
        );
    }
    for (expected, id) in obj_query_ids {
        assert!(
            matches!(body.expr_view(id), ExprView::ObjectQuery { query, .. } if query == expected)
        );
    }
    for (expected, id) in text_query_ids {
        assert!(
            matches!(body.expr_view(id), ExprView::TextQuery { query, .. } if query == expected)
        );
    }
    for (expected, id) in build_ids {
        assert!(
            matches!(body.expr_view(id), ExprView::BuildNominal { kind, .. } if kind == expected)
        );
    }
    for (expected, id) in mem_unary_ids {
        assert!(matches!(body.expr_view(id), ExprView::MemSpecUnary { op, .. } if op == expected));
    }
    for (expected, id) in mem_eff_ids {
        assert!(
            matches!(body.expr_view(id), ExprView::MemEffectAtomic { kind, .. } if kind == expected)
        );
    }

    // Verify Tuple and user NF heads use the exact same generic RawOp::NORMAL_FORM_TYPE!
    assert_eq!(body.op(e_nfty_tuple), RawOp::NORMAL_FORM_TYPE);
    assert_eq!(body.op(e_nfty_user), RawOp::NORMAL_FORM_TYPE);

    // Verify runtime pointer classification for ComptimeVm phase enforcement!
    for &ptr_id in &[
        e_addr,
        e_caddr,
        e_saddr,
        e_rptr,
        e_wptr,
        e_pfld,
        e_pafld,
        e_bwrite_ptr,
    ] {
        assert!(
            body.op(ptr_id).is_runtime_pointer_op(),
            "expected {:?} to be classified as runtime pointer op",
            body.op(ptr_id)
        );
    }
    assert!(!body.op(e_i64).is_runtime_pointer_op());
    assert!(!body.op(e_local).is_runtime_pointer_op());
    assert!(body.header.flags.contains(BodyFlags::HAS_LOOPS));
    assert!(body.header.flags.contains(BodyFlags::HAS_EFFECTS));
    assert!(body.header.flags.contains(BodyFlags::HAS_QUOTES));
    assert!(body.header.flags.contains(BodyFlags::HAS_SPEC_OPS));
    assert!(body.header.flags.contains(BodyFlags::HAS_UNSAFE));
    assert!(body.header.flags.contains(BodyFlags::MENTIONS_STR));

    // Verify EffectHandle decoding & BitSelections decoding
    if let ExprView::EffectHandle {
        computation,
        handlers,
        outer,
    } = body.expr_view(e_eff_handle)
    {
        assert_eq!(computation, e_eff_comp);
        assert_eq!(handlers.len(), 1);
        assert_eq!(outer.len(), 1);
        let h = handlers.get(0).unwrap();
        assert_eq!(h.abi, EffectAbi::Capturing);
        assert_eq!(h.fallback, Some(1));
        assert_eq!(h.arm_count(), 1);
    } else {
        panic!("expected EffectHandle");
    }

    if let ExprView::BitUpdate { selections, .. } = body.expr_view(e_bupd) {
        let decoded: Vec<_> = selections.collect();
        assert_eq!(decoded, bit_sels);
    } else {
        panic!("expected BitUpdate");
    }

    if let ExprView::FunctionType {
        comptime,
        comptime_parameters,
        parameters,
    } = body.expr_view(e_fnty)
    {
        assert!(comptime);
        assert_eq!(
            comptime_parameters.iter().collect::<Vec<_>>(),
            vec![true, false, true]
        );
        assert_eq!(parameters.len(), 3);
    } else {
        panic!("expected FunctionType");
    }

    if let ExprView::Predicate {
        kind,
        role,
        condition,
    } = body.expr_view(e_pred)
    {
        assert_eq!(kind, PredicateKind::Check);
        assert_eq!(role, Some(PredicateRole::Invariant));
        assert_eq!(condition, e_bool);
    } else {
        panic!("expected Predicate");
    }

    // Verify S-expr formatting succeeds with balanced parens across ALL 166+ ops!
    let rendered = BodyIrDisplay::new(&body, &pool).to_string();
    assert!(rendered.starts_with("(body-ir "));
    assert_balanced_parens(&rendered);
}

#[test]
fn roundtrip_all_20_pattern_ops() {
    let pool = SemanticPool::new();
    let tid = ThreadId(0);
    let sym_a = pool.intern_sym(tid, "a");
    let sym_b = pool.intern_sym(tid, "b");
    let sym_num = pool.intern_sym(tid, "42");
    let env1 = pool.intern_env(tid, &[RuntimeAtom::local(2, 0)]);

    let mut b = BodyIrBuilder::new(
        AnalUnitId(1),
        DeclId(2),
        FunctionPhase::Runtime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        span(0, 100),
    );
    let l0 = b.push_local(LocalMeta::new(
        closed(TermId::I32),
        sym_a.some(),
        LocalFlags::empty(),
        0,
    ));
    let l1 = b.push_local(LocalMeta::new(
        closed(TermId::I32),
        sym_b.some(),
        LocalFlags::empty(),
        0,
    ));
    let cond = b.emit_lit_bool(true, closed(TermId::BOOL), span(1, 2));

    let p_wild = b.pat_wild(span(0, 1));
    let p_unit = b.pat_unit(span(1, 2));
    let p_oabs = b.pat_optional_absent(span(2, 3));
    let p_opre = b.pat_optional_present(p_wild, span(3, 4));
    let p_bind = b.pat_binding(l0, p_wild, span(4, 5));
    let p_obs = b.pat_observe(l1, p_bind, span(5, 6));
    let p_err_ok = b.pat_error_result(OptTermId::NONE, p_bind, span(6, 7));
    let p_err_lbl = b.pat_error_result(TermId::U8.some(), p_wild, span(7, 8));

    let inline_lits = [
        PatInlineLit::Bool(true),
        PatInlineLit::Char('x'),
        PatInlineLit::Float16(0x3c00),
        PatInlineLit::BFloat16(0x3f80),
        PatInlineLit::Float32(0x3f80_0000),
        PatInlineLit::I32(-123),
        PatInlineLit::U32(456),
    ];
    let p_inlines: Vec<_> = inline_lits
        .iter()
        .map(|&lit| (lit, b.pat_lit_inline(lit, span(8, 9))))
        .collect();
    let p_lterm = b.pat_lit_term(TermId::VAL_EMPTY_STR, span(9, 10));
    let p_lpend = b.pat_lit_pending(false, true, sym_num, span(10, 11));
    let p_var_u = b.pat_variant(DeclId(10), 0, &[], span(11, 12));
    let p_var_p = b.pat_variant(DeclId(10), 1, &[p_bind, p_wild], span(12, 13));
    let p_rec = b.pat_record(DeclId(11), &[p_bind, p_unit], span(13, 14));
    let p_arec = b.pat_anon_record(&[(sym_a, p_bind), (sym_b, p_wild)], span(14, 15));
    let p_tup = b.pat_tuple(&[p_bind, p_oabs], span(15, 16));
    let p_ttup = b.pat_type_tuple(&[p_wild, p_wild], span(16, 17));
    let p_nomty = b.pat_nominal_type(DeclId(12), &[p_wild], span(17, 18));
    let p_nf = b.pat_normal_form(DeclId(13), &[p_wild, p_bind], span(18, 19));
    let p_or = b.pat_or(&[p_var_u, p_var_p], span(19, 20));
    let p_guard = b.pat_guard(p_or, cond, span(20, 21));
    let p_then = b.pat_then(p_bind, cond, p_unit, span(21, 22));
    let p_remap = b.pat_remap(p_bind, &[(l0, l1)], span(22, 23));
    let p_code = b.pat_code_evidence(
        &[(
            l0,
            TypeRef {
                core: TermId::I32,
                env: env1,
            },
        )],
        span(23, 24),
    );

    let root = b.emit_match(
        cond,
        MatchPlanIdx::NONE,
        &[
            MatchArmRef {
                pattern: p_wild,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_unit,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_oabs,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_opre,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_obs,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_err_ok,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_err_lbl,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_lterm,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_lpend,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_rec,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_arec,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_tup,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_ttup,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_nomty,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_nf,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_guard,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_then,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_remap,
                guard: ExprId::NONE,
                body: cond,
            },
            MatchArmRef {
                pattern: p_code,
                guard: ExprId::NONE,
                body: cond,
            },
        ],
        closed(TermId::BOOL),
        span(0, 100),
    );
    let body = b.finish(root);

    assert!(matches!(body.pat_view(p_wild), PatView::Wild));
    assert!(matches!(body.pat_view(p_unit), PatView::Unit));
    assert!(matches!(body.pat_view(p_oabs), PatView::OptionalAbsent));
    assert!(matches!(body.pat_view(p_opre), PatView::OptionalPresent(p) if p == p_wild));
    assert!(
        matches!(body.pat_view(p_bind), PatView::Binding { local, inner } if local == l0 && inner == p_wild)
    );
    assert!(
        matches!(body.pat_view(p_obs), PatView::Observe { local, inner } if local == l1 && inner == p_bind)
    );
    assert!(
        matches!(body.pat_view(p_err_ok), PatView::ErrorResult { label, inner } if label.is_none() && inner == p_bind)
    );
    assert!(
        matches!(body.pat_view(p_err_lbl), PatView::ErrorResult { label, inner } if label.get() == Some(TermId::U8) && inner == p_wild)
    );
    for (expected, pid) in p_inlines {
        assert!(matches!(body.pat_view(pid), PatView::LitInline(l) if l == expected));
    }
    assert!(matches!(
        body.pat_view(p_lterm),
        PatView::LitTerm(TermId::VAL_EMPTY_STR)
    ));
    assert!(
        matches!(body.pat_view(p_lpend), PatView::LitPending { is_float: false, negative: true, spelling } if spelling == sym_num)
    );
    assert!(matches!(
        body.pat_view(p_var_u),
        PatView::VariantUnit {
            declaration: DeclId(10),
            index: 0
        }
    ));
    assert!(
        matches!(body.pat_view(p_var_p), PatView::Variant { declaration: DeclId(10), index: 1, fields } if fields.len() == 2)
    );
    assert!(
        matches!(body.pat_view(p_rec), PatView::Record { declaration: DeclId(11), fields } if fields.len() == 2)
    );
    assert!(matches!(body.pat_view(p_arec), PatView::AnonRecord(f) if f.len() == 2));
    assert!(matches!(body.pat_view(p_tup), PatView::Tuple(f) if f.len() == 2));
    assert!(matches!(body.pat_view(p_ttup), PatView::TypeTuple(f) if f.len() == 2));
    assert!(
        matches!(body.pat_view(p_nomty), PatView::NominalType { declaration: DeclId(12), fields } if fields.len() == 1)
    );
    assert!(
        matches!(body.pat_view(p_nf), PatView::NormalForm { head: DeclId(13), arguments } if arguments.len() == 2)
    );
    assert!(matches!(body.pat_view(p_or), PatView::Or(ps) if ps.len() == 2));
    assert!(
        matches!(body.pat_view(p_guard), PatView::Guard { pattern, condition } if pattern == p_or && condition == cond)
    );
    assert!(
        matches!(body.pat_view(p_then), PatView::Then { first, value, next } if first == p_bind && value == cond && next == p_unit)
    );
    assert!(
        matches!(body.pat_view(p_remap), PatView::Remap { pattern, bindings } if pattern == p_bind && bindings.iter().collect::<Vec<_>>() == vec![(l0, l1)])
    );
    assert!(
        matches!(body.pat_view(p_code), PatView::CodeEvidence(outs) if outs.iter().collect::<Vec<_>>() == vec![(l0, TypeRef { core: TermId::I32, env: env1 })])
    );

    let rendered = BodyIrDisplay::new(&body, &pool).to_string();
    assert_balanced_parens(&rendered);
}

#[test]
fn type_ref_column_elision_and_checkpoint_rollback() {
    let pool = SemanticPool::new();
    let tid = ThreadId(0);
    let env_a = pool.intern_env(tid, &[RuntimeAtom::local(10, 0)]);
    let env_b = pool.intern_env(tid, &[RuntimeAtom::local(10, 1)]);

    let mut b = BodyIrBuilder::new(
        AnalUnitId(2),
        DeclId(3),
        FunctionPhase::Runtime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        span(0, 50),
    );
    let e0 = b.emit_lit_i64(1, closed(TermId::I64), span(0, 1));
    let e1 = b.emit_lit_i64(2, closed(TermId::I64), span(2, 3));
    let cp = b.checkpoint();

    // Speculatively emit a runtime-dependent expression and roll it back.
    let e_dep = b.emit_lit_i64(
        3,
        TypeRef {
            core: TermId::I64,
            env: env_a,
        },
        span(4, 5),
    );
    assert_eq!(b.expr_ty(e_dep).env, env_a);
    assert!(b.header.flags.contains(BodyFlags::HAS_RUNTIME_ENVS));
    b.rollback(cp);

    assert_eq!(b.expr_count(), 2);
    assert!(!b.header.flags.contains(BodyFlags::HAS_RUNTIME_ENVS));

    // Finish without runtime envs: `tys.envs` MUST remain elided (0 bytes)!
    let add = b.emit_int_binary(IntegerOp::Add, e0, e1, closed(TermId::I64), span(0, 5));
    let body_closed = b.finish(add);
    assert!(body_closed.tys.envs.is_empty());
    assert!(!body_closed.has_runtime_envs());
    assert_eq!(body_closed.ty(add), closed(TermId::I64));

    // Now test non-empty runtime envs: same core + different env MUST compare unequal!
    let mut b2 = BodyIrBuilder::new(
        AnalUnitId(3),
        DeclId(4),
        FunctionPhase::Runtime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        span(0, 50),
    );
    let n0 = b2.emit_lit_i64(10, closed(TermId::I64), span(0, 1));
    let n1 = b2.emit_lit_i64(
        20,
        TypeRef {
            core: TermId::I64,
            env: env_a,
        },
        span(2, 3),
    );
    let n2 = b2.emit_lit_i64(
        30,
        TypeRef {
            core: TermId::I64,
            env: env_b,
        },
        span(4, 5),
    );
    let body_env = b2.finish(n2);
    assert_eq!(body_env.tys.envs.len(), 3);
    assert!(body_env.has_runtime_envs());
    assert_eq!(body_env.ty(n0), closed(TermId::I64));
    assert_ne!(body_env.ty(n1), body_env.ty(n2));
    assert_eq!(body_env.ty(n1).core, body_env.ty(n2).core);
}

#[test]
fn hot_bytes_per_node_stays_under_24b_budget() {
    let mut b = BodyIrBuilder::new(
        AnalUnitId(10),
        DeclId(10),
        FunctionPhase::Runtime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        span(0, 1000),
    );
    let ty_i64 = closed(TermId::I64);
    let ty_bool = closed(TermId::BOOL);
    let ty_unit = closed(TermId::UNIT);
    let p0 = b.push_param(ty_i64, OptSymId::NONE, false);
    let acc = b.push_local(LocalMeta::new(
        ty_i64,
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let callee = b.emit_function(DeclId(11), ty_unit, span(0, 1));

    let mut stmts = Vec::new();
    for i in 0..40u32 {
        let a = b.emit_local(p0, ty_i64, span(i, i + 1));
        let k = b.emit_lit_i64(i as i64, ty_i64, span(i, i + 1));
        let sum = b.emit_int_binary(IntegerOp::Add, a, k, ty_i64, span(i, i + 1));
        let cmp = b.emit_binary(RawOp::SCALAR_LT, sum, k, ty_bool, span(i, i + 1));
        let call = b.emit_call_simple(callee, &[sum], ty_i64, span(i, i + 1));
        let assign = b.emit_assign(acc, &[], call, ty_unit, span(i, i + 1));
        let branch = b.emit_if(cmp, assign, assign, ty_unit, span(i, i + 1));
        stmts.push(branch);
    }
    let ret = b.emit_local(acc, ty_i64, span(999, 1000));
    let root = b.emit_block(&stmts, ret, ty_i64, span(0, 1000));
    let body = b.finish(root);

    assert!(body.node_count() >= 280);
    assert!(body.tys.envs.is_empty());
    let hot_per_node = body.hot_bytes_per_node();
    assert!(
        hot_per_node <= 24.0,
        "hot bytes/node budget violated: {hot_per_node:.2} B/node (nodes={}, hot={} B)",
        body.node_count(),
        body.hot_bytes(),
    );
    // In elided-env mode, typical realistic functions land around ~15-18 B/node!
    assert!(
        hot_per_node <= 20.0,
        "expected <= 20 B/node in empty-env fast path, got {hot_per_node:.2}"
    );
}

fn assert_balanced_parens(s: &str) {
    let mut depth = 0isize;
    let mut in_str = false;
    let mut escape = false;
    for ch in s.chars() {
        if in_str {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                assert!(depth >= 0, "unmatched ')' in: {s}");
            }
            _ => {}
        }
    }
    assert!(!in_str, "unterminated string in: {s}");
    assert_eq!(depth, 0, "unclosed '(' in: {s}");
}
