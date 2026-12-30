//! Comprehensive tests for deterministic parallel CGU planning (`threads = 1` vs `threads = 8`),
//! `CguCacheKey` incremental stability, `.flobj`/`.flbc` atomic disk caching, and direct
//! `IirToLlvmEmitter` LLVM-C emission (certified `noalias` from `separated`, `nounwind`,
//! `willreturn`, `nofree`, `nosync`, `memory(...)`).

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIr, BodyIrBuilder, ContractBoundary as BodyBoundary, EffectAbi,
    EffectHandlerInput, EffectOp, ExprId, FunctionPhase, IntegerOp, MatchArmRef, OptSymId,
    PredicateKind, PredicateRole, SafetyLevel as BodySafety, SourceRange,
};
use fcu::{
    ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData, ExtraSlice,
    Fcu, FileId, FnVerificationSummary, MemoryEffect, ModuleId, OptDeclId, PackageId, PurityTier,
    SafetyLevel, StableDefHash128, SummaryInput, TermId, ThreadId, TypeRef, VerifyFlags,
};
use fcu_iir::{
    AffineParamDisposition, CguArtifactKind, CguDiskCache, CguPlanDisplay, CguPlannerConfig,
    CleanupActionKind, EmitError, IirToLlvmEmitter, IirUnit, LlvmFnAttr, LlvmMemoryAttr,
    LlvmParamAttr, MonoKey, ParamContractsSummary, PointerParamAttrs, RecordedOp,
    RecordingLlvmSink, RuntimeEnvShape, SummaryCleanupSite, TargetConfig, encode_cleanup_sites,
    encode_flow_elisions, encode_param_contracts, intern_runtime_env_shape, lower_mono_unit,
    lower_mono_unit_with_shape, plan_cgus,
};

fn span(s: u32, e: u32) -> SourceRange {
    SourceRange::new(s, e)
}

fn reg_decl(
    fcu: &Fcu,
    pkg: PackageId,
    module: ModuleId,
    name: &str,
    path: &str,
    kind: DeclKind,
    attrs: DeclAttrBits,
) -> DeclId {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    let mut stable = [0u8; 16];
    let digest = flurry_hash::Sha256::digest(path.as_bytes());
    stable.copy_from_slice(&digest[..16]);
    let decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg,
        kind,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module,
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128(stable),
    });
    fcu.cold_meta.set_decl_path(decl, path.to_string());
    fcu.decls.sigs.publish(
        decl.0,
        DeclSigData {
            sig: TermId::VOID,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs,
        },
    );
    decl
}

fn make_add_const_body(decl: DeclId, k: u64, callee: Option<DeclId>) -> BodyIr {
    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 40),
    );
    let p_x = b.push_param(TypeRef::from_closed(TermId::U64), OptSymId::NONE, false);
    let x = b.emit_local(p_x, TypeRef::from_closed(TermId::U64), span(1, 2));
    let base = if let Some(c_decl) = callee {
        let fref = b.emit_function(c_decl, TypeRef::from_closed(TermId::U64), span(3, 6));
        b.emit_call_simple(fref, &[x], TypeRef::from_closed(TermId::U64), span(3, 9))
    } else {
        x
    };
    let lit = b.emit_lit_u64(k, TypeRef::from_closed(TermId::U64), span(10, 12));
    let root = b.emit_int_binary(
        IntegerOp::Add,
        base,
        lit,
        TypeRef::from_closed(TermId::U64),
        span(1, 12),
    );
    b.finish(root)
}

fn publish_pure_summary(fcu: &Fcu) -> FnVerificationSummary {
    let id = fcu.summaries.publish(&SummaryInput {
        flags: VerifyFlags::EMPTY
            .with(VerifyFlags::IS_PURE)
            .with(VerifyFlags::TERMINATES)
            .with(VerifyFlags::NO_TRAP_OR_UNWIND)
            .with(VerifyFlags::NO_FREE)
            .with(VerifyFlags::NO_SYNC),
        safety_level: SafetyLevel::Safe,
        purity_tier: PurityTier::P5,
        memory_effect: MemoryEffect::None,
        boundary: ContractBoundary::Public,
        ..SummaryInput::default()
    });
    *fcu.summaries.get(id).expect("summary")
}

#[test]
fn volatile_access_crosses_recursive_calls_and_invalidates_callers() {
    let fcu = Fcu::new(1);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let decls: Vec<_> = (0..14)
        .map(|i| {
            let name = format!("hop_{i}");
            reg_decl(
                &fcu,
                PackageId(0),
                ModuleId(0),
                &name,
                &name,
                DeclKind::Function,
                DeclAttrBits::empty(),
            )
        })
        .collect();
    let publish = |d: DeclId, body: BodyIr| {
        fcu.decls
            .bodies
            .set(d.0, fcu.body_store.insert(Arc::new(body)));
    };
    for i in 1..13 {
        publish(
            decls[i],
            make_add_const_body(decls[i], 1, Some(decls[i + 1])),
        );
    }
    // The callee ABI and its optimistic summary stay unchanged. Only
    // the transitive storage access can disqualify nosync here.
    let summary = fcu.summaries.publish(&SummaryInput {
        flags: VerifyFlags::EMPTY.with(VerifyFlags::NO_SYNC),
        ..SummaryInput::default()
    });
    fcu.decls.verify_summaries.publish(decls[1].0, summary);
    let root = make_add_const_body(decls[0], 0, Some(decls[1]));
    let unit = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(decls[0]),
        root.as_ref(),
        &publish_pure_summary(&fcu),
    )
    .unwrap();
    let cfg = CguPlannerConfig::fast_test(TargetConfig::default());
    let key = || plan_cgus(&fcu, std::slice::from_ref(&unit), &cfg).cgus[0].cache_key;
    let attrs = || {
        let mut sink = RecordingLlvmSink::new();
        IirToLlvmEmitter::new(&fcu, &mut sink)
            .emit_unit(&unit, "x86_64-unknown-linux-gnu")
            .unwrap();
        sink.functions
            .into_iter()
            .find(|f| f.symbol == unit.symbol)
            .unwrap()
            .fn_attrs
    };
    let leaf = decls[13];
    publish(leaf, make_add_const_body(leaf, 0, Some(decls[1])));
    let clean = key();
    assert!(attrs().contains(&LlvmFnAttr::NoSync));

    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        leaf,
        FunctionPhase::Runtime,
        BodySafety::Unsafe,
        BodyBoundary::Public,
        span(0, 40),
    );
    let ty = TypeRef::from_closed(TermId::U64);
    let x = b.push_param(ty, OptSymId::NONE, false);
    let x = b.emit_local(x, ty, span(1, 2));
    let callee = b.emit_function(decls[1], ty, span(3, 5));
    let value = b.emit_call_simple(callee, &[x], ty, span(3, 8));
    let reg = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "reg",
        "reg",
        DeclKind::Static,
        DeclAttrBits::empty(),
    );
    fcu.decls.statics.publish(
        reg.0,
        fcu::StaticData {
            ty: TermId::U64,
            init: TermId::VAL_UNIT,
            is_mut: false,
            volatile: true,
        },
    );
    let ptr_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &semantic_pool::TermKey::Pointer(TermId::U64),
    );
    let ptr = b.emit_static_address(reg, TypeRef::from_closed(ptr_ty), span(9, 12));
    let read = b.emit_read_ptr(ptr, ty, span(9, 12));
    let result = b.emit_int_binary(IntegerOp::Add, value, read, ty, span(3, 12));
    publish(leaf, b.finish(result));
    assert_ne!(clean, key());
    assert!(!attrs().contains(&LlvmFnAttr::NoSync));
    publish(leaf, make_add_const_body(leaf, 2, Some(decls[1])));
    assert_eq!(clean, key());
}

#[test]
fn cgu_partitioning_is_bit_identical_between_1_thread_and_8_threads() {
    let fcu = Arc::new(Fcu::new(8));
    let mut specs = Vec::new();
    for pkg in 0..2u16 {
        for module in 0..3u32 {
            for f_i in 0..4u32 {
                let is_test = pkg == 1 && module == 2 && f_i >= 2;
                let kind = if is_test {
                    DeclKind::Test
                } else {
                    DeclKind::Function
                };
                let name = format!("fn_p{pkg}_m{module}_{f_i}");
                let path = format!("pkg{pkg}.mod{module}.{name}");
                let decl = reg_decl(
                    &fcu,
                    PackageId(pkg),
                    ModuleId(module),
                    &name,
                    &path,
                    kind,
                    if is_test {
                        DeclAttrBits::TEST
                    } else {
                        DeclAttrBits::empty()
                    },
                );
                let body = make_add_const_body(decl, (pkg as u64) * 100 + f_i as u64, None);
                let summary = publish_pure_summary(&fcu);
                specs.push((decl, Arc::new(body), summary));
            }
        }
    }

    let cfg = CguPlannerConfig::fast_test(TargetConfig::default());

    // 1-thread lowering & planning.
    let mut pt1 = fcu.per_thread(ThreadId::MAIN);
    let units_1t: Vec<IirUnit> = specs
        .iter()
        .map(|(decl, body, sum)| {
            lower_mono_unit(
                &mut pt1,
                MonoKey::monomorphic(*decl),
                (**body).as_ref(),
                sum,
            )
            .expect("1t lower")
        })
        .collect();
    let plan_1t = plan_cgus(&fcu, &units_1t, &cfg);

    // 8-thread parallel lowering (deliberately scrambled order across worker threads!).
    let specs_arc = Arc::new(specs);
    let units_8t: Vec<IirUnit> = std::thread::scope(|s| {
        let mut handles = Vec::new();
        for tid_raw in 0..8usize {
            let fcu_ref = Arc::clone(&fcu);
            let specs_ref = Arc::clone(&specs_arc);
            handles.push(s.spawn(move || {
                let mut pt = fcu_ref.per_thread(ThreadId(tid_raw as u16));
                let mut local_units = Vec::new();
                // Visit in reverse interleaved stride so lowering order differs from 1-thread run!
                for idx in (0..specs_ref.len()).rev() {
                    if idx % 8 == tid_raw {
                        let (decl, ref body, sum) = specs_ref[idx];
                        let u = lower_mono_unit(
                            &mut pt,
                            MonoKey::monomorphic(decl),
                            (**body).as_ref(),
                            &sum,
                        )
                        .expect("8t lower");
                        local_units.push(u);
                    }
                }
                local_units
            }));
        }
        let mut all = Vec::new();
        for h in handles {
            all.extend(h.join().expect("worker"));
        }
        all
    });
    let plan_8t = plan_cgus(&fcu, &units_8t, &cfg);

    assert_eq!(
        plan_1t.plan_hash, plan_8t.plan_hash,
        "threads=1 and threads=8 MUST produce bit-identical CguPlan hashes!"
    );
    assert_eq!(plan_1t.cgus.len(), plan_8t.cgus.len());
    for (c1, c8) in plan_1t.cgus.iter().zip(plan_8t.cgus.iter()) {
        assert_eq!(c1.name, c8.name);
        assert_eq!(c1.kind, c8.kind);
        assert_eq!(c1.cache_key, c8.cache_key);
        assert_eq!(c1.defined_symbols, c8.defined_symbols);
        assert_eq!(c1.external_decls, c8.external_decls);
    }
    assert_eq!(
        CguPlanDisplay(&plan_1t).to_string(),
        CguPlanDisplay(&plan_8t).to_string(),
        "S-expression CGU plan dump must be byte-identical"
    );
    assert!(
        !plan_1t.test_cgus().is_empty(),
        "test functions must be isolated into dedicated TestShard CGUs"
    );
}

#[test]
fn cgu_cache_key_stability_across_leaf_edit_and_upstream_abi_invalidation() {
    let fcu = Fcu::new(1);
    let std_fn = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "alloc_helper",
        "std.mem.alloc_helper",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let leaf_fn = reg_decl(
        &fcu,
        PackageId(1),
        ModuleId(1),
        "main_entry",
        "app.main.main_entry",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let test_fn = reg_decl(
        &fcu,
        PackageId(1),
        ModuleId(1),
        "test_basic",
        "app.main.test_basic",
        DeclKind::Test,
        DeclAttrBits::TEST,
    );

    let std_body = make_add_const_body(std_fn, 1, None);
    let leaf_body_v1 = make_add_const_body(leaf_fn, 10, Some(std_fn));
    let leaf_body_v2 = make_add_const_body(leaf_fn, 999, Some(std_fn)); // edited leaf body!
    let test_body = make_add_const_body(test_fn, 5, Some(std_fn));

    let pure_sum = publish_pure_summary(&fcu);
    let cfg = CguPlannerConfig::fast_test(TargetConfig::default());

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let u_std = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(std_fn),
        std_body.as_ref(),
        &pure_sum,
    )
    .unwrap();
    let u_leaf_v1 = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(leaf_fn),
        leaf_body_v1.as_ref(),
        &pure_sum,
    )
    .unwrap();
    let u_leaf_v2 = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(leaf_fn),
        leaf_body_v2.as_ref(),
        &pure_sum,
    )
    .unwrap();
    let u_test = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(test_fn),
        test_body.as_ref(),
        &pure_sum,
    )
    .unwrap();

    let plan_v1 = plan_cgus(&fcu, &[u_std.clone(), u_leaf_v1, u_test.clone()], &cfg);
    let plan_v2 = plan_cgus(
        &fcu,
        &[u_std.clone(), u_leaf_v2.clone(), u_test.clone()],
        &cfg,
    );

    let std_cgu_v1 = plan_v1.cgu_for_module(PackageId(0), ModuleId(0))[0];
    let std_cgu_v2 = plan_v2.cgu_for_module(PackageId(0), ModuleId(0))[0];
    let leaf_cgu_v1 = plan_v1.cgu_for_module(PackageId(1), ModuleId(1))[0];
    let leaf_cgu_v2 = plan_v2.cgu_for_module(PackageId(1), ModuleId(1))[0];
    let test_cgu_v1 = plan_v1.test_cgus()[0];
    let test_cgu_v2 = plan_v2.test_cgus()[0];

    // Editing leaf module MUST leave upstream std module CGU AND test shard CGU 100% UNCHANGED!
    assert_eq!(
        std_cgu_v1.cache_key, std_cgu_v2.cache_key,
        "upstream library CGU cache key must be 100% unchanged after editing leaf module!"
    );
    assert_eq!(
        test_cgu_v1.cache_key, test_cgu_v2.cache_key,
        "unaffected test shard CGU cache key must remain unchanged!"
    );
    assert_ne!(
        leaf_cgu_v1.cache_key, leaf_cgu_v2.cache_key,
        "edited leaf module CGU cache key MUST change!"
    );
    assert_eq!(std_cgu_v1.artifact_kind, CguArtifactKind::Flobj);

    // Changing upstream callee's certified behavior ABI (MemoryEffect::None -> Unknown)
    // MUST invalidate caller's CGU cache key via `external_decls`!
    let impure_sum_id = fcu.summaries.publish(&SummaryInput {
        flags: VerifyFlags::EMPTY,
        memory_effect: MemoryEffect::Unknown,
        ..SummaryInput::default()
    });
    let impure_sum = *fcu.summaries.get(impure_sum_id).unwrap();
    let u_std_impure = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(std_fn),
        std_body.as_ref(),
        &impure_sum,
    )
    .unwrap();
    let plan_v3 = plan_cgus(&fcu, &[u_std_impure, u_leaf_v2, u_test], &cfg);
    let leaf_cgu_v3 = plan_v3.cgu_for_module(PackageId(1), ModuleId(1))[0];
    assert_ne!(
        leaf_cgu_v2.cache_key, leaf_cgu_v3.cache_key,
        "external callee ABI/attribute change MUST invalidate caller CGU cache key!"
    );

    // Release ThinLTO config selects `.flbc` for library CGUs and `.flobj` for tests!
    let rel_cfg = CguPlannerConfig::release_thinlto(TargetConfig::default());
    let plan_rel = plan_cgus(&fcu, &[u_std], &rel_cfg);
    assert_eq!(plan_rel.cgus[0].artifact_kind, CguArtifactKind::Flbc);
    assert!(
        plan_rel.cgus[0]
            .cache_key
            .relative_cache_path(CguArtifactKind::Flbc)
            .to_string_lossy()
            .ends_with(".flbc")
    );
}

#[test]
fn cgu_abi_shared_dedup_and_disk_cache_roundtrip() {
    let fcu = Fcu::new(1);
    let fn_decl = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "alloc_push",
        "std.vec.alloc_push",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let body = make_add_const_body(fn_decl, 7, None);
    let summary = publish_pure_summary(&fcu);
    let args = fcu.pool.alloc_term_slice(ThreadId::MAIN, &[TermId::U8]);

    let shape_a = RuntimeEnvShape::custom_allocator_ptr(1, TermId::TY_PTR_VOID);
    let shape_b = RuntimeEnvShape::custom_allocator_ptr(2, TermId::TY_PTR_VOID);
    let key_a = MonoKey::new(fn_decl, args, intern_runtime_env_shape(shape_a.clone()));
    let key_b = MonoKey::new(fn_decl, args, intern_runtime_env_shape(shape_b.clone()));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let ua = lower_mono_unit_with_shape(&mut pt, key_a, &shape_a, body.as_ref(), &summary).unwrap();
    let ub = lower_mono_unit_with_shape(&mut pt, key_b, &shape_b, body.as_ref(), &summary).unwrap();

    let cfg = CguPlannerConfig::default();
    fcu_iir::symbol::validate_definitions(&[ua.clone(), ub.clone()]).unwrap();
    let mut conflict = ub.clone();
    conflict.link_digest[31] ^= 1;
    assert!(fcu_iir::symbol::validate_definitions(&[ua.clone(), conflict]).is_err());
    let mut conflict = ub.clone();
    conflict.content_hash[0] ^= 1;
    assert!(fcu_iir::symbol::validate_definitions(&[ua.clone(), conflict]).is_err());
    let plan = plan_cgus(&fcu, &[ua.clone(), ub], &cfg);
    assert_eq!(plan.abi_shared_dedup_count, 1);
    assert_eq!(
        plan.cgus[0].defined_symbols.len(),
        1,
        "ABI-shared alloc_a & alloc_b must emit ONE physical machine function in CGU"
    );

    // Atomic on-disk `.flobj` cache round-trip in a unique temp directory.
    let tmp_dir =
        std::env::temp_dir().join(format!("fcu_iir_cgu_cache_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let cache = CguDiskCache::new(&tmp_dir);
    let cgu = &plan.cgus[0];
    assert!(cache.lookup(cgu.cache_key, cgu.artifact_kind).is_none());

    let mut sink = RecordingLlvmSink::new();
    let mut emitter = IirToLlvmEmitter::new(&fcu, &mut sink);
    let bytes = emitter
        .emit_cgu(cgu, &[ua], &cfg.target.triple)
        .expect("emit_cgu");
    assert!(bytes.starts_with(b"FLOBJ\0"));

    cache
        .write_atomic(cgu.cache_key, cgu.artifact_kind, &bytes)
        .expect("atomic write");
    assert!(cache.lookup(cgu.cache_key, cgu.artifact_kind).is_some());
    assert_eq!(
        cache.read(cgu.cache_key, cgu.artifact_kind).unwrap(),
        Some(bytes)
    );
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn direct_llvm_emitter_attaches_certified_summary_attrs_and_emits_instructions() {
    let fcu = Fcu::new(1);
    let decl = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "copy_disjoint",
        "std.mem.copy_disjoint",
        DeclKind::Function,
        DeclAttrBits::INLINE_ALWAYS,
    );
    let eff_op = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "trace",
        "std.trace",
        DeclKind::EffectOp,
        DeclAttrBits::empty(),
    );

    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        decl,
        FunctionPhase::Runtime,
        BodySafety::Verified,
        BodyBoundary::Public,
        span(0, 100),
    );
    let p_dst = b.push_param(
        TypeRef::from_closed(TermId::TY_PTR_U8),
        OptSymId::NONE,
        false,
    );
    let p_src = b.push_param(
        TypeRef::from_closed(TermId::TY_PTR_U8),
        OptSymId::NONE,
        false,
    );

    // Read *src, write *dst, fire a direct effect inside handler, and attach an elided check + cleanup drop!
    let src_ref = b.emit_local(p_src, TypeRef::from_closed(TermId::TY_PTR_U8), span(5, 8));
    let dst_ref = b.emit_local(p_dst, TypeRef::from_closed(TermId::TY_PTR_U8), span(10, 13));
    let byte_val = b.emit_read_ptr(src_ref, TypeRef::from_closed(TermId::U8), span(15, 20));
    let write_op = b.emit_write_ptr(
        dst_ref,
        byte_val,
        TypeRef::from_closed(TermId::VOID),
        span(21, 30),
    );

    let true_lit = b.emit_lit_bool(true, TypeRef::from_closed(TermId::BOOL), span(31, 35));
    let elided_chk = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::Assert),
        true_lit,
        TypeRef::from_closed(TermId::VOID),
        span(31, 36),
    );

    let eff_req = b.emit_effect_request(
        EffectOp {
            declaration: eff_op,
            arguments: ExtraSlice::EMPTY,
        },
        EffectAbi::Direct,
        0,
        TypeRef::from_closed(TermId::VOID),
        &[],
        TypeRef::from_closed(TermId::VOID),
        span(40, 48),
    );
    let wild_pat = b.pat_wild(span(50, 51));
    let unit_expr = b.emit_unit(TypeRef::from_closed(TermId::VOID), span(52, 54));
    let eff_hdl = b.emit_effect_handle(
        eff_req,
        &[EffectHandlerInput {
            operation: EffectOp {
                declaration: eff_op,
                arguments: ExtraSlice::EMPTY,
            },
            abi: EffectAbi::Direct,
            is_inline: false,
            fallback: None,
            signature: TypeRef::from_closed(TermId::VOID),
            arms: &[MatchArmRef {
                pattern: wild_pat,
                guard: ExprId::NONE,
                body: unit_expr,
            }],
        }],
        &[],
        TypeRef::from_closed(TermId::VOID),
        span(40, 60),
    );
    let root = b.emit_block(
        &[write_op, elided_chk, eff_hdl],
        byte_val,
        TypeRef::from_closed(TermId::U8),
        span(0, 70),
    );
    let body = b.finish(root);

    // Encode certified `NOALIAS` on param 0 only, plus `separated(0, 1)` + pointer attributes.
    // Issue 0177: pairwise `separated_pairs` alone must NEVER promote a parameter to global
    // LLVM `noalias`; only explicit `fcu_verify`-certified `PointerParamAttrs::NOALIAS` may.
    let param_words = encode_param_contracts(&ParamContractsSummary {
        params: vec![
            (
                PointerParamAttrs::WRITEONLY
                    | PointerParamAttrs::NONNULL
                    | PointerParamAttrs::NO_CAPTURE
                    | PointerParamAttrs::NOALIAS,
                AffineParamDisposition::BorrowMut,
            ),
            (
                PointerParamAttrs::READONLY
                    | PointerParamAttrs::NONNULL
                    | PointerParamAttrs::NO_CAPTURE,
                AffineParamDisposition::BorrowRead,
            ),
        ],
        separated_pairs: vec![(0, 1)],
    });
    let elision_words = encode_flow_elisions(&[elided_chk.0]);
    let cleanup_words = encode_cleanup_sites(&[SummaryCleanupSite {
        guard_root: false,
        body_expr_id: root.0,
        action: CleanupActionKind::InvokeDrop,
        field_index: None,
        local: p_src,
        payload: TermId::TY_PTR_U8.0,
    }]);

    let sum_id = fcu.summaries.publish(&SummaryInput {
        flags: VerifyFlags::EMPTY
            .with(VerifyFlags::TERMINATES)
            .with(VerifyFlags::NO_TRAP_OR_UNWIND)
            .with(VerifyFlags::NO_FREE)
            .with(VerifyFlags::NO_SYNC),
        safety_level: SafetyLevel::Verified,
        purity_tier: PurityTier::P3,
        memory_effect: MemoryEffect::ArgMemReadWrite,
        boundary: ContractBoundary::Public,
        param_contracts: &param_words,
        flow_elisions: &elision_words,
        cleanup_sites: &cleanup_words,
        ..SummaryInput::default()
    });
    let summary = *fcu.summaries.get(sum_id).unwrap();

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let unit = lower_mono_unit(&mut pt, MonoKey::monomorphic(decl), body.as_ref(), &summary)
        .expect("lowering");

    let mut sink = RecordingLlvmSink::new();
    let mut emitter = IirToLlvmEmitter::new(&fcu, &mut sink);
    emitter
        .emit_unit(&unit, "x86_64-unknown-linux-gnu")
        .expect("direct LLVM emission must succeed");

    assert!(sink.module_ended);
    let rec = sink.find_fn(&unit.symbol).expect("emitted function");

    // Verify ALL certified LLVM function attributes from `FnVerificationSummary`!
    assert!(rec.fn_attrs.contains(&LlvmFnAttr::NoUnwind));
    assert!(rec.fn_attrs.contains(&LlvmFnAttr::WillReturn));
    assert!(rec.fn_attrs.contains(&LlvmFnAttr::NoFree));
    assert!(rec.fn_attrs.contains(&LlvmFnAttr::NoSync));
    assert!(
        rec.fn_attrs
            .contains(&LlvmFnAttr::Memory(LlvmMemoryAttr::ArgMemReadWrite))
    );
    assert!(rec.fn_attrs.contains(&LlvmFnAttr::AlwaysInline));

    // Verify `noalias` is emitted ONLY from explicit `PointerParamAttrs::NOALIAS` (param 0),
    // and NOT synthesized from pairwise `separated(0, 1)` alone (param 1, issue 0177).
    assert!(rec.param_attrs.contains(&(0, LlvmParamAttr::NoAlias)));
    assert!(!rec.param_attrs.contains(&(1, LlvmParamAttr::NoAlias)));
    assert!(rec.param_attrs.contains(&(0, LlvmParamAttr::WriteOnly)));
    assert!(rec.param_attrs.contains(&(1, LlvmParamAttr::ReadOnly)));
    assert!(rec.param_attrs.contains(&(0, LlvmParamAttr::NonNull)));
    assert!(rec.param_attrs.contains(&(1, LlvmParamAttr::NoCapture)));

    // Verify emitted LLVM-C instruction stream contains EffectHandle/EffectRequest, DropCall,
    // Load/Store, and ZERO Trap (because `elided_chk` was proven elided!).
    let all_ops: Vec<&RecordedOp> = rec
        .blocks
        .iter()
        .flat_map(|(_, _, ops)| ops.iter())
        .collect();
    assert!(all_ops.iter().any(|op| matches!(
        op,
        RecordedOp::EffectRequest {
            abi: EffectAbi::Direct,
            ..
        }
    )));
    assert!(
        all_ops
            .iter()
            .any(|op| matches!(op, RecordedOp::EffectHandleEnter { handler_count: 1 }))
    );
    assert!(
        all_ops
            .iter()
            .any(|op| matches!(op, RecordedOp::Call { .. })),
        "injected DropCall must emit a direct call to drop glue"
    );
    assert!(
        !all_ops.iter().any(|op| matches!(op, RecordedOp::Trap)),
        "elided CheckPredicate must NOT emit any LLVM trap!"
    );

    // Also verify `IirToLlvmEmitter::emit_unit` strictly blocks unverified/invalid IirUnits!
    let mut bad_unit = unit;
    bad_unit.return_ty = TypeRef::from_closed(fcu.pool.intern_term(
        ThreadId::MAIN,
        &semantic_pool::TermKey::Hole {
            index: 0,
            sort: fcu::Sort::Type,
        },
    ));
    let mut sink2 = RecordingLlvmSink::new();
    let mut emitter2 = IirToLlvmEmitter::new(&fcu, &mut sink2);
    let err = emitter2
        .emit_unit(&bad_unit, "x86_64-unknown-linux-gnu")
        .expect_err("emitter MUST reject invalid IirUnit");
    assert!(matches!(err, EmitError::VerificationFailed(_)));
}

#[test]
fn drop_carrier_changes_invalidate_the_callers_cache_key() {
    let fcu = Fcu::new(1);
    let decl = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "caller",
        "app.caller",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let body = make_add_const_body(decl, 1, None);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut unit = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(decl),
        body.as_ref(),
        &publish_pure_summary(&fcu),
    )
    .unwrap();
    let mut key = |carrier| {
        let mut shape = RuntimeEnvShape::empty();
        shape
            .slots
            .push(fcu_iir::RuntimeEnvSlotSpec::physical(&fcu.pool, 0, carrier));
        unit.drop_glues = vec![fcu_iir::DropGlueRoot::new(
            TermId::U32,
            intern_runtime_env_shape(shape),
        )];
        unit.recompute_hashes(&fcu);
        unit.content_hash
    };
    assert_ne!(key(TermId::TY_PTR_U8), key(TermId::U32));
    assert_ne!(key(TermId::U32), key(TermId::U64));
    assert_eq!(key(TermId::TY_PTR_U8), key(TermId::TY_PTR_VOID));
}

#[test]
fn generic_struct_with_optional_option_case_field_uses_niche_layout() {
    use fcu::{
        ImplHeaderData, ImplPhase, NominalHeaderData, PackageEntry, PackageFlags, Sort, TypeHeadKey,
    };
    use fcu_iir::{PhysicalLlvmType, lower_term_to_physical_type};
    use semantic_pool::TermKey;

    let mut fcu = Fcu::new(1);
    let pkg_sym = fcu.pool.intern_sym(ThreadId::MAIN, "test_pkg");
    let module = fcu.modules.add_module(PackageId(0), None, true, pkg_sym);
    let pkg = fcu.packages.push_package(PackageEntry {
        id: PackageId(0),
        name: pkg_sym,
        semantic_id: 1,
        flags: PackageFlags::IS_PRIMARY,
        merkle_key: [0; 32],
        root_module: module,
        tests: Box::new([]),
        mounted_flimg: None,
    });

    let option_case_trait = reg_decl(
        &fcu,
        pkg,
        module,
        "OptionCase",
        "builtin.OptionCase",
        DeclKind::Trait,
        DeclAttrBits::empty(),
    );
    fcu.protocols.option_case_trait = Some(option_case_trait);

    // struct NonNull where T { ptr: *T }
    let nonnull_decl = reg_decl(
        &fcu,
        pkg,
        module,
        "NonNull",
        "builtin.mem.NonNull",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let bound_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let ptr_t = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(bound_t));
    let ptr_field_sym = fcu.pool.intern_sym(ThreadId::MAIN, "ptr");
    let nonnull_fields = fcu
        .pool
        .alloc_extra(ThreadId::MAIN, &[ptr_field_sym.0, ptr_t.0]);
    fcu.decls.nominals.publish(
        nonnull_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: nonnull_fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );

    // impl OptionCase for NonNull<T> where T
    let nonnull_generic = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: nonnull_decl,
            args: &[bound_t],
        },
    );
    let oc_impl = reg_decl(
        &fcu,
        pkg,
        module,
        "impl",
        "builtin.mem.impl_option_case_nonnull",
        DeclKind::Impl,
        DeclAttrBits::empty(),
    );
    fcu.decls.impls.publish(
        oc_impl.0,
        ImplHeaderData {
            trait_decl: option_case_trait,
            subject: nonnull_generic,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index.publish_bucket(
        option_case_trait,
        TypeHeadKey::nominal(nonnull_decl),
        vec![oc_impl],
    );

    // struct Holder where T { p: ?NonNull<T> }
    let holder_decl = reg_decl(
        &fcu,
        pkg,
        module,
        "Holder",
        "test_pkg.Holder",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let opt_nonnull_t = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(nonnull_generic));
    let p_sym = fcu.pool.intern_sym(ThreadId::MAIN, "p");
    let holder_fields = fcu
        .pool
        .alloc_extra(ThreadId::MAIN, &[p_sym.0, opt_nonnull_t.0]);
    fcu.decls.nominals.publish(
        holder_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: holder_fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );

    // struct Wrap where X { f: ?X }
    let wrap_decl = reg_decl(
        &fcu,
        pkg,
        module,
        "Wrap",
        "test_pkg.Wrap",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let opt_bound_t = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(bound_t));
    let f_sym = fcu.pool.intern_sym(ThreadId::MAIN, "f");
    let wrap_fields = fcu
        .pool
        .alloc_extra(ThreadId::MAIN, &[f_sym.0, opt_bound_t.0]);
    fcu.decls.nominals.publish(
        wrap_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: wrap_fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );

    // struct Outer where T { w: Wrap<NonNull<T>> }
    let outer_decl = reg_decl(
        &fcu,
        pkg,
        module,
        "Outer",
        "test_pkg.Outer",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let wrap_nonnull_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: wrap_decl,
            args: &[nonnull_generic],
        },
    );
    let w_sym = fcu.pool.intern_sym(ThreadId::MAIN, "w");
    let outer_fields = fcu
        .pool
        .alloc_extra(ThreadId::MAIN, &[w_sym.0, wrap_nonnull_t.0]);
    fcu.decls.nominals.publish(
        outer_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: outer_fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );

    let nonnull_u64 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: nonnull_decl,
            args: &[TermId::U64],
        },
    );
    let holder_u64 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: holder_decl,
            args: &[TermId::U64],
        },
    );
    let wrap_nonnull_u64 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: wrap_decl,
            args: &[nonnull_u64],
        },
    );
    let wrap_u64 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: wrap_decl,
            args: &[TermId::U64],
        },
    );
    let outer_u64 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: outer_decl,
            args: &[TermId::U64],
        },
    );
    let holder_open = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: holder_decl,
            args: &[bound_t],
        },
    );

    let nonnull_phys = PhysicalLlvmType::Struct {
        fields: vec![PhysicalLlvmType::Ptr],
        packed: false,
    };
    let niche_holder_phys = PhysicalLlvmType::Struct {
        fields: vec![nonnull_phys.clone()],
        packed: false,
    };
    assert_eq!(
        lower_term_to_physical_type(&fcu, holder_u64),
        niche_holder_phys
    );
    assert_eq!(
        lower_term_to_physical_type(&fcu, wrap_nonnull_u64),
        niche_holder_phys
    );
    assert_eq!(
        lower_term_to_physical_type(&fcu, outer_u64),
        PhysicalLlvmType::Struct {
            fields: vec![niche_holder_phys],
            packed: false,
        }
    );
    assert_eq!(
        lower_term_to_physical_type(&fcu, wrap_u64),
        PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Struct {
                fields: vec![PhysicalLlvmType::Int(1), PhysicalLlvmType::Int(64)],
                packed: false,
            }],
            packed: false,
        }
    );
    assert_eq!(
        lower_term_to_physical_type(&fcu, holder_open),
        PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Struct {
                fields: vec![PhysicalLlvmType::Int(1), nonnull_phys],
                packed: false,
            }],
            packed: false,
        }
    );
}

#[test]
fn parameterized_and_named_trait_impls_produce_distinct_fl3_symbols() {
    use fcu::{ImplHeaderData, ImplPhase, PackageEntry, PackageFlags};
    use semantic_pool::TermKey;

    let fcu = Fcu::new(1);
    let pkg_sym = fcu.pool.intern_sym(ThreadId::MAIN, "codec_base");
    let module = fcu.modules.add_module(PackageId(0), None, true, pkg_sym);
    let pkg = fcu.packages.push_package(PackageEntry {
        id: PackageId(0),
        name: pkg_sym,
        semantic_id: 2,
        flags: PackageFlags::IS_PRIMARY,
        merkle_key: [0; 32],
        root_module: module,
        tests: Box::new([]),
        mounted_flimg: None,
    });

    let codec_decl = reg_decl(
        &fcu,
        pkg,
        module,
        "HexCodec",
        "codec_base.HexCodec",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let trait_decl = reg_decl(
        &fcu,
        pkg,
        module,
        "WireEncode",
        "codec_base.WireEncode",
        DeclKind::Trait,
        DeclAttrBits::empty(),
    );
    let marker_trait = reg_decl(
        &fcu,
        pkg,
        module,
        "Marker",
        "codec_base.Marker",
        DeclKind::Trait,
        DeclAttrBits::empty(),
    );
    let subject = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: codec_decl,
            args: &[],
        },
    );

    let sym_lower = fcu.pool.intern_sym(ThreadId::MAIN, "hex_lower");
    let sym_upper = fcu.pool.intern_sym(ThreadId::MAIN, "hex_upper");
    let term_lower = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValSymbol(sym_lower));
    let term_upper = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValSymbol(sym_upper));

    let make_impl_method = |tag_path: &str,
                            clauses_words: &[u32],
                            named_impl: OptSymId,
                            k: u64|
     -> (DeclId, IirUnit) {
        let impl_decl = reg_decl(
            &fcu,
            pkg,
            module,
            "impl",
            tag_path,
            DeclKind::Impl,
            DeclAttrBits::empty(),
        );
        let clauses = if clauses_words.is_empty() {
            ExtraSlice::EMPTY
        } else {
            fcu.pool.alloc_extra(ThreadId::MAIN, clauses_words)
        };
        fcu.decls.impls.publish(
            impl_decl.0,
            ImplHeaderData {
                trait_decl,
                subject,
                type_params: ExtraSlice::EMPTY,
                clauses,
                phase: ImplPhase::Runtime,
                named_impl,
                assoc_recipes: ExtraSlice::EMPTY,
                methods: ExtraSlice::EMPTY,
            },
        );
        let method_sym = fcu.pool.intern_sym(ThreadId::MAIN, "encode_wire");
        let mut stable = [0u8; 16];
        let digest = flurry_hash::Sha256::digest(format!("{tag_path}.encode_wire").as_bytes());
        stable.copy_from_slice(&digest[..16]);
        let method_decl = fcu.decls.alloc_static_decl(DeclMeta {
            pkg,
            kind: DeclKind::Method,
            boundary: ContractBoundary::Public,
            file: FileId(0),
            module,
            flags: DeclFlags::IS_PUBLIC,
            hir_item: 0,
            name: method_sym,
            parent: OptDeclId::some(impl_decl),
            stable_hash: StableDefHash128(stable),
        });
        fcu.decls.sigs.publish(
            method_decl.0,
            DeclSigData {
                sig: TermId::VOID,
                type_params: ExtraSlice::EMPTY,
                normal_params: ExtraSlice::EMPTY,
                param_domains: ExtraSlice::EMPTY,
                capabilities: ExtraSlice::EMPTY,
                requirements: ExtraSlice::EMPTY,
                result_guarantees: ExtraSlice::EMPTY,
                defaults: ExtraSlice::EMPTY,
                lexical_plan_id: 0,
                safety_level: SafetyLevel::Safe,
                attrs: DeclAttrBits::empty(),
            },
        );
        let body = make_add_const_body(method_decl, k, None);
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let unit = lower_mono_unit(
            &mut pt,
            MonoKey::monomorphic(method_decl),
            body.as_ref(),
            &publish_pure_summary(&fcu),
        )
        .expect("lower impl method");
        (method_decl, unit)
    };

    let (m_lower, u_lower) = make_impl_method("impl_lower", &[1, term_lower.0], OptSymId::NONE, 1);
    let (m_upper, u_upper) = make_impl_method("impl_upper", &[1, term_upper.0], OptSymId::NONE, 2);
    let named_a = OptSymId::some(fcu.pool.intern_sym(ThreadId::MAIN, "named_a"));
    let named_b = OptSymId::some(fcu.pool.intern_sym(ThreadId::MAIN, "named_b"));
    let (m_na, u_na) = make_impl_method("impl_na", &[], named_a, 3);
    let (m_nb, u_nb) = make_impl_method("impl_nb", &[], named_b, 4);
    let (m_req, u_req) = make_impl_method(
        "impl_req",
        &[2, subject.0, marker_trait.0, 0],
        OptSymId::NONE,
        5,
    );
    let (m_not_req, u_not_req) = make_impl_method(
        "impl_not_req",
        &[6, subject.0, marker_trait.0, 0],
        OptSymId::NONE,
        6,
    );

    let units = vec![u_lower, u_upper, u_na, u_nb, u_req, u_not_req];
    fcu_iir::symbol::validate_definitions(&units).expect(
        "distinct parameterized/named/conditional impls must not collide on FL3 linkage symbol",
    );

    let syms: std::collections::HashSet<&str> = units.iter().map(|u| u.symbol.as_str()).collect();
    assert_eq!(syms.len(), units.len());

    let decl_digests: std::collections::HashSet<[u8; 32]> =
        [m_lower, m_upper, m_na, m_nb, m_req, m_not_req]
            .into_iter()
            .map(|d| {
                let mut h = flurry_hash::Sha256::new();
                fcu::hash::term::hash_decl_canonical(&fcu, d, &mut h);
                h.finalize()
            })
            .collect();
    assert_eq!(decl_digests.len(), 6);
}

#[test]
fn issue_0016_and_0018_q3_semantic_and_physical_layout_parity() {
    use fcu::{NominalHeaderData, PackageEntry, PackageFlags, Sort};
    use fcu_iir::{lower_term_to_physical_type, physical_type_size_align};
    use semantic_pool::TermKey;

    let mut fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let pkg_sym = fcu.pool.intern_sym(tid, "test_pkg");
    let module = fcu.modules.add_module(PackageId(0), None, true, pkg_sym);
    let pkg = fcu.packages.push_package(PackageEntry {
        id: PackageId(0),
        name: pkg_sym,
        semantic_id: 1,
        flags: PackageFlags::IS_PRIMARY,
        merkle_key: [0; 32],
        root_module: module,
        tests: Box::new([]),
        mounted_flimg: None,
    });

    let tuple_head = reg_decl(
        &fcu,
        pkg,
        module,
        "Tuple",
        "builtin.Tuple",
        DeclKind::NormalFormHead,
        DeclAttrBits::empty(),
    );
    let list_head = reg_decl(
        &fcu,
        pkg,
        module,
        "List",
        "meta.List",
        DeclKind::NormalFormHead,
        DeclAttrBits::empty(),
    );
    let array_head = reg_decl(
        &fcu,
        pkg,
        module,
        "Array",
        "builtin.Array",
        DeclKind::NormalFormHead,
        DeclAttrBits::empty(),
    );
    fcu.protocols.tuple_nf_decl = Some(tuple_head);

    let assert_parity = |fcu: &Fcu, ty: TermId, expected: (u64, u64)| {
        let mut world = fcu_iir::FcuLayoutWorld::new(fcu, tid);
        let mut fuel = 100_000usize;
        let sem = semantic_pool::compute_layout(&mut world, ty, &mut fuel)
            .expect("semantic_pool::compute_layout must succeed");
        let phys = lower_term_to_physical_type(fcu, ty);
        let (ps, pa) = physical_type_size_align(&phys, fcu.target_pointer_bits);
        assert_eq!(
            (sem.size, sem.align),
            (ps, pa),
            "semantic layout {:?} diverged from physical layout {:?} ({:?})",
            sem,
            (ps, pa),
            phys
        );
        assert_eq!((ps, pa), expected, "unexpected layout for {:?}", phys);
    };

    let iface = fcu.pool.intern_term(
        tid,
        &TermKey::TraitObject {
            interface: DeclId(220),
            args: &[],
        },
    );
    let view = fcu.pool.intern_term(tid, &TermKey::Pointer(iface));
    let view_ptr = fcu.pool.intern_term(tid, &TermKey::Pointer(view));
    let maybe = fcu.pool.intern_term(tid, &TermKey::Optional(view));
    assert_parity(&fcu, view, (16, 8));
    assert_parity(&fcu, view_ptr, (8, 8));
    // The view has two words. This world supplies no OptionCase evidence
    // for it, so the enclosing optional must also store a discriminant.
    assert!(!fcu.has_option_case_impl(view));
    assert_parity(&fcu, maybe, (24, 8));
    let context = fcu
        .pool
        .intern_term(tid, &TermKey::ClosureContextValue(&[TermId::TY_PTR_U8]));
    let contextual = fcu.pool.intern_term(
        tid,
        &TermKey::ContextualClosure {
            context,
            signature: view,
        },
    );
    assert_parity(&fcu, contextual, (24, 8));

    // L1: nested optionals, Pair struct with ??u8 fields, Array<??u8, 2>
    let opt_u8 = fcu.pool.intern_term(tid, &TermKey::Optional(TermId::U8));
    let opt2_u8 = fcu.pool.intern_term(tid, &TermKey::Optional(opt_u8));
    let opt3_u8 = fcu.pool.intern_term(tid, &TermKey::Optional(opt2_u8));
    let opt_bool = fcu.pool.intern_term(tid, &TermKey::Optional(TermId::BOOL));
    let opt_never = fcu.pool.intern_term(tid, &TermKey::Optional(TermId::NEVER));
    assert_parity(&fcu, opt_u8, (2, 1));
    assert_parity(&fcu, opt2_u8, (3, 1));
    assert_parity(&fcu, opt3_u8, (4, 1));
    assert_parity(&fcu, opt_bool, (2, 1));
    assert_parity(&fcu, opt_never, (0, 1));

    let pair_decl = reg_decl(
        &fcu,
        pkg,
        module,
        "Pair",
        "app.Pair",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let sa = fcu.pool.intern_sym(tid, "a");
    let sb = fcu.pool.intern_sym(tid, "b");
    let pair_fields = fcu
        .pool
        .alloc_extra(tid, &[sa.0, opt2_u8.0, sb.0, opt2_u8.0]);
    fcu.decls.nominals.publish(
        pair_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: pair_fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );
    let pair_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: pair_decl,
            args: &[],
        },
    );
    assert_parity(&fcu, pair_ty, (6, 1));
    {
        let mut world = fcu_iir::FcuLayoutWorld::new(&fcu, tid);
        let mut fuel = 100_000usize;
        assert_eq!(
            semantic_pool::compute_field_offset(&mut world, pair_ty, sb, &mut fuel).unwrap(),
            3
        );
    }

    let two = fcu.pool.intern_term(tid, &TermKey::ValIntI32(2));
    let arr_opt2 = fcu.pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: array_head,
            sort: Sort::Type,
            args: &[opt2_u8, two],
        },
    );
    assert_parity(&fcu, arr_opt2, (6, 1));

    // L2: unit enums at 1, 2, 255, 256, 257, 258, 65536, 65537 variants
    for (count, expected) in [
        (1usize, (0u64, 1u64)),
        (2, (1, 1)),
        (255, (1, 1)),
        (256, (1, 1)),
        (257, (2, 2)),
        (258, (2, 2)),
        (65_536, (2, 2)),
        (65_537, (4, 4)),
    ] {
        let ed = reg_decl(
            &fcu,
            pkg,
            module,
            &format!("UnitEnum{count}"),
            &format!("app.UnitEnum{count}"),
            DeclKind::Enum,
            DeclAttrBits::empty(),
        );
        let mut words = Vec::with_capacity(1 + count * 3);
        words.push(count as u32);
        let vname = fcu.pool.intern_sym(tid, "v");
        for _ in 0..count {
            words.push(vname.0);
            words.push(0);
            words.push(0);
        }
        let vslice = fcu.pool.alloc_extra(tid, &words);
        fcu.decls.nominals.publish(
            ed.0,
            NominalHeaderData {
                kind: DeclKind::Enum,
                packed_mode: 0,
                is_sized: true,
                is_comptime_only: false,
                align_override: 0,
                type_params: ExtraSlice::EMPTY,
                fields: ExtraSlice::EMPTY,
                variants: vslice,
                nf_result_ty: fcu::OptTermId::NONE,
            },
        );
        let ety = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: ed,
                args: &[],
            },
        );
        assert_parity(&fcu, ety, expected);
    }

    // L3: payload enums across bool/u8/u16/u32/u64/u128 + 1-variant tagless enum
    let s_empty = fcu.pool.intern_sym(tid, "empty");
    let s_num = fcu.pool.intern_sym(tid, "number");
    let s_f0 = fcu.pool.intern_sym(tid, "0");
    for (idx, (pay_ty, expected)) in [
        (TermId::BOOL, (2u64, 1u64)),
        (TermId::U8, (2, 1)),
        (TermId::U16, (4, 2)),
        (TermId::U32, (8, 4)),
        (TermId::U64, (16, 8)),
        (TermId::U128, (32, 16)),
    ]
    .into_iter()
    .enumerate()
    {
        let ed = reg_decl(
            &fcu,
            pkg,
            module,
            &format!("Payload{idx}"),
            &format!("app.Payload{idx}"),
            DeclKind::Enum,
            DeclAttrBits::empty(),
        );
        let vslice = fcu
            .pool
            .alloc_extra(tid, &[2, s_empty.0, 0, 0, s_num.0, 1, 1, s_f0.0, pay_ty.0]);
        fcu.decls.nominals.publish(
            ed.0,
            NominalHeaderData {
                kind: DeclKind::Enum,
                packed_mode: 0,
                is_sized: true,
                is_comptime_only: false,
                align_override: 0,
                type_params: ExtraSlice::EMPTY,
                fields: ExtraSlice::EMPTY,
                variants: vslice,
                nf_result_ty: fcu::OptTermId::NONE,
            },
        );
        let ety = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: ed,
                args: &[],
            },
        );
        assert_parity(&fcu, ety, expected);
    }

    // Single-variant payload enum (tagless): `enum Single { only(u32) }` -> (4, 4).
    let single_ed = reg_decl(
        &fcu,
        pkg,
        module,
        "Single",
        "app.Single",
        DeclKind::Enum,
        DeclAttrBits::empty(),
    );
    let single_vs = fcu
        .pool
        .alloc_extra(tid, &[1, s_num.0, 1, 1, s_f0.0, TermId::U32.0]);
    fcu.decls.nominals.publish(
        single_ed.0,
        NominalHeaderData {
            kind: DeclKind::Enum,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: ExtraSlice::EMPTY,
            variants: single_vs,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );
    let single_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: single_ed,
            args: &[],
        },
    );
    assert_parity(&fcu, single_ty, (4, 4));

    // Q3: Tuple NF with ValListConcat and ValNominal representations -> (16, 8).
    let list_of_type = fcu.pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: list_head,
            sort: Sort::Type,
            args: &[TermId::TYPE],
        },
    );
    let list_concat = fcu.pool.intern_term(
        tid,
        &TermKey::ValListConcat {
            ty: list_of_type,
            parts: &[TermId::U8, TermId::U64],
        },
    );
    let tuple_concat = fcu.pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: tuple_head,
            sort: Sort::Type,
            args: &[list_concat],
        },
    );
    assert_parity(&fcu, tuple_concat, (16, 8));

    let list_nom = fcu.pool.intern_term(
        tid,
        &TermKey::ValNominal {
            ty: list_of_type,
            variant: None,
            fields: &[TermId::U8, TermId::U64],
        },
    );
    let tuple_nom = fcu.pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: tuple_head,
            sort: Sort::Type,
            args: &[list_nom],
        },
    );
    assert_parity(&fcu, tuple_nom, (16, 8));
}

#[test]
fn issue_0037_and_0031_fn_attrs_and_trap_guards() {
    use fcu_iir::{LlvmFnAttr, RecordedOp};
    use semantic_pool::{Primitive, TermKey};

    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let pkg = PackageId(0);
    let module = ModuleId(0);
    let sp = SourceRange::new(0, 10);

    let make_fn_decl = |name: &str, ret: TermId| -> DeclId {
        let sym = fcu.pool.intern_sym(tid, name);
        let d = fcu.decls.alloc_static_decl(DeclMeta {
            pkg,
            kind: DeclKind::Function,
            boundary: ContractBoundary::Public,
            file: FileId(0),
            module,
            flags: DeclFlags::IS_PUBLIC,
            hir_item: 0,
            name: sym,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128([name.len() as u8; 16]),
        });
        let sig = fcu.pool.intern_term(
            tid,
            &TermKey::Function {
                params: &[],
                result: ret,
            },
        );
        fcu.decls.sigs.publish(
            d.0,
            DeclSigData {
                sig,
                type_params: ExtraSlice::EMPTY,
                normal_params: ExtraSlice::EMPTY,
                param_domains: ExtraSlice::EMPTY,
                capabilities: ExtraSlice::EMPTY,
                requirements: ExtraSlice::EMPTY,
                result_guarantees: ExtraSlice::EMPTY,
                defaults: ExtraSlice::EMPTY,
                lexical_plan_id: 0,
                safety_level: SafetyLevel::Safe,
                attrs: DeclAttrBits::empty(),
            },
        );
        d
    };

    // 1. Never-returning function must attach `noreturn` and MUST NOT attach `willreturn`
    //    even if a stale verify summary marked TERMINATES + NO_TRAP_OR_UNWIND.
    let panic_decl = make_fn_decl("panic_stub", TermId::NEVER);
    let mut b_panic = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        panic_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        sp,
    );
    let abort_sym = fcu.pool.intern_sym(tid, "Control.panic");
    let abort_e = b_panic.emit_intrinsic(
        DeclId(0x494E_5452),
        abort_sym.0,
        None,
        &[],
        TypeRef::from_closed(TermId::NEVER),
        sp,
    );
    let mut pt = fcu.per_thread(tid);
    let u_panic = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(panic_decl),
        b_panic.finish(abort_e).as_ref(),
        &publish_pure_summary(&fcu),
    )
    .expect("lower panic stub");
    let mut sink_panic = RecordingLlvmSink::new().with_direct_effect_dispatch(true);
    IirToLlvmEmitter::new(&fcu, &mut sink_panic)
        .emit_unit(&u_panic, "x86_64-unknown-linux-gnu")
        .expect("emit panic stub");
    let rec_panic = sink_panic
        .functions
        .iter()
        .find(|f| f.symbol == u_panic.symbol)
        .expect("panic fn recorded");
    assert!(
        rec_panic.fn_attrs.contains(&LlvmFnAttr::NoReturn),
        "Never-returning function must have noreturn"
    );
    assert!(
        !rec_panic.fn_attrs.contains(&LlvmFnAttr::WillReturn),
        "Never-returning function must NOT have willreturn"
    );
    assert!(
        rec_panic
            .blocks
            .iter()
            .flat_map(|(_, _, ops)| ops.iter())
            .any(|op| matches!(op, RecordedOp::Trap)),
        "panic stub must emit llvm.trap"
    );

    // 2. Integer division must emit a Trap + Unreachable guard and omit `willreturn`.
    let div_decl = make_fn_decl("div_i32", TermId::I32);
    let mut b_div = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        div_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        sp,
    );
    let lhs = b_div.emit_lit_i64(10, TypeRef::from_closed(TermId::I32), sp);
    let rhs = b_div.emit_lit_i64(0, TypeRef::from_closed(TermId::I32), sp);
    let q = b_div.emit_int_binary(
        body_ir::IntegerOp::DivideTrunc,
        lhs,
        rhs,
        TypeRef::from_closed(TermId::I32),
        sp,
    );
    let u_div = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(div_decl),
        b_div.finish(q).as_ref(),
        &publish_pure_summary(&fcu),
    )
    .expect("lower div");
    let mut sink_div = RecordingLlvmSink::new().with_direct_effect_dispatch(true);
    IirToLlvmEmitter::new(&fcu, &mut sink_div)
        .emit_unit(&u_div, "x86_64-unknown-linux-gnu")
        .expect("emit div");
    let rec_div = sink_div
        .functions
        .iter()
        .find(|f| f.symbol == u_div.symbol)
        .expect("div fn recorded");
    assert!(
        !rec_div.fn_attrs.contains(&LlvmFnAttr::WillReturn),
        "trapping integer division unit must NOT have willreturn"
    );
    assert!(
        rec_div
            .blocks
            .iter()
            .flat_map(|(_, _, ops)| ops.iter())
            .any(|op| matches!(op, RecordedOp::Trap)),
        "integer division must emit a trap guard"
    );
    assert!(
        rec_div
            .blocks
            .iter()
            .flat_map(|(_, _, ops)| ops.iter())
            .any(|op| matches!(op, RecordedOp::Unreachable)),
        "integer division trap block must terminate with unreachable"
    );

    // 3. Dynamic BitIndex must emit a bounds-check Trap + Unreachable and omit `willreturn`.
    let bidx_decl = make_fn_decl("bit_idx", TermId::BOOL);
    let bv4 = fcu
        .pool
        .intern_term(tid, &TermKey::Primitive(Primitive::BitVec(4)));
    let mut b_bidx = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        bidx_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        sp,
    );
    let bv_val = b_bidx.emit_lit_u64(0b1010, TypeRef::from_closed(bv4), sp);
    let idx_val = b_bidx.emit_lit_u64(9, TypeRef::from_closed(TermId::U32), sp);
    let bit = b_bidx.emit_binary(
        body_ir::RawOp::BIT_INDEX,
        bv_val,
        idx_val,
        TypeRef::from_closed(TermId::BOOL),
        sp,
    );
    let u_bidx = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(bidx_decl),
        b_bidx.finish(bit).as_ref(),
        &publish_pure_summary(&fcu),
    )
    .expect("lower bit_idx");
    let mut sink_bidx = RecordingLlvmSink::new().with_direct_effect_dispatch(true);
    IirToLlvmEmitter::new(&fcu, &mut sink_bidx)
        .emit_unit(&u_bidx, "x86_64-unknown-linux-gnu")
        .expect("emit bit_idx");
    let rec_bidx = sink_bidx
        .functions
        .iter()
        .find(|f| f.symbol == u_bidx.symbol)
        .expect("bit_idx fn recorded");
    assert!(
        !rec_bidx.fn_attrs.contains(&LlvmFnAttr::WillReturn),
        "dynamic BitIndex unit must NOT have willreturn"
    );
    assert!(
        rec_bidx
            .blocks
            .iter()
            .flat_map(|(_, _, ops)| ops.iter())
            .any(|op| matches!(op, RecordedOp::Trap)),
        "dynamic BitIndex must emit an OOB trap guard"
    );

    // 4. Pure non-trapping terminating function STILL receives `willreturn`.
    let add_decl = make_fn_decl("pure_add", TermId::I32);
    let body_add = make_add_const_body(add_decl, 7, None);
    let u_add = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(add_decl),
        body_add.as_ref(),
        &publish_pure_summary(&fcu),
    )
    .expect("lower pure add");
    let mut sink_add = RecordingLlvmSink::new().with_direct_effect_dispatch(true);
    IirToLlvmEmitter::new(&fcu, &mut sink_add)
        .emit_unit(&u_add, "x86_64-unknown-linux-gnu")
        .expect("emit pure add");
    let rec_add = sink_add
        .functions
        .iter()
        .find(|f| f.symbol == u_add.symbol)
        .expect("pure add fn recorded");
    assert!(
        rec_add.fn_attrs.contains(&LlvmFnAttr::WillReturn),
        "pure non-trapping terminating function must retain willreturn"
    );
}

#[test]
fn packed_byte_ptr_field_emits_align1_and_cont_drop_abort_keeps_void_ptr_abi() {
    use body_ir::{LocalFlags, LocalMeta};
    use fcu::{DeclAttrBits, ExtraSlice, NominalHeaderData, SafetyLevel};
    use semantic_pool::{Primitive, TermKey};

    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let sp = SourceRange::DUMMY;

    // 1. `^attrs.packed.byte` struct `{ pad: u8, v: i64 }`: ReadPtr/WritePtr through `PtrField`
    //    must emit `align 1` load/store (`LoadAligned { align: 1 }` / `StoreAligned { align: 1 }`).
    let packed_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Struct,
        boundary: fcu::ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::empty(),
        hir_item: 0,
        name: fcu.pool.intern_sym(tid, "PackedPair"),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    let pad_sym = fcu.pool.intern_sym(tid, "pad");
    let v_sym = fcu.pool.intern_sym(tid, "v");
    let fields_slice = fcu
        .pool
        .alloc_extra(tid, &[pad_sym.0, TermId::U8.0, v_sym.0, TermId::I64.0]);
    fcu.decls.nominals.publish(
        packed_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: semantic_pool::PackedMode::Byte as u8,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: fields_slice,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );
    let packed_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: packed_decl,
            args: &[],
        },
    );
    let packed_ptr_ty = fcu.pool.intern_term(tid, &TermKey::Pointer(packed_ty));
    let i64_ptr_ty = fcu.pool.intern_term(tid, &TermKey::Pointer(TermId::I64));

    let rd_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary: fcu::ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::empty(),
        hir_item: 0,
        name: fcu.pool.intern_sym(tid, "read_write_packed_v"),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    let rd_sig = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[semantic_pool::ParamSpec {
                ty: packed_ptr_ty,
                sort: semantic_pool::Sort::Runtime,
            }],
            result: TermId::I64,
        },
    );
    fcu.decls.sigs.publish(
        rd_decl.0,
        DeclSigData {
            sig: rd_sig,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::empty(),
        },
    );

    let mut b_rd = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        rd_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        sp,
    );
    b_rd.header.param_count = 1;
    let p_loc = b_rd.push_local(LocalMeta::new(
        TypeRef::from_closed(packed_ptr_ty),
        OptSymId::NONE,
        LocalFlags::PARAM,
        0,
    ));
    let p0 = b_rd.emit_local(p_loc, TypeRef::from_closed(packed_ptr_ty), sp);
    let pf0 = b_rd.emit_ptr_field(
        p0,
        OptDeclId::some(packed_decl),
        1,
        TypeRef::from_closed(i64_ptr_ty),
        sp,
    );
    let loaded = b_rd.emit_read_ptr(pf0, TypeRef::from_closed(TermId::I64), sp);
    let p1 = b_rd.emit_local(p_loc, TypeRef::from_closed(packed_ptr_ty), sp);
    let pf1 = b_rd.emit_ptr_field(
        p1,
        OptDeclId::some(packed_decl),
        1,
        TypeRef::from_closed(i64_ptr_ty),
        sp,
    );
    let wr = b_rd.emit_write_ptr(pf1, loaded, TypeRef::from_closed(TermId::VOID), sp);
    let root_rd = b_rd.emit_block(&[wr], loaded, TypeRef::from_closed(TermId::I64), sp);
    let mut pt = fcu.per_thread(tid);
    let u_rd = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(rd_decl),
        b_rd.finish(root_rd).as_ref(),
        &publish_pure_summary(&fcu),
    )
    .expect("lower packed read/write");
    let mut sink_rd = RecordingLlvmSink::new();
    IirToLlvmEmitter::new(&fcu, &mut sink_rd)
        .emit_unit(&u_rd, "x86_64-unknown-linux-gnu")
        .expect("emit packed read/write");
    let rec_rd = sink_rd
        .functions
        .iter()
        .find(|f| f.symbol == u_rd.symbol)
        .expect("packed fn recorded");
    let rd_ops: Vec<&RecordedOp> = rec_rd
        .blocks
        .iter()
        .flat_map(|(_, _, ops)| ops.iter())
        .collect();
    assert!(
        rd_ops
            .iter()
            .any(|op| matches!(op, RecordedOp::LoadAligned { align: 1, .. })),
        "ReadPtr on PackedMode::Byte PtrField must emit align 1 load; ops={rd_ops:?}"
    );
    assert!(
        rd_ops
            .iter()
            .any(|op| matches!(op, RecordedOp::StoreAligned { align: 1, .. })),
        "WritePtr on PackedMode::Byte PtrField must emit align 1 store; ops={rd_ops:?}"
    );

    // 2. `cont_drop_abort` intrinsic inside a `Continuation` drop glue unit:
    //    must NOT set `uses_capturing_continuations()`, must preserve `void(ptr)` ABI,
    //    and must call `flurry_cont_abort(cont_p, exec_ctx)`.
    let cont_ty = fcu
        .pool
        .intern_term(tid, &TermKey::Primitive(Primitive::Continuation));
    let cont_ptr_ty = fcu.pool.intern_term(tid, &TermKey::Pointer(cont_ty));
    let drop_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary: fcu::ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::empty(),
        hir_item: 0,
        name: fcu.pool.intern_sym(tid, "cont_drop_glue_test"),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    let drop_sig = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[semantic_pool::ParamSpec {
                ty: cont_ptr_ty,
                sort: semantic_pool::Sort::Runtime,
            }],
            result: TermId::VOID,
        },
    );
    fcu.decls.sigs.publish(
        drop_decl.0,
        DeclSigData {
            sig: drop_sig,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::empty(),
        },
    );

    let mut b_drop = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        drop_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        sp,
    );
    b_drop.header.param_count = 1;
    let k_slot = b_drop.push_local(LocalMeta::new(
        TypeRef::from_closed(cont_ptr_ty),
        OptSymId::NONE,
        LocalFlags::PARAM,
        0,
    ));
    let kp = b_drop.emit_local(k_slot, TypeRef::from_closed(cont_ptr_ty), sp);
    let op_sym = fcu.pool.intern_sym(tid, "cont_drop_abort");
    let abort_call = b_drop.emit_intrinsic(
        DeclId(0x494E_5452),
        op_sym.0,
        None,
        &[kp],
        TypeRef::from_closed(TermId::VOID),
        sp,
    );
    let u_drop = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(drop_decl),
        b_drop.finish(abort_call).as_ref(),
        &publish_pure_summary(&fcu),
    )
    .expect("lower cont drop glue");
    assert!(
        !u_drop.uses_capturing_continuations(&fcu),
        "cont_drop_abort must NOT set uses_capturing_continuations (preserves void(ptr) drop ABI)"
    );
    let mut sink_drop = RecordingLlvmSink::new().with_direct_effect_dispatch(true);
    IirToLlvmEmitter::new(&fcu, &mut sink_drop)
        .emit_unit(&u_drop, "x86_64-unknown-linux-gnu")
        .expect("emit cont drop glue");
    let rec_drop = sink_drop
        .functions
        .iter()
        .find(|f| f.symbol == u_drop.symbol)
        .expect("cont drop fn recorded");
    assert_eq!(
        rec_drop.param_tys.len(),
        1,
        "Continuation drop glue must keep exact 1-param void(ptr) ABI"
    );
    assert!(
        !rec_drop.fn_attrs.contains(&LlvmFnAttr::WillReturn),
        "cont_drop_abort invokes arbitrary suspended-stack destructors so must omit willreturn"
    );
    let abort_ext = sink_drop
        .functions
        .iter()
        .find(|f| f.symbol == "flurry_cont_abort")
        .expect("flurry_cont_abort must be declared");
    assert!(
        rec_drop
            .blocks
            .iter()
            .flat_map(|(_, _, ops)| ops.iter())
            .any(|op| matches!(op, RecordedOp::Call { callee, arg_count: 2 } if *callee == abort_ext.id)),
        "Continuation drop glue must call flurry_cont_abort(cont_p, exec_ctx)"
    );
}

#[test]
fn issue_0054_volatile_struct_field_static_and_issue_0042_c_abi_verifier() {
    use body_ir::{LocalFlags, LocalMeta};
    use fcu::{DeclAttrBits, ExtraSlice, NominalHeaderData, SafetyLevel, StaticData};
    use fcu_iir::{CallConv, LlvmParamAttr, verify_iir_unit};
    use semantic_pool::{ParamSpec, Primitive, Sort, TermKey};

    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let sp = SourceRange::DUMMY;

    // ── Part A (Issue 0054): Field-level volatile + volatile static ──
    let mixed_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Struct,
        boundary: fcu::ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::empty(),
        hir_item: 0,
        name: fcu.pool.intern_sym(tid, "MixedReg"),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    let norm_sym = fcu.pool.intern_sym(tid, "normal");
    let mmio_sym = fcu.pool.intern_sym(tid, "mmio");
    let mixed_fields = fcu
        .pool
        .alloc_extra(tid, &[norm_sym.0, TermId::I32.0, mmio_sym.0, TermId::I32.0]);
    fcu.decls.nominals.publish(
        mixed_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: mixed_fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );
    let vf_slice = fcu.pool.alloc_extra(tid, &[1u32]);
    fcu.decls
        .nominal_volatile_fields
        .publish(mixed_decl.0, vf_slice);

    let mixed_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: mixed_decl,
            args: &[],
        },
    );
    let mixed_ptr_ty = fcu.pool.intern_term(tid, &TermKey::Pointer(mixed_ty));
    let i32_ptr_ty = fcu.pool.intern_term(tid, &TermKey::Pointer(TermId::I32));

    let rw_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary: fcu::ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::empty(),
        hir_item: 0,
        name: fcu.pool.intern_sym(tid, "touch_mixed"),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    let rw_sig = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: mixed_ptr_ty,
                sort: Sort::Runtime,
            }],
            result: TermId::I32,
        },
    );
    fcu.decls.sigs.publish(
        rw_decl.0,
        DeclSigData {
            sig: rw_sig,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::empty(),
        },
    );
    let mut b_rw = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        rw_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        sp,
    );
    b_rw.header.param_count = 1;
    let p_loc = b_rw.push_local(LocalMeta::new(
        TypeRef::from_closed(mixed_ptr_ty),
        OptSymId::NONE,
        LocalFlags::PARAM,
        0,
    ));
    let p0 = b_rw.emit_local(p_loc, TypeRef::from_closed(mixed_ptr_ty), sp);
    let pf_norm = b_rw.emit_ptr_field(
        p0,
        OptDeclId::some(mixed_decl),
        0,
        TypeRef::from_closed(i32_ptr_ty),
        sp,
    );
    let c1 = b_rw.emit_lit_i64(1, TypeRef::from_closed(TermId::I32), sp);
    let wr_norm = b_rw.emit_write_ptr(pf_norm, c1, TypeRef::from_closed(TermId::VOID), sp);

    let p1 = b_rw.emit_local(p_loc, TypeRef::from_closed(mixed_ptr_ty), sp);
    let pf_mmio_w = b_rw.emit_ptr_field(
        p1,
        OptDeclId::some(mixed_decl),
        1,
        TypeRef::from_closed(i32_ptr_ty),
        sp,
    );
    let c2 = b_rw.emit_lit_i64(2, TypeRef::from_closed(TermId::I32), sp);
    let wr_mmio = b_rw.emit_write_ptr(pf_mmio_w, c2, TypeRef::from_closed(TermId::VOID), sp);

    let p2 = b_rw.emit_local(p_loc, TypeRef::from_closed(mixed_ptr_ty), sp);
    let pf_mmio_r = b_rw.emit_ptr_field(
        p2,
        OptDeclId::some(mixed_decl),
        1,
        TypeRef::from_closed(i32_ptr_ty),
        sp,
    );
    let rd_mmio = b_rw.emit_read_ptr(pf_mmio_r, TypeRef::from_closed(TermId::I32), sp);
    let root_rw = b_rw.emit_block(
        &[wr_norm, wr_mmio],
        rd_mmio,
        TypeRef::from_closed(TermId::I32),
        sp,
    );

    let mut pt = fcu.per_thread(tid);
    let u_rw = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(rw_decl),
        b_rw.finish(root_rw).as_ref(),
        &publish_pure_summary(&fcu),
    )
    .expect("lower volatile mixed");
    let mut sink_rw = RecordingLlvmSink::new();
    IirToLlvmEmitter::new(&fcu, &mut sink_rw)
        .emit_unit(&u_rw, "x86_64-unknown-linux-gnu")
        .expect("emit volatile mixed");
    let rec_rw = sink_rw
        .functions
        .iter()
        .find(|f| f.symbol == u_rw.symbol)
        .expect("touch_mixed recorded");
    let ops_rw: Vec<&RecordedOp> = rec_rw
        .blocks
        .iter()
        .flat_map(|(_, _, ops)| ops.iter())
        .collect();
    assert!(
        ops_rw
            .iter()
            .any(|op| matches!(op, RecordedOp::StoreVolatile { .. })),
        "volatile field write must emit StoreVolatile; ops={ops_rw:?}"
    );
    assert!(
        ops_rw
            .iter()
            .any(|op| matches!(op, RecordedOp::LoadVolatile { .. })),
        "volatile field read must emit LoadVolatile; ops={ops_rw:?}"
    );
    assert!(
        !rec_rw.fn_attrs.contains(&LlvmFnAttr::NoSync),
        "volatile unit must NOT carry nosync; attrs={:?}",
        rec_rw.fn_attrs
    );
    assert!(
        !rec_rw
            .fn_attrs
            .iter()
            .any(|a| matches!(a, LlvmFnAttr::Memory(_))),
        "volatile unit must NOT carry memory(...) attr; attrs={:?}",
        rec_rw.fn_attrs
    );
    assert!(
        !rec_rw
            .param_attrs
            .iter()
            .any(|(_, a)| matches!(a, LlvmParamAttr::ReadOnly | LlvmParamAttr::WriteOnly)),
        "volatile pointer param must NOT carry readonly/writeonly; param_attrs={:?}",
        rec_rw.param_attrs
    );

    let st_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Static,
        boundary: fcu::ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::VOLATILE,
        hir_item: 0,
        name: fcu.pool.intern_sym(tid, "MMIO_REG"),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    fcu.decls.statics.publish(
        st_decl.0,
        StaticData {
            ty: TermId::I32,
            init: TermId::VAL_UNIT,
            is_mut: false,
            volatile: true,
        },
    );
    let st_rd_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary: fcu::ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::empty(),
        hir_item: 0,
        name: fcu.pool.intern_sym(tid, "read_mmio_static"),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    let st_rd_sig = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[],
            result: TermId::I32,
        },
    );
    fcu.decls.sigs.publish(
        st_rd_decl.0,
        DeclSigData {
            sig: st_rd_sig,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Unsafe,
            attrs: DeclAttrBits::empty(),
        },
    );
    let mut b_st = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        st_rd_decl,
        FunctionPhase::Runtime,
        BodySafety::Unsafe,
        BodyBoundary::Public,
        sp,
    );
    let sa = b_st.emit_static_address(st_decl, TypeRef::from_closed(i32_ptr_ty), sp);
    let ld_st = b_st.emit_read_ptr(sa, TypeRef::from_closed(TermId::I32), sp);
    let mut st_summary = publish_pure_summary(&fcu);
    st_summary.safety_level = SafetyLevel::Unsafe as u8;
    let u_st = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(st_rd_decl),
        b_st.finish(ld_st).as_ref(),
        &st_summary,
    )
    .expect("lower volatile static read");
    let mut sink_st = RecordingLlvmSink::new();
    IirToLlvmEmitter::new(&fcu, &mut sink_st)
        .emit_unit(&u_st, "x86_64-unknown-linux-gnu")
        .expect("emit volatile static read");
    let rec_st = sink_st
        .functions
        .iter()
        .find(|f| f.symbol == u_st.symbol)
        .expect("read_mmio_static recorded");
    assert!(
        rec_st
            .blocks
            .iter()
            .flat_map(|(_, _, ops)| ops.iter())
            .any(|op| matches!(op, RecordedOp::LoadVolatile { .. })),
        "volatile static read must emit LoadVolatile"
    );
    assert!(
        !rec_st.fn_attrs.contains(&LlvmFnAttr::NoSync),
        "volatile static reader must omit nosync"
    );

    // ── Part B (Issue 0042): Backend C ABI verifier rejects unclassified aggregates & Flurry types ──
    let big_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Struct,
        boundary: fcu::ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::empty(),
        hir_item: 0,
        name: fcu.pool.intern_sym(tid, "Big24"),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    let fa = fcu.pool.intern_sym(tid, "a");
    let fb = fcu.pool.intern_sym(tid, "b");
    let fc = fcu.pool.intern_sym(tid, "c");
    let big_fields = fcu.pool.alloc_extra(
        tid,
        &[
            fa.0,
            TermId::I64.0,
            fb.0,
            TermId::I64.0,
            fc.0,
            TermId::I64.0,
        ],
    );
    fcu.decls.nominals.publish(
        big_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: big_fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );
    let big_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: big_decl,
            args: &[],
        },
    );

    let mut bad_c_unit = u_st.clone();
    bad_c_unit.link_attrs.abi = CallConv::C;
    bad_c_unit.return_ty = TypeRef::from_closed(big_ty);
    let bad_c_errs = verify_iir_unit(&fcu, &bad_c_unit)
        .expect_err("CallConv::C returning unclassified 24-byte struct Big24 must be rejected");
    assert!(
        bad_c_errs.iter().any(|e| matches!(
            e,
            fcu_iir::IirVerifyError::ErrorEffectAbiContamination { .. }
        )),
        "expected ErrorEffectAbiContamination for Big24, got {bad_c_errs:?}"
    );

    let opt_i32 = fcu.pool.intern_term(tid, &TermKey::Optional(TermId::I32));
    let mut bad_opt_unit = u_st.clone();
    bad_opt_unit.link_attrs.abi = CallConv::C;
    bad_opt_unit.return_ty = TypeRef::from_closed(opt_i32);
    let bad_opt_errs = verify_iir_unit(&fcu, &bad_opt_unit)
        .expect_err("CallConv::C returning non-niche ?i32 must be rejected");
    assert!(
        bad_opt_errs.iter().any(|e| matches!(
            e,
            fcu_iir::IirVerifyError::ErrorEffectAbiContamination { .. }
        )),
        "expected ErrorEffectAbiContamination for ?i32, got {bad_opt_errs:?}"
    );

    let bv4 = fcu
        .pool
        .intern_term(tid, &TermKey::Primitive(Primitive::BitVec(4)));
    let mut bad_bv_unit = u_st.clone();
    bad_bv_unit.link_attrs.abi = CallConv::C;
    bad_bv_unit.return_ty = TypeRef::from_closed(bv4);
    let bad_bv_errs = verify_iir_unit(&fcu, &bad_bv_unit)
        .expect_err("CallConv::C returning BitVec<4> must be rejected");
    assert!(
        bad_bv_errs.iter().any(|e| matches!(
            e,
            fcu_iir::IirVerifyError::ErrorEffectAbiContamination { .. }
        )),
        "expected ErrorEffectAbiContamination for BitVec<4>, got {bad_bv_errs:?}"
    );

    let mut ok_c_unit = u_st.clone();
    ok_c_unit.link_attrs.abi = CallConv::C;
    verify_iir_unit(&fcu, &ok_c_unit)
        .expect("CallConv::C returning i32 with empty env/effects must pass verify_iir_unit");
}

#[test]
fn compact_match_plan_emits_llvm_switch_shared_arm_and_respects_structural_exact_fallback() {
    use body_ir::{
        CompactDagNode, CompactMatchPlan, ExtraIdx, MatchPlanFlags, PatInlineLit, dag_tag,
        switch_tag,
    };

    let fcu = Fcu::new(1);
    let pkg = PackageId(1);
    let module = ModuleId(0);
    let decl = reg_decl(
        &fcu,
        pkg,
        module,
        "char_classify",
        "pkg.char_classify",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let char_ty = TypeRef::from_closed(TermId::CHAR);
    let i32_ty = TypeRef::from_closed(TermId::I32);

    let build_unit = |flags: MatchPlanFlags| -> IirUnit {
        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            span(0, 64),
        );
        let p_c = b.push_param(char_ty, OptSymId::NONE, false);
        let scrut = b.emit_local(p_c, char_ty, span(1, 2));

        let pat_a = b.pat_lit_inline(PatInlineLit::Char('a'), span(3, 4));
        let pat_b = b.pat_lit_inline(PatInlineLit::Char('b'), span(5, 6));
        let pat_ab = b.pat_or(&[pat_a, pat_b], span(3, 6));
        let pat_digit = b.pat_lit_inline(PatInlineLit::Char('0'), span(7, 8));
        let pat_wild = b.pat_wild(span(9, 10));

        let body0 = b.emit_lit_i64(10, i32_ty, span(11, 13));
        let body1 = b.emit_lit_i64(20, i32_ty, span(14, 16));
        let body2 = b.emit_lit_i64(30, i32_ty, span(17, 19));

        // Build a 4-node CompactMatchPlan:
        // node 0: Leaf(arm=0)
        // node 1: Leaf(arm=1)
        // node 2: Leaf(arm=2)
        // node 3 (root): Switch::Char { 'a' -> 0, 'b' -> 0, '0'..='9' -> 1, default -> 2 }
        let mut dag_extra: Vec<u32> = Vec::new();
        // Place at extra[0]: empty place (step_count = 0)
        let place_extra = ExtraIdx(dag_extra.len() as u32);
        dag_extra.push(0);
        // Char cases at extra[1]: count = 3, then (lo, hi, target) triples
        let cases_extra = ExtraIdx(dag_extra.len() as u32);
        dag_extra.push(3);
        dag_extra.extend_from_slice(&['a' as u32, 'a' as u32, 0]);
        dag_extra.extend_from_slice(&['b' as u32, 'b' as u32, 0]);
        dag_extra.extend_from_slice(&['0' as u32, '9' as u32, 1]);

        let plan = CompactMatchPlan {
            scrutinee_ty: char_ty,
            flags,
            dag_root: 3,
            dag_nodes: vec![
                CompactDagNode::leaf(0, ExtraIdx::NONE, 0),
                CompactDagNode::leaf(1, ExtraIdx::NONE, 0),
                CompactDagNode::leaf(2, ExtraIdx::NONE, 0),
                CompactDagNode::switch(switch_tag::CHAR, place_extra, cases_extra, 2),
            ],
            dag_extra,
            unreachable_arms: Vec::new(),
            list_views: Vec::new(),
            case_views: Vec::new(),
            view_calls: Vec::new(),
        };
        assert_eq!(plan.dag_nodes[3].tag, dag_tag::SWITCH);
        let plan_idx = b.push_match_plan(plan);

        let arms = [
            MatchArmRef {
                pattern: pat_ab,
                guard: ExprId::NONE,
                body: body0,
            },
            MatchArmRef {
                pattern: pat_digit,
                guard: ExprId::NONE,
                body: body1,
            },
            MatchArmRef {
                pattern: pat_wild,
                guard: ExprId::NONE,
                body: body2,
            },
        ];
        let root = b.emit_match(scrut, plan_idx, &arms, i32_ty, span(0, 64));
        let body = b.finish(root);
        let key = MonoKey::monomorphic(decl);
        let summary = publish_pure_summary(&fcu);
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        lower_mono_unit(&mut pt, key, body.as_ref(), &summary).expect("lower match unit")
    };

    // 1. With STRUCTURAL_EXACT: emits genuine LLVM `Switch` for point cases `'a'`/`'b'` and
    //    shared arm body blocks (`dag_arm0`, `dag_arm1`, `dag_arm2`), zero `arm_test` fallback.
    let unit_exact = build_unit(
        MatchPlanFlags::EXHAUSTIVE | MatchPlanFlags::EXACT | MatchPlanFlags::STRUCTURAL_EXACT,
    );
    let mut sink = RecordingLlvmSink::new();
    let mut emitter = IirToLlvmEmitter::new(&fcu, &mut sink);
    emitter
        .emit_unit(&unit_exact, "x86_64-unknown-linux-gnu")
        .expect("emit exact DAG unit");
    let fn_rec = sink.find_fn(&unit_exact.symbol).expect("emitted exact fn");
    let switch_ops: Vec<_> = fn_rec
        .blocks
        .iter()
        .flat_map(|b| b.2.iter())
        .filter(|op| matches!(op, RecordedOp::Switch { .. }))
        .collect();
    assert_eq!(
        switch_ops.len(),
        1,
        "expected exactly 1 LLVM Switch op for char point cases, got {switch_ops:?}"
    );
    if let RecordedOp::Switch { cases, .. } = switch_ops[0] {
        assert_eq!(cases.len(), 2, "expected 2 switch cases ('a' and 'b')");
        assert_eq!(
            cases[0].1, cases[1].1,
            "'a' and 'b' must branch to the same Leaf(0) DAG node block"
        );
    }
    let arm0_blocks = fn_rec
        .blocks
        .iter()
        .filter(|b| b.1.starts_with("dag_arm0"))
        .count();
    assert_eq!(
        arm0_blocks, 1,
        "shared or-pattern arm body must be emitted exactly once"
    );
    assert!(
        fn_rec.blocks.iter().all(|b| !b.1.starts_with("arm_test")),
        "exact DAG must not fall back to sequential arm_test blocks"
    );

    // 2. Without STRUCTURAL_EXACT: cleanly falls back to sequential `emit_pattern_match`.
    let unit_approx = build_unit(MatchPlanFlags::EXHAUSTIVE | MatchPlanFlags::EXACT);
    let mut sink_fb = RecordingLlvmSink::new();
    let mut emitter_fb = IirToLlvmEmitter::new(&fcu, &mut sink_fb);
    emitter_fb
        .emit_unit(&unit_approx, "x86_64-unknown-linux-gnu")
        .expect("emit fallback unit");
    let fn_fb = sink_fb
        .find_fn(&unit_approx.symbol)
        .expect("emitted fallback fn");
    assert!(
        fn_fb
            .blocks
            .iter()
            .flat_map(|b| b.2.iter())
            .all(|op| !matches!(op, RecordedOp::Switch { .. })),
        "non-STRUCTURAL_EXACT plan must fall back without emitting DAG Switch"
    );
    assert!(
        fn_fb.blocks.iter().any(|b| b.1.starts_with("arm_test")),
        "fallback must use sequential arm_test blocks"
    );
}

#[test]
fn layer2_trap_guard_suppresses_purity_attrs_on_unsummarized_and_indirect_calls() {
    use semantic_pool::{ParamSpec, Sort, TermKey};

    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let sp = span(0, 40);

    let publish_optimistic_pure_summary = || {
        let sid = fcu.summaries.publish(&SummaryInput {
            flags: VerifyFlags::EMPTY
                .with(VerifyFlags::TERMINATES)
                .with(VerifyFlags::NO_TRAP_OR_UNWIND)
                .with(VerifyFlags::NO_FREE)
                .with(VerifyFlags::NO_SYNC)
                .with(VerifyFlags::AFFINE_ONCE_VERIFIED),
            safety_level: SafetyLevel::Verified,
            purity_tier: PurityTier::P5,
            memory_effect: MemoryEffect::None,
            boundary: ContractBoundary::Public,
            ..SummaryInput::default()
        });
        (sid, *fcu.summaries.get(sid).unwrap())
    };
    let (pure_sid, pure_summary) = publish_optimistic_pure_summary();

    // Helper: emit `unit` and return recorded fn attrs.
    let emit_and_get_attrs = |unit: &IirUnit| -> Vec<LlvmFnAttr> {
        let mut sink = RecordingLlvmSink::new();
        IirToLlvmEmitter::new(&fcu, &mut sink)
            .emit_unit(unit, "x86_64-unknown-linux-gnu")
            .expect("emit unit");
        sink.find_fn(&unit.symbol)
            .expect("recorded fn")
            .fn_attrs
            .clone()
    };

    // 1. Direct call to an UNSUMMARIZED external/FFI callee must suppress `willreturn`,
    //    `nofree`, `nosync`, and `memory(...)` even if upstream summary is optimistically pure.
    let ext_callee = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "ext_unknown_c_fn",
        "app.ext_unknown_c_fn",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let caller_ext = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "caller_ext",
        "app.caller_ext",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let mut b1 = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        caller_ext,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        sp,
    );
    let px1 = b1.push_param(TypeRef::from_closed(TermId::U64), OptSymId::NONE, false);
    let lx1 = b1.emit_local(px1, TypeRef::from_closed(TermId::U64), sp);
    let fref1 = b1.emit_function(ext_callee, TypeRef::from_closed(TermId::U64), sp);
    let call1 = b1.emit_call_simple(fref1, &[lx1], TypeRef::from_closed(TermId::U64), sp);
    let mut pt = fcu.per_thread(tid);
    let u1 = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(caller_ext),
        b1.finish(call1).as_ref(),
        &pure_summary,
    )
    .expect("lower caller_ext");
    let attrs1 = emit_and_get_attrs(&u1);
    assert!(
        !attrs1.contains(&LlvmFnAttr::WillReturn),
        "unsummarized CallDirect must NOT emit willreturn: {attrs1:?}"
    );
    assert!(
        !attrs1.contains(&LlvmFnAttr::NoFree),
        "unsummarized CallDirect must NOT emit nofree: {attrs1:?}"
    );
    assert!(
        !attrs1.contains(&LlvmFnAttr::NoSync),
        "unsummarized CallDirect must NOT emit nosync: {attrs1:?}"
    );
    assert!(
        !attrs1.iter().any(|a| matches!(a, LlvmFnAttr::Memory(_))),
        "unsummarized CallDirect must NOT emit memory(...): {attrs1:?}"
    );

    // 2. Direct call to a CERTIFIED pure terminating callee WITH summary RETAINS `willreturn`
    //    and `memory(none)`.
    let pure_callee = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "certified_pure_callee",
        "app.certified_pure_callee",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    fcu.decls.verify_summaries.publish(pure_callee.0, pure_sid);
    let caller_pure = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "caller_pure",
        "app.caller_pure",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let mut b2 = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        caller_pure,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        sp,
    );
    let px2 = b2.push_param(TypeRef::from_closed(TermId::U64), OptSymId::NONE, false);
    let lx2 = b2.emit_local(px2, TypeRef::from_closed(TermId::U64), sp);
    let fref2 = b2.emit_function(pure_callee, TypeRef::from_closed(TermId::U64), sp);
    let call2 = b2.emit_call_simple(fref2, &[lx2], TypeRef::from_closed(TermId::U64), sp);
    let u2 = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(caller_pure),
        b2.finish(call2).as_ref(),
        &pure_summary,
    )
    .expect("lower caller_pure");
    let attrs2 = emit_and_get_attrs(&u2);
    assert!(
        attrs2.contains(&LlvmFnAttr::WillReturn),
        "certified pure CallDirect must retain willreturn: {attrs2:?}"
    );
    assert!(
        attrs2.contains(&LlvmFnAttr::Memory(LlvmMemoryAttr::None)),
        "certified pure CallDirect must retain memory(none): {attrs2:?}"
    );

    // 3. `CallIndirect` through a function pointer must suppress `willreturn`, `nofree`,
    //    `nosync`, and `memory(...)`.
    let fn_ptr_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: TermId::U64,
                sort: Sort::Runtime,
            }],
            result: TermId::U64,
        },
    );
    let caller_ind = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "caller_indirect",
        "app.caller_indirect",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let mut b3 = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        caller_ind,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        sp,
    );
    let pf = b3.push_param(TypeRef::from_closed(fn_ptr_ty), OptSymId::NONE, false);
    let px3 = b3.push_param(TypeRef::from_closed(TermId::U64), OptSymId::NONE, false);
    let lf = b3.emit_local(pf, TypeRef::from_closed(fn_ptr_ty), sp);
    let lx3 = b3.emit_local(px3, TypeRef::from_closed(TermId::U64), sp);
    let call3 = b3.emit_call_simple(lf, &[lx3], TypeRef::from_closed(TermId::U64), sp);
    let u3 = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(caller_ind),
        b3.finish(call3).as_ref(),
        &pure_summary,
    )
    .expect("lower caller_indirect");
    let attrs3 = emit_and_get_attrs(&u3);
    assert!(
        !attrs3.contains(&LlvmFnAttr::WillReturn),
        "CallIndirect must NOT emit willreturn: {attrs3:?}"
    );
    assert!(
        !attrs3.contains(&LlvmFnAttr::NoFree),
        "CallIndirect must NOT emit nofree: {attrs3:?}"
    );
    assert!(
        !attrs3.contains(&LlvmFnAttr::NoSync),
        "CallIndirect must NOT emit nosync: {attrs3:?}"
    );
    assert!(
        !attrs3.iter().any(|a| matches!(a, LlvmFnAttr::Memory(_))),
        "CallIndirect must NOT emit memory(...): {attrs3:?}"
    );
}

#[test]
fn c_abi_llvm_emit_dispatches_sysv_aapcs64_and_win64_signatures() {
    use fcu::{NominalHeaderData, OptTermId};
    use fcu_iir::{CallConv, LlvmTypeDesc, LlvmTypeParamAttr};
    use semantic_pool::{PackedMode, TermKey};

    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let sp = span(0, 40);

    // Define `^attrs.abi(.c) struct Hfa4 { a: f64, b: f64, c: f64, d: f64 }` (32 bytes).
    let hfa_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        module: ModuleId(0),
        file: FileId(0),
        name: fcu.pool.intern_sym(tid, "Hfa4"),
        kind: DeclKind::Struct,
        boundary: ContractBoundary::Public,
        hir_item: 0,
        flags: DeclFlags::C_ABI | DeclFlags::IS_PUBLIC,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::from_u128(0xAB10_0001),
    });
    let fa = fcu.pool.intern_sym(tid, "a");
    let fb = fcu.pool.intern_sym(tid, "b");
    let fc = fcu.pool.intern_sym(tid, "c");
    let fd = fcu.pool.intern_sym(tid, "d");
    let fields = fcu.pool.alloc_extra(
        tid,
        &[
            fa.0,
            TermId::F64.0,
            fb.0,
            TermId::F64.0,
            fc.0,
            TermId::F64.0,
            fd.0,
            TermId::F64.0,
        ],
    );
    fcu.decls.nominals.publish(
        hfa_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: PackedMode::None as u8,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: OptTermId::NONE,
        },
    );
    let hfa_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: hfa_decl,
            args: &[],
        },
    );

    let fn_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        module: ModuleId(0),
        file: FileId(0),
        name: fcu.pool.intern_sym(tid, "id_hfa4"),
        kind: DeclKind::Function,
        boundary: ContractBoundary::Public,
        hir_item: 0,
        flags: DeclFlags::C_ABI | DeclFlags::IS_PUBLIC,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::from_u128(0xAB10_0002),
    });
    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        fn_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        sp,
    );
    let p0 = b.push_param(TypeRef::from_closed(hfa_ty), OptSymId::NONE, false);
    let r = b.emit_local(p0, TypeRef::from_closed(hfa_ty), sp);
    let sum_id = fcu.summaries.publish(&SummaryInput {
        flags: VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED),
        safety_level: SafetyLevel::Safe,
        purity_tier: PurityTier::P3,
        memory_effect: MemoryEffect::None,
        boundary: ContractBoundary::Public,
        ..SummaryInput::default()
    });
    let summary = *fcu.summaries.get(sum_id).unwrap();
    let mut pt = fcu.per_thread(tid);
    let mut unit = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(fn_decl),
        b.finish(r).as_ref(),
        &summary,
    )
    .expect("lower id_hfa4");
    unit.link_attrs.abi = CallConv::C;

    // 1. x86_64-unknown-linux-gnu (SysV AMD64): 32B struct -> `sret` + `byval`.
    let mut sink_sysv = RecordingLlvmSink::new();
    IirToLlvmEmitter::new(&fcu, &mut sink_sysv)
        .emit_unit(&unit, "x86_64-unknown-linux-gnu")
        .expect("emit SysV");
    let rec_sysv = sink_sysv.find_fn(&unit.symbol).expect("sysv fn");
    assert_eq!(
        sink_sysv.types[rec_sysv.ret_ty.0 as usize],
        LlvmTypeDesc::Void
    );
    assert_eq!(rec_sysv.param_tys.len(), 2);
    assert!(
        rec_sysv
            .param_type_attrs
            .iter()
            .any(|&(idx, a, _)| idx == 0 && a == LlvmTypeParamAttr::SRet),
        "SysV >16B return must use sret: {:?}",
        rec_sysv.param_type_attrs
    );
    assert!(
        rec_sysv
            .param_type_attrs
            .iter()
            .any(|&(idx, a, _)| idx == 1 && a == LlvmTypeParamAttr::ByVal),
        "SysV >16B param must use byval: {:?}",
        rec_sysv.param_type_attrs
    );

    // 2. aarch64-unknown-linux-gnu (AAPCS64): 4x f64 HFA -> `[4 x double]` direct register ABI!
    let mut sink_arm = RecordingLlvmSink::new();
    IirToLlvmEmitter::new(&fcu, &mut sink_arm)
        .emit_unit(&unit, "aarch64-unknown-linux-gnu")
        .expect("emit AAPCS64");
    let rec_arm = sink_arm.find_fn(&unit.symbol).expect("aapcs64 fn");
    let expected_arr = LlvmTypeDesc::Array {
        elem: sink_arm
            .types
            .iter()
            .position(|t| *t == LlvmTypeDesc::Float64)
            .map(|i| fcu_iir::LlvmTypeId(i as u32))
            .expect("f64 defined"),
        len: 4,
    };
    assert_eq!(
        sink_arm.types[rec_arm.ret_ty.0 as usize], expected_arr,
        "AAPCS64 4x f64 HFA must return [4 x double]"
    );
    assert_eq!(rec_arm.param_tys.len(), 1);
    assert_eq!(
        sink_arm.types[rec_arm.param_tys[0].0 as usize], expected_arr,
        "AAPCS64 4x f64 HFA param must be [4 x double]"
    );
    assert!(
        rec_arm.param_type_attrs.is_empty(),
        "AAPCS64 HFA must NOT use sret or byval: {:?}",
        rec_arm.param_type_attrs
    );

    // 3. x86_64-pc-windows-msvc (Win64): >8B struct -> `sret` + hidden pointer (NO `byval`!).
    let mut sink_win = RecordingLlvmSink::new();
    IirToLlvmEmitter::new(&fcu, &mut sink_win)
        .emit_unit(&unit, "x86_64-pc-windows-msvc")
        .expect("emit Win64");
    let rec_win = sink_win.find_fn(&unit.symbol).expect("win64 fn");
    assert_eq!(
        sink_win.types[rec_win.ret_ty.0 as usize],
        LlvmTypeDesc::Void
    );
    assert_eq!(rec_win.param_tys.len(), 2);
    assert!(
        rec_win
            .param_type_attrs
            .iter()
            .any(|&(idx, a, _)| idx == 0 && a == LlvmTypeParamAttr::SRet),
        "Win64 >8B return must use sret"
    );
    assert!(
        !rec_win
            .param_type_attrs
            .iter()
            .any(|&(_, a, _)| a == LlvmTypeParamAttr::ByVal),
        "Win64 hidden-pointer param must NOT attach byval: {:?}",
        rec_win.param_type_attrs
    );
}

#[test]
fn user_named_tuple_array_list_simd_never_misrouted_as_builtin_nf() {
    use fcu::{PackageEntry, PackageFlags, Sort};
    use fcu_iir::{PhysicalLlvmType, lower_term_to_physical_type};
    use semantic_pool::TermKey;

    let mut fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;

    let builtin_mod = fcu.modules.add_module(
        PackageId(0),
        None,
        true,
        fcu.pool.intern_sym(tid, "builtin"),
    );
    let builtin_pkg = fcu.packages.push_package(PackageEntry {
        id: PackageId(0),
        name: fcu.pool.intern_sym(tid, "builtin"),
        semantic_id: 1,
        flags: PackageFlags::BUILTIN_IMPL_EXEMPT,
        merkle_key: [1; 32],
        root_module: builtin_mod,
        tests: Box::new([]),
        mounted_flimg: None,
    });
    let std_mod = fcu
        .modules
        .add_module(PackageId(1), None, true, fcu.pool.intern_sym(tid, "std"));
    let std_pkg = fcu.packages.push_package(PackageEntry {
        id: PackageId(1),
        name: fcu.pool.intern_sym(tid, "std"),
        semantic_id: 2,
        flags: PackageFlags::BUILTIN_IMPL_EXEMPT,
        merkle_key: [2; 32],
        root_module: std_mod,
        tests: Box::new([]),
        mounted_flimg: None,
    });
    let app_mod = fcu
        .modules
        .add_module(PackageId(2), None, true, fcu.pool.intern_sym(tid, "app"));
    let app_pkg = fcu.packages.push_package(PackageEntry {
        id: PackageId(2),
        name: fcu.pool.intern_sym(tid, "app"),
        semantic_id: 3,
        flags: PackageFlags::IS_PRIMARY,
        merkle_key: [3; 32],
        root_module: app_mod,
        tests: Box::new([]),
        mounted_flimg: None,
    });
    fcu.protocols
        .builtin_implementation_packages
        .insert(builtin_pkg);
    fcu.protocols
        .builtin_implementation_packages
        .insert(std_pkg);

    let builtin_array = reg_decl(
        &fcu,
        builtin_pkg,
        builtin_mod,
        "Array",
        "builtin.Array",
        DeclKind::NormalFormHead,
        DeclAttrBits::empty(),
    );
    let std_simd_storage = reg_decl(
        &fcu,
        std_pkg,
        std_mod,
        "SimdStorage",
        "std.SimdStorage",
        DeclKind::NormalFormHead,
        DeclAttrBits::empty(),
    );
    let user_tuple = reg_decl(
        &fcu,
        app_pkg,
        app_mod,
        "Tuple",
        "app.Tuple",
        DeclKind::NormalFormHead,
        DeclAttrBits::empty(),
    );
    let user_array = reg_decl(
        &fcu,
        app_pkg,
        app_mod,
        "Array",
        "app.Array",
        DeclKind::NormalFormHead,
        DeclAttrBits::empty(),
    );
    let user_list = reg_decl(
        &fcu,
        app_pkg,
        app_mod,
        "List",
        "app.List",
        DeclKind::NormalFormHead,
        DeclAttrBits::empty(),
    );
    let user_simd_storage = reg_decl(
        &fcu,
        app_pkg,
        app_mod,
        "SimdStorage",
        "app.SimdStorage",
        DeclKind::NormalFormHead,
        DeclAttrBits::empty(),
    );

    // User struct `app.Simd<T> { x: T }` vs real single-field SIMD wrapper `std.Simd<T, N> { raw: SimdStorage<T, N> }`.
    let user_simd_struct = reg_decl(
        &fcu,
        app_pkg,
        app_mod,
        "Simd",
        "app.Simd",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let b0 = fcu.pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let b1 = fcu.pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 1,
            sort: Sort::ComptimeValue,
        },
    );
    let x_sym = fcu.pool.intern_sym(tid, "x");
    let user_simd_fields = fcu.pool.alloc_extra(tid, &[x_sym.0, b0.0]);
    fcu.decls.nominals.publish(
        user_simd_struct.0,
        fcu::NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: user_simd_fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );

    let real_simd_struct = reg_decl(
        &fcu,
        std_pkg,
        std_mod,
        "Simd",
        "std.Simd",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let raw_sym = fcu.pool.intern_sym(tid, "raw");
    let storage_field_ty = fcu.pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: std_simd_storage,
            sort: Sort::Type,
            args: &[b0, b1],
        },
    );
    let real_simd_fields = fcu.pool.alloc_extra(tid, &[raw_sym.0, storage_field_ty.0]);
    fcu.decls.nominals.publish(
        real_simd_struct.0,
        fcu::NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: real_simd_fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );

    // 1. `LayoutWorld::normal_form_role` must NEVER match user-package heads by name.
    {
        use semantic_pool::{LayoutWorld, NormalFormRole};
        let mut world = fcu_iir::FcuLayoutWorld::new(&fcu, tid);
        assert_eq!(world.normal_form_role(user_tuple), None);
        assert_eq!(world.normal_form_role(user_array), None);
        assert_eq!(world.normal_form_role(user_list), None);
        assert_eq!(world.normal_form_role(user_simd_storage), None);
        assert_eq!(
            world.normal_form_role(builtin_array),
            Some(NormalFormRole::Array)
        );
        assert_eq!(
            world.normal_form_role(std_simd_storage),
            Some(NormalFormRole::SimdVector)
        );
    }

    // 2. Physical LLVM lowering must NOT route user `app.Tuple`/`app.Array`/`app.SimdStorage`
    //    as builtin tuple/array/vector layouts.
    let four = fcu.pool.intern_term(tid, &TermKey::ValIntI32(4));
    let u_arr_ty = fcu.pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: user_array,
            sort: Sort::Type,
            args: &[TermId::I32, four],
        },
    );
    let b_arr_ty = fcu.pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: builtin_array,
            sort: Sort::Type,
            args: &[TermId::I32, four],
        },
    );
    let u_simd_nf = fcu.pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: user_simd_storage,
            sort: Sort::Type,
            args: &[TermId::U8, four],
        },
    );
    let b_simd_nf = fcu.pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: std_simd_storage,
            sort: Sort::Type,
            args: &[TermId::U8, four],
        },
    );
    let u_tup_nf = fcu.pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: user_tuple,
            sort: Sort::Type,
            args: &[TermId::I64, TermId::I64],
        },
    );
    assert_eq!(
        lower_term_to_physical_type(&fcu, u_arr_ty),
        PhysicalLlvmType::Struct {
            fields: Vec::new(),
            packed: false,
        }
    );
    assert_eq!(
        lower_term_to_physical_type(&fcu, b_arr_ty),
        PhysicalLlvmType::Array {
            elem: Box::new(PhysicalLlvmType::Int(32)),
            len: 4,
        }
    );
    assert_eq!(
        lower_term_to_physical_type(&fcu, u_simd_nf),
        PhysicalLlvmType::Struct {
            fields: Vec::new(),
            packed: false,
        }
    );
    assert_eq!(
        lower_term_to_physical_type(&fcu, b_simd_nf),
        PhysicalLlvmType::Vector {
            elem: Box::new(PhysicalLlvmType::Int(8)),
            len: 4,
        }
    );
    assert_eq!(
        lower_term_to_physical_type(&fcu, u_tup_nf),
        PhysicalLlvmType::Struct {
            fields: Vec::new(),
            packed: false,
        }
    );

    // 3. Structural `is_unsigned_term`: user `app.Simd<u8>` is NOT unsigned SIMD,
    //    while `std.Simd<u8, 4>` wrapping `std.SimdStorage<u8, 4>` IS unsigned.
    let user_simd_u8 = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: user_simd_struct,
            args: &[TermId::U8],
        },
    );
    let real_simd_u8 = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: real_simd_struct,
            args: &[TermId::U8, four],
        },
    );
    let real_simd_i8 = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: real_simd_struct,
            args: &[TermId::I8, four],
        },
    );
    assert!(!fcu_iir::llvm_emit::is_unsigned_term(&fcu, user_simd_u8));
    assert!(fcu_iir::llvm_emit::is_unsigned_term(&fcu, real_simd_u8));
    assert!(!fcu_iir::llvm_emit::is_unsigned_term(&fcu, real_simd_i8));
}

#[test]
fn contextual_trait_object_physical_layout_matches_bare_and_captures_env() {
    use fcu::{PackageEntry, PackageFlags};
    use fcu_iir::{PhysicalLlvmType, lower_term_to_physical_type};
    use semantic_pool::TermKey;

    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let module = fcu
        .modules
        .add_module(PackageId(0), None, true, fcu.pool.intern_sym(tid, "app"));
    let pkg = fcu.packages.push_package(PackageEntry {
        id: PackageId(0),
        name: fcu.pool.intern_sym(tid, "app"),
        semantic_id: 1,
        flags: PackageFlags::IS_PRIMARY,
        merkle_key: [0; 32],
        root_module: module,
        tests: Box::new([]),
        mounted_flimg: None,
    });
    let tr = reg_decl(
        &fcu,
        pkg,
        module,
        "Reading",
        "app.Reading",
        DeclKind::Trait,
        DeclAttrBits::empty(),
    );
    let bare_dyn = fcu.pool.intern_term(
        tid,
        &TermKey::TraitObject {
            interface: tr,
            args: &[],
        },
    );
    let empty_ctx = fcu
        .pool
        .intern_term(tid, &TermKey::ClosureContextValue(&[]));
    let ctx_empty_dyn = fcu.pool.intern_term(
        tid,
        &TermKey::ContextualClosure {
            context: empty_ctx,
            signature: bare_dyn,
        },
    );
    let ptr_i32 = fcu.pool.intern_term(tid, &TermKey::Pointer(TermId::I32));
    let one_ctx = fcu
        .pool
        .intern_term(tid, &TermKey::ClosureContextValue(&[ptr_i32]));
    let ctx_one_dyn = fcu.pool.intern_term(
        tid,
        &TermKey::ContextualClosure {
            context: one_ctx,
            signature: bare_dyn,
        },
    );

    let expected_bare = PhysicalLlvmType::Struct {
        fields: vec![PhysicalLlvmType::Ptr, PhysicalLlvmType::Ptr],
        packed: false,
    };
    let expected_one = PhysicalLlvmType::Struct {
        fields: vec![
            PhysicalLlvmType::Ptr,
            PhysicalLlvmType::Ptr,
            PhysicalLlvmType::Ptr,
        ],
        packed: false,
    };
    assert_eq!(lower_term_to_physical_type(&fcu, bare_dyn), expected_bare);
    assert_eq!(
        lower_term_to_physical_type(&fcu, ctx_empty_dyn),
        expected_bare,
        "empty contextual %c dyn Trait must share exact {{ ptr, ptr }} ABI with bare dyn Trait"
    );
    assert_eq!(
        lower_term_to_physical_type(&fcu, ctx_one_dyn),
        expected_one,
        "contextual %c dyn Trait capturing 1 runtime pointer must lower to {{ ptr, ptr, ptr }}"
    );
}

#[test]
fn issue_0060_and_0061_trait_method_effect_abi_and_vtable_ownership_key() {
    use fcu::{
        DeclAttrBits, DeclFlags, DeclKind, DeclMeta, DeclSigData, ExtraSlice, Fcu, PackageEntry,
        PackageFlags, PackageId, SafetyLevel, ThreadId,
    };
    use fcu_iir::{DynVtableKey, MonoWorklist, RuntimeEnvShapeId};
    use semantic_pool::{EffectOpRef, ParamSpec, Sort, TermId, TermKey};

    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let module = fcu
        .modules
        .add_module(PackageId(0), None, true, fcu.pool.intern_sym(tid, "app"));
    let pkg = fcu.packages.push_package(PackageEntry {
        id: PackageId(0),
        name: fcu.pool.intern_sym(tid, "app"),
        semantic_id: 1,
        flags: PackageFlags::IS_PRIMARY,
        merkle_key: [0; 32],
        root_module: module,
        tests: Box::new([]),
        mounted_flimg: None,
    });

    let alloc_decl_nosig = |name: &str, path: &str, kind: DeclKind, flags: DeclFlags, h: u8| {
        let d = fcu.decls.alloc_static_decl(DeclMeta {
            pkg,
            kind,
            boundary: ContractBoundary::Public,
            file: FileId(0),
            module,
            flags,
            hir_item: 0,
            name: fcu.pool.intern_sym(tid, name),
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128([h; 16]),
        });
        fcu.cold_meta.set_decl_path(d, path.to_string());
        d
    };

    // Direct-passing effect op + capturing effect op.
    let dp_eff = alloc_decl_nosig(
        "get_bias",
        "app.get_bias",
        DeclKind::EffectOp,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_DIRECT_PASSING,
        1,
    );
    let cap_eff = alloc_decl_nosig(
        "add_bias",
        "app.add_bias",
        DeclKind::EffectOp,
        DeclFlags::IS_PUBLIC,
        2,
    );
    let cap_eff_sig = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[
                ParamSpec {
                    ty: TermId::I32,
                    sort: Sort::Runtime,
                },
                ParamSpec {
                    ty: TermId::CONTINUATION,
                    sort: Sort::Runtime,
                },
            ],
            result: TermId::I32,
        },
    );
    fcu.decls.sigs.publish(
        cap_eff.0,
        DeclSigData {
            sig: cap_eff_sig,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::empty(),
        },
    );

    let tr = reg_decl(
        &fcu,
        pkg,
        module,
        "Worker",
        "app.Worker",
        DeclKind::Trait,
        DeclAttrBits::empty(),
    );
    let m_dp = alloc_decl_nosig(
        "work_dp",
        "app.Worker.work_dp",
        DeclKind::Method,
        DeclFlags::IS_PUBLIC,
        3,
    );
    let m_cap = alloc_decl_nosig(
        "work_cap",
        "app.Worker.work_cap",
        DeclKind::Method,
        DeclFlags::IS_PUBLIC,
        4,
    );

    let self_ptr = fcu.pool.intern_term(tid, &TermKey::Pointer(TermId::I32));
    let dp_comp = fcu.pool.intern_term(
        tid,
        &TermKey::Computation {
            effects: &[EffectOpRef {
                decl: dp_eff,
                args: &[],
            }],
            result: TermId::I32,
        },
    );
    let cap_comp = fcu.pool.intern_term(
        tid,
        &TermKey::Computation {
            effects: &[EffectOpRef {
                decl: cap_eff,
                args: &[],
            }],
            result: TermId::I32,
        },
    );
    let params = [
        ParamSpec {
            ty: self_ptr,
            sort: Sort::Runtime,
        },
        ParamSpec {
            ty: TermId::I32,
            sort: Sort::Runtime,
        },
    ];
    let dp_fn_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &params,
            result: dp_comp,
        },
    );
    let cap_fn_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &params,
            result: cap_comp,
        },
    );
    fcu.decls.sigs.publish(
        m_dp.0,
        DeclSigData {
            sig: dp_fn_ty,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::empty(),
        },
    );
    fcu.decls.sigs.publish(
        m_cap.0,
        DeclSigData {
            sig: cap_fn_ty,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::empty(),
        },
    );

    let (dp_slots, dp_ctx) = fcu_iir::unit::trait_method_effect_abi(&fcu, m_dp, &[]);
    assert_eq!(
        dp_slots.len(),
        1,
        "direct_passing trait method must require 1 evidence slot"
    );
    assert_eq!(dp_slots[0].op_decl, dp_eff);
    assert!(
        !dp_ctx,
        "direct_passing trait method must not take exec_ctx"
    );

    // A continuation payload alone does not authorize capture. Elaboration
    // publishes the declared catch slot separately from the signature.
    let (plain_slots, plain_ctx) = fcu_iir::unit::trait_method_effect_abi(&fcu, m_cap, &[]);
    assert_eq!(plain_slots.len(), 1);
    assert_eq!(plain_slots[0].op_decl, cap_eff);
    assert!(!plain_ctx);
    fcu.decls.effect_catch_slots.publish(cap_eff.0, 1);
    let (cap_slots, cap_ctx) = fcu_iir::unit::trait_method_effect_abi(&fcu, m_cap, &[]);
    assert!(
        cap_slots.is_empty(),
        "capturing trait method resolves evidence via exec_ctx"
    );
    assert!(cap_ctx, "capturing trait method must require exec_ctx");

    // Verify `DynVtableKey` distinguishes borrowed (`owns_payload: false`) vs owned (`owns_payload: true`).
    let mut wl = MonoWorklist::new();
    let borrowed = DynVtableKey {
        interface: tr,
        interface_args: ExtraSlice::EMPTY,
        subject_ty: TermId::I32,
        env_shape: RuntimeEnvShapeId::EMPTY,
        owns_payload: false,
    };
    let owned = DynVtableKey {
        owns_payload: true,
        ..borrowed
    };
    assert!(wl.record_vtable(&fcu.pool, borrowed));
    assert!(
        wl.record_vtable(&fcu.pool, owned),
        "owned and borrowed vtables for same (interface, subject) must stay distinct"
    );
    assert!(!wl.record_vtable(&fcu.pool, owned));
    assert_eq!(wl.vtables().len(), 2);
}

#[test]
fn issue_0072_generic_struct_contextual_closure_context_subst() {
    use fcu_iir::{PhysicalLlvmType, lower_term_to_physical_type};
    use semantic_pool::{Sort, TermKey};

    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let pkg = PackageId(0);
    let module = ModuleId(0);

    // `struct Holder<c> { f: %c fn() -> i32 }`
    let holder_decl = reg_decl(
        &fcu,
        pkg,
        module,
        "Holder",
        "app.Holder",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let bound_c = fcu.pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let fn_sig = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[],
            result: TermId::I32,
        },
    );
    let ctx_closure = fcu.pool.intern_term(
        tid,
        &TermKey::ContextualClosure {
            context: bound_c,
            signature: fn_sig,
        },
    );

    let s_c = fcu.pool.intern_sym(tid, "c");
    let s_f = fcu.pool.intern_sym(tid, "f");
    let tp = fcu.pool.alloc_extra(tid, &[s_c.0, TermId::TYPE.0]);
    let fields = fcu.pool.alloc_extra(tid, &[s_f.0, ctx_closure.0]);
    fcu.decls.nominals.publish(
        holder_decl.0,
        fcu::NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: tp,
            fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );

    // Instantiate `Holder<ClosureContextValue([i32, i64])>`
    let cap_ctx = fcu.pool.intern_term(
        tid,
        &TermKey::ClosureContextValue(&[TermId::I32, TermId::I64]),
    );
    let holder_inst = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: holder_decl,
            args: &[cap_ctx],
        },
    );

    let lowered = lower_term_to_physical_type(&fcu, holder_inst);
    match lowered {
        PhysicalLlvmType::Struct {
            fields: outer_fields,
            packed: _,
        } => {
            assert_eq!(outer_fields.len(), 1, "Holder must have 1 field `f`");
            match &outer_fields[0] {
                PhysicalLlvmType::Struct {
                    fields: closure_fields,
                    packed: _,
                } => {
                    assert_eq!(
                        closure_fields,
                        &vec![
                            PhysicalLlvmType::FnPtr,
                            PhysicalLlvmType::Int(32),
                            PhysicalLlvmType::Int(64),
                        ],
                        "substituted `%c fn() -> i32` must include fn_ptr + captured env"
                    );
                }
                other => panic!("expected closure struct with captured env, got {other:?}"),
            }
        }
        other => panic!("expected Holder struct, got {other:?}"),
    }
}

#[test]
fn concrete_call_cycles_cancel_optimistic_termination_across_cgus() {
    let fcu = Fcu::new(1);
    let optimistic = fcu.summaries.publish(&SummaryInput {
        flags: VerifyFlags::EMPTY
            .with(VerifyFlags::IS_PURE)
            .with(VerifyFlags::TERMINATES)
            .with(VerifyFlags::NO_TRAP_OR_UNWIND),
        purity_tier: PurityTier::P5,
        memory_effect: MemoryEffect::None,
        ..SummaryInput::default()
    });
    let decls = [
        "left",
        "right",
        "caller",
        "recursive",
        "leaf",
        "independent",
    ]
    .map(|name| {
        let module = if name == "right" {
            ModuleId(1)
        } else {
            ModuleId(0)
        };
        let decl = reg_decl(
            &fcu,
            PackageId(0),
            module,
            name,
            &format!("app.{name}"),
            DeclKind::Function,
            DeclAttrBits::empty(),
        );
        fcu.decls.verify_summaries.publish(decl.0, optimistic);
        decl
    });
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let units: Vec<_> = [Some(1), Some(0), Some(1), Some(3), None, Some(4)]
        .into_iter()
        .enumerate()
        .map(|(i, target)| {
            let body = make_add_const_body(decls[i], 1, target.map(|j| decls[j]));
            lower_mono_unit(
                &mut pt,
                MonoKey::monomorphic(decls[i]),
                body.as_ref(),
                fcu.summaries.get(optimistic).unwrap(),
            )
            .unwrap()
        })
        .collect();
    let cfg = CguPlannerConfig::default();
    let plan = plan_cgus(&fcu, &units, &cfg);
    for cgu in &plan.cgus {
        let mut sink = RecordingLlvmSink::new();
        IirToLlvmEmitter::new(&fcu, &mut sink)
            .emit_cgu(cgu, &units, &cfg.target.triple)
            .expect("emit cgu");
        for &idx in &cgu.unit_indices {
            let attrs = &sink.find_fn(&units[idx].symbol).unwrap().fn_attrs;
            assert_eq!(
                attrs.contains(&LlvmFnAttr::WillReturn),
                idx >= 4,
                "unit {idx}: {attrs:?}"
            );
            if idx < 4 {
                assert!(!attrs.contains(&LlvmFnAttr::Memory(LlvmMemoryAttr::None)));
            }
        }
    }

    let mut sink = RecordingLlvmSink::new();
    IirToLlvmEmitter::new(&fcu, &mut sink)
        .emit_unit(&units[3], &cfg.target.triple)
        .expect("emit standalone self-call");
    assert!(
        !sink
            .find_fn(&units[3].symbol)
            .unwrap()
            .fn_attrs
            .contains(&LlvmFnAttr::WillReturn)
    );

    let mut reconciled = units.clone();
    assert!(fcu_iir::reconcile_concrete_termination(&fcu, &mut reconciled).is_empty());
    for (idx, unit) in reconciled.iter().enumerate() {
        assert_eq!(unit.behavior.terminates(), idx >= 4);
        assert_eq!(
            unit.abi_signature_hash == units[idx].abi_signature_hash,
            idx >= 4
        );
        assert_eq!(unit.content_hash == units[idx].content_hash, idx >= 4);
    }
}

#[test]
fn deferred_inline_for_requires_a_specialized_body_before_lowering() {
    let fcu = Fcu::new(1);
    let decl = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "count",
        "app.count",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let summary = publish_pure_summary(&fcu);
    let key = MonoKey::monomorphic(decl);
    let mut body = make_add_const_body(decl, 4, None);
    lower_mono_unit(&mut pt, key, body.as_ref(), &summary).expect("expanded body");
    body.header.flags |= body_ir::BodyFlags::DEFERRED_INLINE_FOR;
    assert!(lower_mono_unit(&mut pt, key, body.as_ref(), &summary).is_err());
    assert!(
        fcu.diags
            .sorted_diagnostics()
            .iter()
            .any(|d| { d.code == Some(8200) && d.message.contains("inline for") })
    );
}

#[test]
fn o1_inline_import_is_optimizer_only_and_tracks_callee_body() {
    let fcu = Fcu::new(1);
    let callee = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "helper",
        "lib.helper",
        DeclKind::Function,
        DeclAttrBits::INLINE_ALWAYS,
    );
    let caller = reg_decl(
        &fcu,
        PackageId(1),
        ModuleId(1),
        "entry",
        "app.entry",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let summary = publish_pure_summary(&fcu);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut lower = |id, n, target| {
        lower_mono_unit(
            &mut pt,
            MonoKey::monomorphic(id),
            make_add_const_body(id, n, target).as_ref(),
            &summary,
        )
        .unwrap()
    };
    let mut units = [lower(callee, 3, None), lower(caller, 4, Some(callee))];
    let cfg = CguPlannerConfig {
        opt_level: fcu_iir::cgu::OptimizationLevel::O1,
        ..Default::default()
    };
    let plan = plan_cgus(&fcu, &units, &cfg);
    let caller_cgu = &plan.cgus[1];
    assert_eq!(caller_cgu.unit_indices, [1]);
    assert_eq!(caller_cgu.inline_imports, [0]);
    assert_eq!(caller_cgu.defined_symbols.len(), 1);
    let mut sink = RecordingLlvmSink::new();
    IirToLlvmEmitter::new(&fcu, &mut sink)
        .emit_cgu(caller_cgu, &units, &cfg.target.triple)
        .unwrap();
    let imported: Vec<_> = sink
        .functions
        .iter()
        .filter(|f| f.available_externally)
        .collect();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].symbol, units[0].symbol);
    assert!(!imported[0].blocks.is_empty());
    assert_eq!(
        plan_cgus(&fcu, &[units[1].clone(), units[0].clone()], &cfg).plan_hash,
        plan.plan_hash
    );
    units[0] = lower(callee, 5, None);
    assert_ne!(
        plan_cgus(&fcu, &units, &cfg).cgus[1].cache_key,
        caller_cgu.cache_key
    );
    assert!(
        plan_cgus(&fcu, &units, &Default::default()).cgus[1]
            .inline_imports
            .is_empty()
    );
    units[0].link_attrs.is_weak = true;
    assert!(
        plan_cgus(&fcu, &units, &cfg).cgus[1]
            .inline_imports
            .is_empty()
    );
}

#[test]
fn enum_variant_index_lowers_to_structured_iir_op_and_maps_discrete_tags_to_ordinals() {
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;

    // Register `^attrs.layout.discrete_tag enum Rank { point = 1, segment = 2, triangle = 3, tetrahedron = 4 }`.
    let rank_decl = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "Rank",
        "app.Rank",
        DeclKind::Enum,
        DeclAttrBits::empty(),
    );
    let v_syms = [
        fcu.pool.intern_sym(tid, "point"),
        fcu.pool.intern_sym(tid, "segment"),
        fcu.pool.intern_sym(tid, "triangle"),
        fcu.pool.intern_sym(tid, "tetrahedron"),
    ];
    let mut v_words = Vec::new();
    for s in v_syms {
        v_words.push(s.0);
        v_words.push(0); // 0 fields per unit variant
    }
    let variants = fcu.pool.alloc_extra(tid, &v_words);
    fcu.decls.nominals.publish(
        rank_decl.0,
        fcu::NominalHeaderData {
            kind: DeclKind::Enum,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: ExtraSlice::EMPTY,
            variants,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );
    fcu.pattern_enums.write().insert(
        rank_decl,
        fcu::PatternEnumLayout {
            bit_width: 8,
            is_dst: false,
            variants: (1u128..=4u128)
                .map(|raw| fcu::PatternEnumVariantSpec {
                    bit_width: 8,
                    fixed_mask: 0xFF,
                    fixed_value: raw,
                    ranges: vec![(raw, raw)],
                    fields: Vec::new(),
                })
                .collect(),
        },
    );

    let rank_ty = fcu.pool.intern_term(
        tid,
        &semantic_pool::TermKey::Nominal {
            decl: rank_decl,
            args: &[],
        },
    );
    let ptr_rank_ty = fcu
        .pool
        .intern_term(tid, &semantic_pool::TermKey::Pointer(rank_ty));

    let fn_decl = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "rank_index",
        "app.rank_index",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        fn_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 40),
    );
    let p0 = b.push_param(TypeRef::from_closed(ptr_rank_ty), OptSymId::NONE, false);
    let ptr_e = b.emit_local(p0, TypeRef::from_closed(ptr_rank_ty), span(1, 4));
    let evi_sym = fcu.pool.intern_sym(tid, "enum_variant_index");
    let evi = b.emit_intrinsic(
        DeclId(0x4249_4C54),
        evi_sym.0,
        None,
        &[ptr_e],
        TypeRef::from_closed(TermId::USIZE),
        span(5, 30),
    );
    let body = b.finish(evi);

    let summary = publish_pure_summary(&fcu);
    let mut pt = fcu.per_thread(tid);
    let unit = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(fn_decl),
        body.as_ref(),
        &summary,
    )
    .expect("enum_variant_index must lower to structured IirOp::EnumVariantIndex");

    assert!(
        unit.ops.contains(&fcu_iir::IirOp::EnumVariantIndex.raw()),
        "expected structured IirOp::EnumVariantIndex in lowered IIR"
    );
    assert!(
        !unit.ops.contains(&fcu_iir::IirOp::Intrinsic.raw()),
        "enum_variant_index must not remain as a string-dispatched IirOp::Intrinsic"
    );

    let mut sink = RecordingLlvmSink::new();
    IirToLlvmEmitter::new(&fcu, &mut sink)
        .emit_unit(&unit, "x86_64-unknown-linux-gnu")
        .expect("IirOp::EnumVariantIndex must emit cleanly");
    let func = sink
        .functions
        .iter()
        .find(|f| f.symbol == unit.symbol)
        .expect("emitted function present");
    let ops: Vec<&fcu_iir::RecordedOp> = func.blocks.iter().flat_map(|bb| bb.2.iter()).collect();
    assert!(
        !ops.iter()
            .any(|op| matches!(op, fcu_iir::RecordedOp::Intrinsic { .. })),
        "structured IirOp::EnumVariantIndex must emit direct LLVM load/cmp/select with zero intrinsic fallback"
    );
    let eq_count = ops
        .iter()
        .filter(|op| matches!(op, fcu_iir::RecordedOp::IntBinop(IntegerOp::Equal, _, _)))
        .count();
    assert_eq!(
        eq_count, 4,
        "4 discrete variants (1..=4) must emit 4 equality comparisons mapping raw tags to 0-based ordinals 0..=3"
    );
}

#[test]
fn cgu_disk_cache_concurrent_same_key_writers_and_readers_never_corrupt_or_evict() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    let tmp_dir = std::env::temp_dir().join(format!(
        "fcu_iir_cgu_cache_concurrent_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let cache = Arc::new(CguDiskCache::new(&tmp_dir));

    let key = fcu_iir::CguCacheKey([0xA5u8; 32]);
    let kind = CguArtifactKind::Flobj;
    let payloads: Arc<Vec<Vec<u8>>> = Arc::new(
        (0u8..8)
            .map(|v| {
                let mut b = vec![v; 2048 + (v as usize) * 137];
                b[0..6].copy_from_slice(b"FLOBJ\0");
                b
            })
            .collect(),
    );

    // Seed initial entry so readers should NEVER observe a miss once populated.
    cache
        .write_atomic(key, kind, &payloads[0])
        .expect("seed write_atomic");

    let stop = Arc::new(AtomicBool::new(false));
    let hits = Arc::new(AtomicUsize::new(0));
    let misses = Arc::new(AtomicUsize::new(0));

    std::thread::scope(|s| {
        for w in 0..4usize {
            let cache = Arc::clone(&cache);
            let payloads = Arc::clone(&payloads);
            s.spawn(move || {
                for iter in 0..80usize {
                    let payload = &payloads[(w + iter) % payloads.len()];
                    let path = cache
                        .write_atomic(key, kind, payload)
                        .expect("concurrent write_atomic");
                    assert_eq!(path.extension().and_then(|e| e.to_str()), Some("flobj"));
                }
            });
        }
        for _ in 0..4usize {
            let cache = Arc::clone(&cache);
            let payloads = Arc::clone(&payloads);
            let stop = Arc::clone(&stop);
            let hits = Arc::clone(&hits);
            let misses = Arc::clone(&misses);
            s.spawn(move || {
                for _ in 0..200usize {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    match cache.lookup_with_bytes(key, kind) {
                        Some((path, bytes)) => {
                            assert!(
                                payloads.iter().any(|p| p == &bytes),
                                "reader observed corrupted/mixed bytes at {}",
                                path.display()
                            );
                            hits.fetch_add(1, Ordering::Relaxed);
                        }
                        None => {
                            misses.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            });
        }
    });
    stop.store(true, Ordering::Relaxed);

    assert!(hits.load(Ordering::Relaxed) > 0);
    assert_eq!(
        misses.load(Ordering::Relaxed),
        0,
        "concurrent same-key writes must NEVER cause split-brain misses or evict live entries"
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn cgu_disk_cache_corrupted_blob_detected_and_recovers_cleanly() {
    let tmp_dir =
        std::env::temp_dir().join(format!("fcu_iir_cgu_cache_corrupt_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let cache = CguDiskCache::new(&tmp_dir);
    let key = fcu_iir::CguCacheKey([0x5Au8; 32]);
    let kind = CguArtifactKind::Flbc;
    let payload = b"BC\xc0\xdevalid-bitcode-payload".to_vec();

    let blob_path = cache
        .write_atomic(key, kind, &payload)
        .expect("initial write");
    assert_eq!(
        cache.lookup_with_bytes(key, kind),
        Some((blob_path.clone(), payload.clone()))
    );

    // Flip a byte in the immutable blob on disk to simulate external storage corruption.
    let mut corrupted = payload.clone();
    corrupted[8] ^= 0xFF;
    std::fs::write(&blob_path, &corrupted).expect("corrupt blob");

    assert!(
        cache.lookup_with_bytes(key, kind).is_none(),
        "bit-flipped blob must be rejected as a cache miss"
    );
    assert!(
        !blob_path.exists(),
        "unmodified corrupt blob should be unlinked after identity check"
    );

    // Re-publishing cleanly restores the cache entry.
    let restored = cache
        .write_atomic(key, kind, &payload)
        .expect("republish after corruption");
    assert_eq!(
        cache.lookup_with_bytes(key, kind),
        Some((restored, payload))
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn frozen_codegen_index_matches_per_cgu_emission_across_cgus() {
    let fcu = Fcu::new(1);
    let decl_a = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "leaf_a",
        "pkg.leaf_a",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let decl_b = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(1),
        "caller_b",
        "pkg.caller_b",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );

    let mut ba = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        decl_a,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 10),
    );
    let c42 = ba.emit_lit_i64(42, TypeRef::from_closed(TermId::I32), span(1, 3));
    let body_a = ba.finish(c42);

    let mut bb = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        decl_b,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(11, 20),
    );
    let fref_a = bb.emit_function(decl_a, TypeRef::from_closed(TermId::I32), span(12, 15));
    let call_a = bb.emit_call_simple(fref_a, &[], TypeRef::from_closed(TermId::I32), span(12, 18));
    let body_b = bb.finish(call_a);

    let summary = publish_pure_summary(&fcu);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let ua = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(decl_a),
        body_a.as_ref(),
        &summary,
    )
    .expect("lower leaf_a");
    let ub = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(decl_b),
        body_b.as_ref(),
        &summary,
    )
    .expect("lower caller_b");
    let units = vec![ua, ub];

    let cfg = CguPlannerConfig::default();
    let plan = plan_cgus(&fcu, &units, &cfg);
    let frozen = fcu_iir::FrozenCodegenIndex::build(&fcu, &units);

    let partial = fcu_iir::FrozenCodegenIndex::for_cgus(&fcu, &units, plan.cgus.iter().take(1));
    for cgu in &plan.cgus {
        let mut sink_plain = RecordingLlvmSink::new();
        let bytes_plain = IirToLlvmEmitter::new(&fcu, &mut sink_plain)
            .emit_cgu(cgu, &units, &cfg.target.triple)
            .expect("emit_cgu");

        let mut sink_frozen = RecordingLlvmSink::new();
        let bytes_frozen = IirToLlvmEmitter::new(&fcu, &mut sink_frozen)
            .emit_cgu_with_index(cgu, &units, &cfg.target.triple, &frozen)
            .expect("emit_cgu_with_index");

        let mut sink_partial = RecordingLlvmSink::new();
        let bytes_partial = IirToLlvmEmitter::new(&fcu, &mut sink_partial)
            .emit_cgu_with_index(cgu, &units, &cfg.target.triple, &partial)
            .expect("emit_cgu_with_index using a partial cache-miss set");
        assert_eq!(bytes_plain, bytes_partial);
        assert_eq!(
            bytes_plain, bytes_frozen,
            "emit_cgu_with_index must produce bit-identical output to emit_cgu"
        );
    }
}

#[test]
fn cache_miss_follows_concrete_behavior_through_cached_modules() {
    let fcu = Fcu::new(1);
    let optimistic = fcu.summaries.publish(&SummaryInput {
        flags: VerifyFlags::EMPTY
            .with(VerifyFlags::TERMINATES)
            .with(VerifyFlags::NO_TRAP_OR_UNWIND)
            .with(VerifyFlags::NO_SYNC)
            .with(VerifyFlags::NO_FREE),
        memory_effect: MemoryEffect::None,
        ..SummaryInput::default()
    });
    let mut decls = Vec::new();
    let package = fcu.modules.add_module(
        PackageId(0),
        None,
        true,
        fcu.pool.intern_sym(ThreadId::MAIN, "pkg"),
    );
    for name in ["entry", "bridge", "leaf"] {
        let module = fcu.modules.add_module(
            PackageId(0),
            Some(package),
            true,
            fcu.pool.intern_sym(ThreadId::MAIN, name),
        );
        let decl = reg_decl(
            &fcu,
            PackageId(0),
            module,
            name,
            name,
            DeclKind::Function,
            DeclAttrBits::empty(),
        );
        fcu.decls.verify_summaries.publish(decl.0, optimistic);
        decls.push(decl);
    }
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut units = Vec::new();
    for (i, &decl) in decls.iter().enumerate() {
        let body = make_add_const_body(decl, 1, decls.get(i + 1).copied());
        units.push(
            lower_mono_unit(
                &mut pt,
                MonoKey::monomorphic(decl),
                body.as_ref(),
                fcu.summaries.get(optimistic).unwrap(),
            )
            .unwrap(),
        );
    }
    // A concrete specialization can have weaker guarantees than its
    // generic summary. Only the entry point needs a fresh artifact.
    units[2].behavior.flags = units[2].behavior.flags.without(VerifyFlags::NO_SYNC);
    units[2].behavior.memory_effect = MemoryEffect::ReadOnly;
    units[2].recompute_hashes(&fcu);
    let cfg = CguPlannerConfig::default();
    let plan = plan_cgus(&fcu, &units, &cfg);
    let entry = plan.cgu_for_symbol(&units[0].symbol).unwrap();
    assert_eq!(entry.unit_indices.as_slice(), &[0]);
    let index = fcu_iir::FrozenCodegenIndex::for_cgus(&fcu, &units, [entry]);
    let mut sink = RecordingLlvmSink::new();
    IirToLlvmEmitter::new(&fcu, &mut sink)
        .emit_cgu_with_index(entry, &units, &cfg.target.triple, &index)
        .unwrap();
    let attrs = &sink.find_fn(&units[0].symbol).unwrap().fn_attrs;
    assert!(!attrs.contains(&LlvmFnAttr::NoSync));
    assert!(attrs.contains(&LlvmFnAttr::NoFree));
    assert!(attrs.contains(&LlvmFnAttr::Memory(LlvmMemoryAttr::ReadOnly)));
}

#[test]
fn mono_lookup_distinguishes_arguments_and_environment_across_lanes() {
    use fcu_iir::{MonoWorklist, RuntimeEnvShapeId};
    let fcu = Fcu::new(2);
    let args = [TermId::U32, TermId::U64, TermId::I32];
    let a = fcu.pool.alloc_term_slice(ThreadId::MAIN, &args);
    let b = fcu.pool.alloc_term_slice(ThreadId(1), &args);
    let c = fcu.pool.alloc_term_slice(ThreadId(1), &args[..2]);
    let key = |args, env| MonoKey::new(DeclId(7), args, env);
    let first = key(a, RuntimeEnvShapeId::EMPTY);
    let repeated = key(b, RuntimeEnvShapeId::EMPTY);
    let other_args = key(c, RuntimeEnvShapeId::EMPTY);
    let other_env = key(b, RuntimeEnvShapeId::CUSTOM_ALLOCATOR_PTR);
    let mut work = MonoWorklist::new();
    assert!(work.enqueue_mono(&fcu.pool, first));
    assert!(!work.enqueue_mono(&fcu.pool, repeated));
    assert!(work.enqueue_mono(&fcu.pool, other_args));
    assert!(work.enqueue_mono(&fcu.pool, other_env));
    assert_eq!(work.pop_mono(), Some(first));
    assert_eq!(work.pop_mono(), Some(other_args));
    assert_eq!(work.pop_mono(), Some(other_env));
    assert_eq!(work.pop_mono(), None);
}
