//! Lossless round-trip tests for ALL 62 Term variants (`RawTag(0..=71)`),
//! pre-interned constants `0..64`, canonicalization invariants, and oversized payloads.

use semantic_pool::*;

#[test]
fn preinterned_constants_and_handles() {
    let pool = SemanticPool::new();
    let t0 = ThreadId::MAIN;

    // Bit-packing round-trip.
    assert_eq!(unpack_lane(pack_lane_idx(0, 42)), 0);
    assert_eq!(unpack_local_idx(pack_lane_idx(0, 42)), 42);
    assert_eq!(unpack_lane(pack_lane_idx(127, 0x00AB_CDEF)), 127);
    assert_eq!(
        unpack_local_idx(pack_lane_idx(127, 0x00AB_CDEF)),
        0x00AB_CDEF
    );
    assert_eq!(unpack_lane(pack_lane_idx(MMAP_LANE_BASE, 100)), 128);

    // Disk 1+31 handles.
    let dl = DiskTermId::local(1234);
    assert!(dl.is_local() && !dl.is_import() && dl.index() == 1234);
    let di = DiskTermId::import(77);
    assert!(di.is_import() && !di.is_local() && di.index() == 77);
    assert_eq!(DiskDeclId::import(5).index(), 5);
    assert_eq!(DiskSymId::local(9).index(), 9);
    assert_eq!(DiskRuntimeEnvId::import(3).index(), 3);

    // Pre-interned SymId & RuntimeEnvId.
    assert_eq!(pool.intern_sym(t0, ""), SymId::EMPTY);
    assert_eq!(pool.sym_str(SymId::EMPTY), "");
    assert_eq!(pool.intern_env(t0, &[]), RuntimeEnvId::EMPTY);
    assert!(pool.env_atoms(RuntimeEnvId::EMPTY).is_empty());

    // Pre-interned primitives 0..30.
    let fixed = [
        (TermId::TYPE, Primitive::Type),
        (TermId::OBJECT, Primitive::Object),
        (TermId::BOOL, Primitive::Bool),
        (TermId::CHAR, Primitive::Char),
        (TermId::STR, Primitive::Str),
        (TermId::SYMBOL, Primitive::Symbol),
        (TermId::INTEGER, Primitive::Integer),
        (TermId::FLOAT, Primitive::Float),
        (TermId::UNIT, Primitive::Unit),
        (TermId::VOID, Primitive::Void),
        (TermId::NEVER, Primitive::Never),
        (TermId::CONTINUATION, Primitive::Continuation),
        (TermId::MEMORY_VIEW, Primitive::MemoryView),
        (TermId::MEMORY_EFFECT, Primitive::MemoryEffect),
        (TermId::I8, Primitive::I8),
        (TermId::I16, Primitive::I16),
        (TermId::I32, Primitive::I32),
        (TermId::I64, Primitive::I64),
        (TermId::I128, Primitive::I128),
        (TermId::U8, Primitive::U8),
        (TermId::U16, Primitive::U16),
        (TermId::U32, Primitive::U32),
        (TermId::U64, Primitive::U64),
        (TermId::U128, Primitive::U128),
        (TermId::ISIZE, Primitive::Isize),
        (TermId::USIZE, Primitive::Usize),
        (TermId::F16, Primitive::F16),
        (TermId::BF16, Primitive::Bf16),
        (TermId::F32, Primitive::F32),
        (TermId::F64, Primitive::F64),
    ];
    for (id, prim) in fixed {
        assert!(id.is_preinterned());
        assert_eq!(pool.intern_term(t0, &TermKey::Primitive(prim)), id);
        assert_eq!(pool.view(id), TermData::Primitive(prim));
        assert_eq!(pool.sort(id), Sort::Type);
    }

    // Domain markers 30..35.
    assert_eq!(
        pool.intern_term(t0, &TermKey::DomainMarker(DomainMarker::ClosureContext)),
        TermId::CLOSURE_CONTEXT_TYPE
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::DomainMarker(DomainMarker::EffectRow)),
        TermId::EFFECT_ROW_TYPE
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::DomainMarker(DomainMarker::ErrorRow)),
        TermId::ERROR_ROW_TYPE
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::DomainMarker(DomainMarker::Reachability)),
        TermId::REACHABILITY_TYPE
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::DomainMarker(DomainMarker::Any)),
        TermId::ANY_TYPE
    );

    // Pre-interned bitvecs, hot values, hot pointers & optionals.
    assert_eq!(
        pool.intern_term(t0, &TermKey::Primitive(Primitive::BitVec(1))),
        TermId::BV1
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::Primitive(Primitive::BitVec(8))),
        TermId::BV8
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::Primitive(Primitive::BitVec(16))),
        TermId::BV16
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::Primitive(Primitive::BitVec(32))),
        TermId::BV32
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::Primitive(Primitive::BitVec(64))),
        TermId::BV64
    );
    assert_eq!(pool.intern_term(t0, &TermKey::ValUnit), TermId::VAL_UNIT);
    assert_eq!(
        pool.intern_term(t0, &TermKey::ValBool(false)),
        TermId::VAL_FALSE
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::ValBool(true)),
        TermId::VAL_TRUE
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::ValIntI32(0)),
        TermId::VAL_INT_0
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::ValIntI32(1)),
        TermId::VAL_INT_1
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::ValIntI32(-1)),
        TermId::VAL_INT_NEG1
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::ValString(SymId::EMPTY)),
        TermId::VAL_EMPTY_STR
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::ValTuple(&[])),
        TermId::VAL_EMPTY_TUPLE
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::ClosureContextValue(&[])),
        TermId::VAL_EMPTY_CLOSURE_CTX
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::Tuple(&[])),
        TermId::TY_EMPTY_TUPLE
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::Pointer(TermId::U8)),
        TermId::TY_PTR_U8
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::Pointer(TermId::VOID)),
        TermId::TY_PTR_VOID
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::Optional(TermId::USIZE)),
        TermId::TY_OPT_USIZE
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::Optional(TermId::BOOL)),
        TermId::TY_OPT_BOOL
    );
    assert_eq!(
        pool.intern_term(t0, &TermKey::Optional(TermId::U8)),
        TermId::TY_OPT_U8
    );
}

#[test]
fn all_72_raw_tags_roundtrip_and_display() {
    let pool = SemanticPool::new();
    let tid = ThreadId::MAIN;

    let s_x = pool.intern_sym(tid, "x");
    let s_y = pool.intern_sym(tid, "y");
    let s_digits = pool.intern_sym(tid, "12345");
    let s_body = pool.intern_sym(tid, "(lambda (x) x)");

    let d1 = DeclId(10);
    let d2 = DeclId(20);
    let d3 = DeclId(30);
    let g_alloc = GlobalRuntimeId(0);

    let mut seen_tags = [false; 72];
    let mut check = |id: TermId, expected_tag: RawTag, expected_sort: Sort| {
        seen_tags[expected_tag.0 as usize] = true;
        assert_eq!(pool.raw_tag(id), expected_tag, "tag mismatch for {id:?}");
        assert_eq!(
            pool.sort(id),
            expected_sort,
            "sort mismatch for tag {}",
            expected_tag.0
        );
        let decoded = pool.view(id);
        let reinterned = pool.intern_term_data(tid, &decoded);
        assert_eq!(
            reinterned, id,
            "round-trip deduplication failed for tag {}",
            expected_tag.0
        );
        let sexpr = format!("{}", TermDisplay(&pool, id));
        assert!(!sexpr.is_empty(), "empty sexpr for tag {}", expected_tag.0);
    };

    // 0: PRIMITIVE
    check(TermId::I32, RawTag::PRIMITIVE, Sort::Type);
    // 1: PRIMITIVE_BIT_VEC
    let bv17 = pool.intern_term(tid, &TermKey::Primitive(Primitive::BitVec(17)));
    check(bv17, RawTag::PRIMITIVE_BIT_VEC, Sort::Type);
    // 2: DOMAIN_MARKER
    check(TermId::ERROR_ROW_TYPE, RawTag::DOMAIN_MARKER, Sort::Type);
    // 3: OPTIONAL
    let opt_i64 = pool.intern_term(tid, &TermKey::Optional(TermId::I64));
    check(opt_i64, RawTag::OPTIONAL, Sort::Type);
    // 4: POINTER
    let ptr_i32 = pool.intern_term(tid, &TermKey::Pointer(TermId::I32));
    check(ptr_i32, RawTag::POINTER, Sort::Type);
    // 5: LIFT
    let lift_ptr = pool.intern_term(tid, &TermKey::Lift(ptr_i32));
    check(lift_ptr, RawTag::LIFT, Sort::Type);
    // 18: FUNCTION
    let fn_ty = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[
                ParamSpec {
                    ty: TermId::TYPE,
                    sort: Sort::Type,
                },
                ParamSpec {
                    ty: TermId::I32,
                    sort: Sort::Runtime,
                },
                ParamSpec {
                    ty: TermId::USIZE,
                    sort: Sort::ComptimeValue,
                },
            ],
            result: TermId::BOOL,
        },
    );
    check(fn_ty, RawTag::FUNCTION, Sort::Type);
    // 6: COMPTIME_FUNCTION
    let ct_fn = pool.intern_term(tid, &TermKey::ComptimeFunction(fn_ty));
    check(ct_fn, RawTag::COMPTIME_FUNCTION, Sort::Type);
    // 7: UNSAFE_FUNCTION
    let unsafe_fn = pool.intern_term(tid, &TermKey::UnsafeFunction(fn_ty));
    check(unsafe_fn, RawTag::UNSAFE_FUNCTION, Sort::Type);
    // 8: PURE_FUNCTION
    let pure_fn = pool.intern_term(tid, &TermKey::PureFunction(fn_ty));
    check(pure_fn, RawTag::PURE_FUNCTION, Sort::Type);
    // 9: NF_FN_NO_COLLECTOR
    let nf_fn_0 = pool.intern_term(
        tid,
        &TermKey::NormalFormFunction {
            inner: fn_ty,
            collector_index: None,
        },
    );
    check(nf_fn_0, RawTag::NF_FN_NO_COLLECTOR, Sort::Type);
    // 10: NF_FN_COLLECTED
    let nf_fn_1 = pool.intern_term(
        tid,
        &TermKey::NormalFormFunction {
            inner: fn_ty,
            collector_index: Some(1),
        },
    );
    check(nf_fn_1, RawTag::NF_FN_COLLECTED, Sort::Type);
    // 11: NOMINAL_NULLARY
    let nom0 = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: d1,
            args: &[],
        },
    );
    check(nom0, RawTag::NOMINAL_NULLARY, Sort::Type);
    // 12: NOMINAL
    let nom1 = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: d1,
            args: &[TermId::U8],
        },
    );
    check(nom1, RawTag::NOMINAL, Sort::Type);
    // 13: TRAIT_OBJ_NULLARY
    let dyn0 = pool.intern_term(
        tid,
        &TermKey::TraitObject {
            interface: d2,
            args: &[],
        },
    );
    check(dyn0, RawTag::TRAIT_OBJ_NULLARY, Sort::Type);
    // 14: TRAIT_OBJ
    let dyn1 = pool.intern_term(
        tid,
        &TermKey::TraitObject {
            interface: d2,
            args: &[TermId::I32],
        },
    );
    check(dyn1, RawTag::TRAIT_OBJ, Sort::Type);
    // 15, 16, 17: NORMAL_FORM_{TYPE, VALUE, RUNTIME}
    let nf_t = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: d3,
            sort: Sort::Type,
            args: &[TermId::TYPE],
        },
    );
    check(nf_t, RawTag::NORMAL_FORM_TYPE, Sort::Type);
    let nf_v = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: d3,
            sort: Sort::ComptimeValue,
            args: &[TermId::VAL_INT_1],
        },
    );
    check(nf_v, RawTag::NORMAL_FORM_VALUE, Sort::ComptimeValue);
    let nf_r = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: d3,
            sort: Sort::Runtime,
            args: &[],
        },
    );
    check(nf_r, RawTag::NORMAL_FORM_RUNTIME, Sort::Runtime);
    // 19: ERROR_RESULT
    let err_res = pool.intern_term(
        tid,
        &TermKey::ErrorResult {
            errors: &[nom0, nom1],
            result: TermId::I32,
        },
    );
    check(err_res, RawTag::ERROR_RESULT, Sort::Type);
    // 20: DEFERRED_ERROR_RESULT
    let rigid_v = pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: d2,
            sort: Sort::ComptimeValue,
        },
    );
    let def_err = pool.intern_term(
        tid,
        &TermKey::DeferredErrorResult {
            errors: rigid_v,
            result: TermId::U64,
        },
    );
    check(def_err, RawTag::DEFERRED_ERROR_RESULT, Sort::Type);
    // 21: COMPUTATION
    let comp = pool.intern_term(
        tid,
        &TermKey::Computation {
            effects: &[
                EffectOpRef {
                    decl: d1,
                    args: &[TermId::U8],
                },
                EffectOpRef {
                    decl: d2,
                    args: &[],
                },
            ],
            result: TermId::VOID,
        },
    );
    check(comp, RawTag::COMPUTATION, Sort::Type);
    // 24: CLOSURE_CONTEXT_VALUE
    let ccv = pool.intern_term(
        tid,
        &TermKey::ClosureContextValue(&[TermId::I32, TermId::BOOL]),
    );
    check(ccv, RawTag::CLOSURE_CONTEXT_VALUE, Sort::ComptimeValue);
    // 22: CONTEXTUAL_CLOSURE
    let cclos = pool.intern_term(
        tid,
        &TermKey::ContextualClosure {
            context: ccv,
            signature: fn_ty,
        },
    );
    check(cclos, RawTag::CONTEXTUAL_CLOSURE, Sort::Type);
    // 23: CLOSURE
    let clos = pool.intern_term(
        tid,
        &TermKey::Closure {
            environment: &[TermId::I32],
            signature: fn_ty,
        },
    );
    check(clos, RawTag::CLOSURE, Sort::Type);
    // 25: TUPLE
    let tup = pool.intern_term(tid, &TermKey::Tuple(&[TermId::I32, TermId::BOOL]));
    check(tup, RawTag::TUPLE, Sort::Type);
    // 26: RECORD
    let rec = pool.intern_term(
        tid,
        &TermKey::Record(&[(s_x, TermId::I32), (s_y, TermId::BOOL)]),
    );
    check(rec, RawTag::RECORD, Sort::Type);
    // 39: RIGID_TYPE
    let rigid_t = pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: d1,
            sort: Sort::Type,
        },
    );
    check(rigid_t, RawTag::RIGID_TYPE, Sort::Type);
    // 40: RIGID_VALUE
    check(rigid_v, RawTag::RIGID_VALUE, Sort::ComptimeValue);
    // 41: RIGID_RUNTIME
    let rigid_r = pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: d3,
            sort: Sort::Runtime,
        },
    );
    check(rigid_r, RawTag::RIGID_RUNTIME, Sort::Runtime);
    // 57: VAL_SYMBOL
    let sym_x = pool.intern_term(tid, &TermKey::ValSymbol(s_x));
    check(sym_x, RawTag::VAL_SYMBOL, Sort::ComptimeValue);
    // 27: FIELD_TYPE (open subject so it doesn't reduce)
    let ft = pool.intern_term(
        tid,
        &TermKey::FieldType {
            subject: rigid_t,
            field: sym_x,
        },
    );
    check(ft, RawTag::FIELD_TYPE, Sort::Type);
    // 28: VARIANT_FIELD_TYPE
    let vft = pool.intern_term(
        tid,
        &TermKey::VariantFieldType {
            subject: rigid_t,
            variant: sym_x,
            field: TermId::VAL_INT_0,
        },
    );
    check(vft, RawTag::VARIANT_FIELD_TYPE, Sort::Type);
    // 30: ASSOCIATED_TYPE
    let at = pool.intern_term(
        tid,
        &TermKey::AssociatedType {
            interface: d1,
            member: d2,
            subject: rigid_t,
            args: &[TermId::U8],
        },
    );
    check(at, RawTag::ASSOCIATED_TYPE, Sort::Type);
    // 31: ASSOCIATED_VALUE
    let av = pool.intern_term(
        tid,
        &TermKey::AssociatedValue {
            interface: d1,
            member: d2,
            subject: rigid_t,
            args: &[],
        },
    );
    check(av, RawTag::ASSOCIATED_VALUE, Sort::ComptimeValue);
    // 32: ASSOCIATED_TYPE_CALL
    let atc = pool.intern_term(
        tid,
        &TermKey::AssociatedTypeCall {
            interface: d1,
            member: d2,
            subject: rigid_t,
            args: &[TermId::U8],
            call_args: &[TermId::VAL_INT_1],
        },
    );
    check(atc, RawTag::ASSOCIATED_TYPE_CALL, Sort::Type);
    // 33: COMPTIME_CALL (Type, Value, and Runtime domain sorts)
    let cc_ty = pool.intern_term(
        tid,
        &TermKey::ComptimeCall {
            decl: d1,
            ty: TermId::TYPE,
            type_args: &[TermId::U8],
            args: &[TermId::VAL_TRUE],
        },
    );
    check(cc_ty, RawTag::COMPTIME_CALL, Sort::Type);
    let cc_val = pool.intern_term(
        tid,
        &TermKey::ComptimeCall {
            decl: d1,
            ty: TermId::BOOL,
            type_args: &[],
            args: &[rigid_r],
        },
    );
    assert_eq!(pool.sort(cc_val), Sort::ComptimeValue);
    let cc_rt = pool.intern_term(
        tid,
        &TermKey::ComptimeCall {
            decl: d1,
            ty: lift_ptr,
            type_args: &[],
            args: &[],
        },
    );
    assert_eq!(pool.sort(cc_rt), Sort::Runtime);
    // 34: CODE_EXPR
    let ce = pool.intern_term(
        tid,
        &TermKey::CodeExpr {
            context: &[(s_x, TermId::I32)],
            result: TermId::BOOL,
        },
    );
    check(ce, RawTag::CODE_EXPR, Sort::Type);
    // 35: CODE_PATTERN
    let cp = pool.intern_term(
        tid,
        &TermKey::CodePattern {
            subject: TermId::I32,
            context: &[(s_y, TermId::U8)],
        },
    );
    check(cp, RawTag::CODE_PATTERN, Sort::Type);
    // 36: HOLE
    let hole = pool.intern_term(
        tid,
        &TermKey::Hole {
            index: 2,
            sort: Sort::Runtime,
        },
    );
    check(hole, RawTag::HOLE, Sort::Runtime);
    // 37: BOUND
    let b_small = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 3,
            index: 1,
            sort: Sort::Type,
        },
    );
    check(b_small, RawTag::BOUND, Sort::Type);
    // 38: BOUND_LARGE
    let b_large = pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 70_000,
            index: 20_000,
            sort: Sort::ComptimeValue,
        },
    );
    check(b_large, RawTag::BOUND_LARGE, Sort::ComptimeValue);
    // 42: RUNTIME_GLOBAL
    let rg = pool.intern_term(tid, &TermKey::RuntimeGlobal(g_alloc));
    check(rg, RawTag::RUNTIME_GLOBAL, Sort::Runtime);
    // 43: RUNTIME_FIELD
    let rf = pool.intern_term(
        tid,
        &TermKey::RuntimeField {
            base: rg,
            field_index: 2,
        },
    );
    check(rf, RawTag::RUNTIME_FIELD, Sort::Runtime);
    // 44: TYPE_CORE
    let tc = pool.intern_term(
        tid,
        &TermKey::TypeCore {
            holes: &[ParamSpec {
                ty: lift_ptr,
                sort: Sort::Runtime,
            }],
            body: nom1,
        },
    );
    check(tc, RawTag::TYPE_CORE, Sort::Type);
    // 45..52: scalar values
    check(TermId::VAL_UNIT, RawTag::VAL_UNIT, Sort::ComptimeValue);
    check(TermId::VAL_TRUE, RawTag::VAL_BOOL, Sort::ComptimeValue);
    let vc = pool.intern_term(tid, &TermKey::ValChar('λ'));
    check(vc, RawTag::VAL_CHAR, Sort::ComptimeValue);
    let vf16 = pool.intern_term(tid, &TermKey::ValFloat16(0x3C00));
    check(vf16, RawTag::VAL_FLOAT16, Sort::ComptimeValue);
    let vbf16 = pool.intern_term(tid, &TermKey::ValBFloat16(0x3F80));
    check(vbf16, RawTag::VAL_BFLOAT16, Sort::ComptimeValue);
    let vf32 = pool.intern_term(tid, &TermKey::ValFloat32(0x3F80_0000));
    check(vf32, RawTag::VAL_FLOAT32, Sort::ComptimeValue);
    let vf64 = pool.intern_term(tid, &TermKey::ValFloat64(0x3FF0_0000_0000_0000));
    check(vf64, RawTag::VAL_FLOAT64, Sort::ComptimeValue);
    let vi32 = pool.intern_term(tid, &TermKey::ValIntI32(42));
    check(vi32, RawTag::VAL_INT_I32, Sort::ComptimeValue);
    // 53: VAL_INT_BIG (larger than i32)
    let vbig = pool.intern_term(
        tid,
        &TermKey::ValIntBig {
            negative: true,
            limbs: &[0xDEAD_BEEF, 0x1234_5678, 0], // trailing 0 must be stripped!
        },
    );
    check(vbig, RawTag::VAL_INT_BIG, Sort::ComptimeValue);
    if let TermData::ValInt(big) = pool.view(vbig) {
        assert_eq!(big.limbs.as_slice(), &[0xDEAD_BEEF, 0x1234_5678]);
        assert!(big.negative);
    } else {
        panic!("expected ValInt");
    }
    // 54: VAL_DECIMAL (preserving -0.0)
    let vdec = pool.intern_term(
        tid,
        &TermKey::ValDecimal {
            digits: s_digits,
            negative: true,
            exp_negative: true,
            exp_limbs: &[3],
        },
    );
    check(vdec, RawTag::VAL_DECIMAL, Sort::ComptimeValue);
    let neg_zero = pool.intern_term(
        tid,
        &TermKey::ValDecimal {
            digits: pool.intern_sym(tid, "0"),
            negative: true,
            exp_negative: false,
            exp_limbs: &[],
        },
    );
    let pos_zero = pool.intern_term(
        tid,
        &TermKey::ValDecimal {
            digits: pool.intern_sym(tid, "0"),
            negative: false,
            exp_negative: false,
            exp_limbs: &[],
        },
    );
    assert_ne!(neg_zero, pos_zero, "-0.0 must stay distinct from +0.0");
    // 55: VAL_BIT_VEC (high padding bits masked to zero!)
    let vbv = pool.intern_term(
        tid,
        &TermKey::ValBitVec {
            width: 5,
            words: &[0xFFFF_FFFF],
        },
    );
    check(vbv, RawTag::VAL_BIT_VEC, Sort::ComptimeValue);
    if let TermData::ValBitVec(bv) = pool.view(vbv) {
        assert_eq!(bv.width, 5);
        assert_eq!(bv.words.as_slice(), &[0x1F]);
    } else {
        panic!("expected ValBitVec");
    }
    // 56: VAL_STRING
    let vstr = pool.intern_term(tid, &TermKey::ValString(s_x));
    check(vstr, RawTag::VAL_STRING, Sort::ComptimeValue);
    // 58: VAL_TUPLE
    let vtup = pool.intern_term(tid, &TermKey::ValTuple(&[vi32, TermId::VAL_TRUE]));
    check(vtup, RawTag::VAL_TUPLE, Sort::ComptimeValue);
    // 59: VAL_RECORD
    let vrec = pool.intern_term(
        tid,
        &TermKey::ValRecord(&[(s_x, vi32), (s_y, TermId::VAL_FALSE)]),
    );
    check(vrec, RawTag::VAL_RECORD, Sort::ComptimeValue);
    // 60: VAL_NOMINAL
    let vnom = pool.intern_term(
        tid,
        &TermKey::ValNominal {
            ty: nom1,
            variant: Some(1),
            fields: &[vi32],
        },
    );
    check(vnom, RawTag::VAL_NOMINAL, Sort::ComptimeValue);
    // 61: VAL_LIST_CONCAT
    let vlc = pool.intern_term(
        tid,
        &TermKey::ValListConcat {
            ty: nf_t,
            parts: &[vnom],
        },
    );
    check(vlc, RawTag::VAL_LIST_CONCAT, Sort::ComptimeValue);
    // 62: VAL_OPT_NONE
    let von = pool.intern_term(
        tid,
        &TermKey::ValOptional {
            ty: opt_i64,
            value: None,
        },
    );
    check(von, RawTag::VAL_OPT_NONE, Sort::ComptimeValue);
    // 63: VAL_OPT_SOME
    let vos = pool.intern_term(
        tid,
        &TermKey::ValOptional {
            ty: opt_i64,
            value: Some(vi32),
        },
    );
    check(vos, RawTag::VAL_OPT_SOME, Sort::ComptimeValue);
    // 64: VAL_ERR_SUCCESS
    let ves = pool.intern_term(
        tid,
        &TermKey::ValError {
            ty: err_res,
            label: None,
            value: vi32,
        },
    );
    check(ves, RawTag::VAL_ERR_SUCCESS, Sort::ComptimeValue);
    // 65: VAL_ERR_LABEL
    let vel = pool.intern_term(
        tid,
        &TermKey::ValError {
            ty: err_res,
            label: Some(nom0),
            value: vnom,
        },
    );
    check(vel, RawTag::VAL_ERR_LABEL, Sort::ComptimeValue);
    // 66: VAL_FN_NULLARY
    let vfn0 = pool.intern_term(
        tid,
        &TermKey::ValFunction {
            decl: d1,
            args: &[],
        },
    );
    check(vfn0, RawTag::VAL_FN_NULLARY, Sort::ComptimeValue);
    // 67: VAL_FN
    let vfn1 = pool.intern_term(
        tid,
        &TermKey::ValFunction {
            decl: d1,
            args: &[TermId::U8],
        },
    );
    check(vfn1, RawTag::VAL_FN, Sort::ComptimeValue);
    // 68: VAL_METHOD
    let vmeth = pool.intern_term(
        tid,
        &TermKey::ValMethod {
            interface: d1,
            member: d2,
            subject: nom0,
            interface_args: &[TermId::U8],
            method_args: &[TermId::I32],
        },
    );
    check(vmeth, RawTag::VAL_METHOD, Sort::ComptimeValue);
    // 69: VAL_CLOSURE_SNAP
    let vcs = pool.intern_term(
        tid,
        &TermKey::ValClosureSnapshot {
            factory: d3,
            args: &[vi32],
        },
    );
    check(vcs, RawTag::VAL_CLOSURE_SNAP, Sort::ComptimeValue);
    // 70: VAL_CLOSURE
    let vcl = pool.intern_term(
        tid,
        &TermKey::ValClosure {
            ty: clos,
            body_sexpr: s_body,
            captures: &[vi32],
        },
    );
    check(vcl, RawTag::VAL_CLOSURE, Sort::ComptimeValue);
    // 71: VAL_STORE_HANDLE
    let vsh = pool.intern_term(
        tid,
        &TermKey::ValStoreHandle {
            store: 0x0123_4567_89AB_CDEF,
            index: 0xFEDC_BA98_7654_3210,
        },
    );
    check(vsh, RawTag::VAL_STORE_HANDLE, Sort::ComptimeValue);

    // Ensure EVERY active RawTag (`0..=71`, excluding retired tag 29) was exercised!
    for (i, &seen) in seen_tags.iter().enumerate() {
        if i == 29 {
            continue;
        }
        assert!(seen, "RawTag({i}) was not covered by round-trip test");
    }
}

#[test]
fn canonicalization_and_no_special_casing_invariants() {
    let pool = SemanticPool::new();
    let tid = ThreadId::MAIN;

    let e1 = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: DeclId(1),
            args: &[],
        },
    );
    let e2 = pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: DeclId(2),
            args: &[],
        },
    );

    // Empty error row collapses to `result`.
    assert_eq!(
        pool.intern_term(
            tid,
            &TermKey::ErrorResult {
                errors: &[],
                result: TermId::I32
            }
        ),
        TermId::I32
    );

    // Nested error rows flatten, deduplicate, and sort canonically regardless of order.
    let inner = pool.intern_term(
        tid,
        &TermKey::ErrorResult {
            errors: &[e2, e1],
            result: TermId::U64,
        },
    );
    let outer = pool.intern_term(
        tid,
        &TermKey::ErrorResult {
            errors: &[e1],
            result: inner,
        },
    );
    let direct = pool.intern_term(
        tid,
        &TermKey::ErrorResult {
            errors: &[e1, e2],
            result: TermId::U64,
        },
    );
    assert_eq!(outer, direct);
    if let TermData::ErrorResult { errors, result } = pool.view(outer) {
        assert_eq!(errors.len(), 2);
        assert_eq!(result, TermId::U64);
    } else {
        panic!("expected ErrorResult");
    }

    // ContextualClosure with empty context collapses to signature.
    let fn_ty = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: TermId::I32,
                sort: Sort::Runtime,
            }],
            result: TermId::BOOL,
        },
    );
    assert_eq!(
        pool.intern_term(
            tid,
            &TermKey::ContextualClosure {
                context: TermId::VAL_EMPTY_CLOSURE_CTX,
                signature: fn_ty,
            }
        ),
        fn_ty
    );

    // FieldType reduces closed Record + ValSymbol directly.
    let s_a = pool.intern_sym(tid, "a");
    let s_b = pool.intern_sym(tid, "b");
    let rec = pool.intern_term(
        tid,
        &TermKey::Record(&[(s_a, TermId::I32), (s_b, TermId::BOOL)]),
    );
    let sym_b = pool.intern_term(tid, &TermKey::ValSymbol(s_b));
    assert_eq!(
        pool.intern_term(
            tid,
            &TermKey::FieldType {
                subject: rec,
                field: sym_b
            }
        ),
        TermId::BOOL
    );

    // ValListConcat flattens nested ValListConcat of the same list type.
    let list_head = DeclId(899);
    let list_ty = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: list_head,
            sort: Sort::Type,
            args: &[TermId::TYPE],
        },
    );
    let inner_list = pool.intern_term(
        tid,
        &TermKey::ValListConcat {
            ty: list_ty,
            parts: &[TermId::I32, TermId::BOOL],
        },
    );
    let concat_list = pool.intern_term(
        tid,
        &TermKey::ValListConcat {
            ty: list_ty,
            parts: &[inner_list, TermId::STR],
        },
    );
    assert_eq!(
        concat_list,
        pool.intern_term(
            tid,
            &TermKey::ValListConcat {
                ty: list_ty,
                parts: &[TermId::I32, TermId::BOOL, TermId::STR],
            }
        )
    );

    // ErrorResult collapses empty ValListConcat and flattens non-empty ValListConcat.
    let empty_list = pool.intern_term(
        tid,
        &TermKey::ValListConcat {
            ty: list_ty,
            parts: &[],
        },
    );
    assert_eq!(
        pool.intern_term(
            tid,
            &TermKey::ErrorResult {
                errors: &[empty_list],
                result: TermId::I32,
            }
        ),
        TermId::I32
    );
    assert_eq!(
        pool.intern_term(
            tid,
            &TermKey::DeferredErrorResult {
                errors: empty_list,
                result: TermId::I32,
            }
        ),
        TermId::I32
    );

    // NormalForm head NEVER unfolds: Identity<i32> != i32, and Tuple<meta.List<Type>> is generic NF.
    let identity_decl = DeclId(900);
    let id_i32 = pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: identity_decl,
            sort: Sort::Type,
            args: &[TermId::I32],
        },
    );
    assert_ne!(id_i32, TermId::I32);

    let list_decl = DeclId(901);
    let tuple_decl = DeclId(902);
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
            fields: &[TermId::I32, TermId::BOOL],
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
    assert_eq!(pool.raw_tag(tuple_nf), RawTag::NORMAL_FORM_TYPE);
    assert_ne!(
        tuple_nf,
        pool.intern_term(tid, &TermKey::Tuple(&[TermId::I32, TermId::BOOL]))
    );
}

#[test]
fn oversized_extra_and_string_payloads_roundtrip() {
    let pool = SemanticPool::new();
    let tid = ThreadId::MAIN;

    // >64 KiB string -> hits `large_strings`.
    let big_str = "flurry_".repeat(12_000); // 84,000 bytes > 65,536
    let s1 = pool.intern_sym(tid, &big_str);
    let s2 = pool.intern_sym(ThreadId(3), &big_str);
    assert_eq!(s1, s2);
    assert_eq!(pool.sym_str(s1), big_str);

    // >64 KiB extra slice -> hits `large_extras`.
    let big_words: Vec<u32> = (0..20_000u32).collect(); // 80,000 bytes > 65,536
    let slice = pool.alloc_extra(tid, &big_words);
    assert_eq!(pool.extra_slice(slice), big_words.as_slice());

    // >64 KiB term extra payload (e.g. a huge TupleValue of 20,000 elements).
    let elems: Vec<TermId> = (0..20_000u32)
        .map(|i| {
            if i % 2 == 0 {
                TermId::VAL_TRUE
            } else {
                TermId::VAL_FALSE
            }
        })
        .collect();
    let huge_tup1 = pool.intern_term(tid, &TermKey::ValTuple(&elems));
    let huge_tup2 = pool.intern_term(ThreadId(5), &TermKey::ValTuple(&elems));
    assert_eq!(huge_tup1, huge_tup2);
    if let TermData::ValTuple(decoded) = pool.view(huge_tup1) {
        assert_eq!(decoded.as_slice(), elems.as_slice());
    } else {
        panic!("expected ValTuple");
    }
}

#[test]
fn machine_integer_widths_are_distinct_and_preserve_legacy_ids() {
    let pool = SemanticPool::new();
    let mut seen = std::collections::HashSet::new();
    for signed in [false, true] {
        for width in 1..=128 {
            let p = Primitive::fixed_integer(signed, width).unwrap();
            let term = pool.intern_term(ThreadId::MAIN, &TermKey::Primitive(p));
            assert!(seen.insert(term));
            assert_eq!(pool.view(term), TermData::Primitive(p));
            assert_eq!(p.fixed_integer_layout(), Some((signed, width.into())));
            assert_eq!(Primitive::from_fixed_id(p.fixed_id().unwrap()), Some(p));
            assert_eq!(
                p.sexpr_name(),
                format!("{}{width}", if signed { 'i' } else { 'u' })
            );
            assert_eq!(
                p.preinterned_term_id().is_some(),
                matches!(width, 8 | 16 | 32 | 64 | 128)
            );
            let bits = pool.intern_term(
                ThreadId::MAIN,
                &TermKey::Primitive(Primitive::BitVec(width.into())),
            );
            assert_ne!(bits, term);
        }
        assert!(Primitive::fixed_integer(signed, 0).is_none());
        assert!(Primitive::fixed_integer(signed, 129).is_none());
    }
}

#[test]
fn computation_effect_row_canonicalization_preserves_scoped_semantics() {
    let pool = SemanticPool::new();
    let tid = ThreadId::MAIN;
    let alpha = DeclId(101);
    let beta = DeclId(102);
    let state = DeclId(103);
    let rigid_t = pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: DeclId(201),
            sort: Sort::Type,
        },
    );
    let rigid_u = pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: DeclId(202),
            sort: Sort::Type,
        },
    );

    let comp = |ops: &[EffectOpRef<'_>], result: TermId| {
        pool.intern_term(
            tid,
            &TermKey::Computation {
                effects: ops,
                result,
            },
        )
    };

    let op_a = EffectOpRef {
        decl: alpha,
        args: &[],
    };
    let op_b = EffectOpRef {
        decl: beta,
        args: &[],
    };

    // 1. Empty qualifier collapses to underlying result type (`#[] i32 == i32`).
    assert_eq!(comp(&[], TermId::I32), TermId::I32);

    // 2. Provably distinct ops commute (`#[alpha, beta] == #[beta, alpha]`).
    let ab = comp(&[op_a, op_b], TermId::I32);
    let ba = comp(&[op_b, op_a], TermId::I32);
    assert_eq!(ab, ba);

    // 3. Adjacent prefixes flatten (`#alpha #beta i32 == #[alpha, beta] i32`).
    let nested_ab = comp(&[op_a], comp(&[op_b], TermId::I32));
    assert_eq!(nested_ab, ab);

    // 4. Repeated same op flattens without deduplication (`#alpha #alpha == #[alpha, alpha] != #alpha`).
    let single_a = comp(&[op_a], TermId::I32);
    let list_aa = comp(&[op_a, op_a], TermId::I32);
    let nested_aa = comp(&[op_a], comp(&[op_a], TermId::I32));
    assert_eq!(list_aa, nested_aa);
    assert_ne!(list_aa, single_a);

    // 5. Distinct op commutes across repeated same op (`#[alpha, beta, alpha] == #[beta, alpha, alpha]`).
    let aba = comp(&[op_a, op_b, op_a], TermId::I32);
    let baa = comp(&[op_b, op_a, op_a], TermId::I32);
    assert_eq!(aba, baa);

    // 6. Same decl with provably distinct concrete args commutes (`#[State<i32>, State<bool>] == #[State<bool>, State<i32>]`).
    let st_i32 = EffectOpRef {
        decl: state,
        args: &[TermId::I32],
    };
    let st_bool = EffectOpRef {
        decl: state,
        args: &[TermId::BOOL],
    };
    assert_eq!(
        comp(&[st_i32, st_bool], TermId::I32),
        comp(&[st_bool, st_i32], TermId::I32)
    );

    // 7. Same decl with symbolic args NOT provably distinct preserves relative order!
    let st_t = EffectOpRef {
        decl: state,
        args: &[rigid_t],
    };
    let st_u = EffectOpRef {
        decl: state,
        args: &[rigid_u],
    };
    assert_ne!(
        comp(&[st_t, st_i32], TermId::I32),
        comp(&[st_i32, st_t], TermId::I32)
    );
    assert_ne!(
        comp(&[st_t, st_u], TermId::I32),
        comp(&[st_u, st_t], TermId::I32)
    );
    // Unrelated op still commutes freely past symbolic ops while symbolic order stays intact.
    assert_eq!(
        comp(&[op_b, st_t, op_a, st_i32], TermId::I32),
        comp(&[st_t, st_i32, op_a, op_b], TermId::I32)
    );
    assert_ne!(
        comp(&[op_b, st_t, op_a, st_i32], TermId::I32),
        comp(&[st_i32, st_t, op_a, op_b], TermId::I32)
    );
}

#[test]
fn substituting_effect_parameters_joins_nearest_layers_only() {
    let pool = SemanticPool::new();
    let tid = ThreadId::MAIN;
    let bound = |index| {
        pool.intern_term(
            tid,
            &TermKey::Bound {
                depth: 0,
                index,
                sort: Sort::Type,
            },
        )
    };
    let row = |params: &[TermId]| {
        let ops: Vec<_> = params
            .iter()
            .map(|arg| EffectOpRef {
                decl: DeclId(103),
                args: std::slice::from_ref(arg),
            })
            .collect();
        pool.intern_term(
            tid,
            &TermKey::Computation {
                effects: &ops,
                result: TermId::I32,
            },
        )
    };
    let t = bound(0);
    let u = bound(1);
    let x = TermId::I32;
    let y = TermId::BOOL;
    for (args, equal, distinct) in [
        (vec![t, u], vec![x], vec![x, y]),
        (vec![u, t, u], vec![x, x], vec![y, x, y]),
        (vec![t, u, u, t], vec![x, x], vec![x, y, y, x]),
        (vec![t, t, t, u], vec![x, x, x], vec![x, x, x, y]),
    ] {
        let source = row(&args);
        assert_eq!(subst_term(&pool, tid, source, 0, &[x, x]), row(&equal));
        assert_eq!(subst_term(&pool, tid, source, 0, &[x, y]), row(&distinct));
    }

    // Proposal 0017 §3: explicitly stacked `#ask<T> #ask<U> i32` MUST remain distinct from
    // single-layer `#[ask<T>, ask<U>] i32` before substitution, retain TWO layers when `U = T`,
    // and compress back to single-layer distinct ops when `T = i32, U = bool`.
    let stacked_tu = pool.intern_term(
        tid,
        &TermKey::Computation {
            effects: &[EffectOpRef {
                decl: DeclId(103),
                args: &[t],
            }],
            result: pool.intern_term(
                tid,
                &TermKey::Computation {
                    effects: &[EffectOpRef {
                        decl: DeclId(103),
                        args: &[u],
                    }],
                    result: TermId::I32,
                },
            ),
        },
    );
    let single_tu = row(&[t, u]);
    assert_ne!(
        stacked_tu, single_tu,
        "`#ask<T> #ask<U> i32` must remain distinct from `#[ask<T>, ask<U>] i32` before substitution"
    );
    assert_eq!(
        subst_term(&pool, tid, stacked_tu, 0, &[x, x]),
        row(&[x, x]),
        "`#ask<T> #ask<U> i32` must retain two layers after `U = T = i32`"
    );
    assert_eq!(
        subst_term(&pool, tid, single_tu, 0, &[x, x]),
        row(&[x]),
        "`#[ask<T>, ask<U>] i32` must share one layer after `U = T = i32`"
    );
    assert_eq!(
        subst_term(&pool, tid, stacked_tu, 0, &[x, y]),
        row(&[x, y]),
        "`#ask<T> #ask<U> i32` with provably distinct `T = i32, U = bool` normalizes cleanly"
    );
}

#[test]
fn full_extra_lane_keeps_old_slices_and_publishes_across_overflow_banks() {
    let pool = SemanticPool::with_threads(1);
    let tid = ThreadId::MAIN;
    let first = pool.alloc_extra(tid, &[13, 21]);
    let block = vec![0xfeed; EXTRA_CHUNK_LEN];
    for _ in 1..semantic_pool::local::MAX_EXTRA_CHUNKS {
        pool.alloc_extra(tid, &block);
    }
    let spill = pool.alloc_extra(tid, &[34, 55]);
    assert_eq!(unpack_lane(spill.start), SENTINEL_LANE);
    for i in 0..=semantic_pool::handles::LARGE_INDEX_MASK {
        let next = pool.alloc_extra(tid, &[i]);
        assert_eq!(pool.extra_slice(next), &[i]);
    }

    let elems = [TermId::VAL_TRUE, TermId::VAL_FALSE];
    let tuple = pool.intern_term(tid, &TermKey::ValTuple(&elems));
    assert_eq!(tuple, pool.intern_term(tid, &TermKey::ValTuple(&elems)));
    let TermData::ValTuple(decoded) = pool.view(tuple) else {
        panic!("expected tuple after extra overflow")
    };
    assert_eq!(decoded.as_slice(), elems);
    let atoms = [RuntimeAtom::local(9, 3)];
    let env = pool.intern_env(tid, &atoms);
    assert_eq!(pool.env_atoms(env).as_slice(), atoms);
    assert_eq!(pool.extra_slice(first), &[13, 21]);
    assert_eq!(pool.extra_slice(spill), &[34, 55]);
}
