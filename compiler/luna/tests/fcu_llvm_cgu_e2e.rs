//! End-to-end native execution tests for Wave 5A:
//! Direct `dlopen` LLVM-C `LlvmCapiBuilderSink` + parallel per-CGU `.flobj`/ThinLTO `.flbc`
//! codegen & incremental disk caching (`CguDiskCache`) with ZERO textual `.ll` IR generation!

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use body_ir::{
    AnalUnitId, BodyIr, BodyIrBuilder, ContractBoundary as BodyBoundary, FunctionPhase, IntegerOp,
    OptSymId, SafetyLevel as BodySafety, SourceRange,
};
use fcu::{
    ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData, ExtraSlice,
    Fcu, FileId, FnVerificationSummary, MemoryEffect, ModuleId, OptDeclId, PackageId, PurityTier,
    SafetyLevel, StableDefHash128, SummaryInput, TermId, ThreadId, TypeRef, VerifyFlags,
};
use fcu_iir::{
    AffineParamDisposition, CguArtifactKind, IirToLlvmEmitter, IirUnit, LlvmBuilderSink, MonoKey,
    OptimizationLevel as FcuOptLevel, ParamContractsSummary, PointerParamAttrs,
    encode_param_contracts, lower_mono_unit, plan_cgus,
};
use luna::host::fcu_codegen::{
    FcuCodegenConfig, build_executable_from_iir, build_test_suite_with_shared_libs,
};
use luna::host::llvm_capi_builder::{LlvmBuilderEngine, LlvmBuilderOptions, LlvmCapiBuilderSink};

fn span(s: u32, e: u32) -> SourceRange {
    SourceRange::new(s, e)
}

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "luna_fcu_llvm_e2e_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp test dir");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn reg_decl(
    fcu: &Fcu,
    pkg: PackageId,
    module: ModuleId,
    name: &str,
    path: &str,
    kind: DeclKind,
    flags: DeclFlags,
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
        flags,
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

fn publish_io_summary(fcu: &Fcu) -> FnVerificationSummary {
    let id = fcu.summaries.publish(&SummaryInput {
        flags: VerifyFlags::EMPTY
            .with(VerifyFlags::TERMINATES)
            .with(VerifyFlags::NO_TRAP_OR_UNWIND),
        safety_level: SafetyLevel::Safe,
        purity_tier: PurityTier::P1,
        memory_effect: MemoryEffect::Unknown,
        boundary: ContractBoundary::Public,
        ..SummaryInput::default()
    });
    *fcu.summaries.get(id).expect("summary")
}

/// `fn math_compute(x: i32, y: i32) -> i32 { (x * 3) + (y * 5) }`
fn build_math_compute_body(decl: DeclId) -> BodyIr {
    let i32_ty = TypeRef::from_closed(TermId::I32);
    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 64),
    );
    let p_x = b.push_param(i32_ty, OptSymId::NONE, false);
    let p_y = b.push_param(i32_ty, OptSymId::NONE, false);
    let x = b.emit_local(p_x, i32_ty, span(1, 2));
    let y = b.emit_local(p_y, i32_ty, span(3, 4));
    let c3 = b.emit_lit_i64(3, i32_ty, span(5, 6));
    let c5 = b.emit_lit_i64(5, i32_ty, span(7, 8));
    let tx = b.emit_int_binary(IntegerOp::Multiply, x, c3, i32_ty, span(1, 6));
    let ty = b.emit_int_binary(IntegerOp::Multiply, y, c5, i32_ty, span(3, 8));
    let sum = b.emit_int_binary(IntegerOp::Add, tx, ty, i32_ty, span(1, 10));
    b.finish(sum)
}

/// `extern "C" fn main() -> i32 { puts(banner); math_compute(a, b) }`
fn build_main_body(
    fcu: &Fcu,
    main_decl: DeclId,
    math_decl: DeclId,
    puts_decl: DeclId,
    banner: &str,
    a: i64,
    b_val: i64,
) -> BodyIr {
    let i32_ty = TypeRef::from_closed(TermId::I32);
    let ptr_u8_ty = TypeRef::from_closed(TermId::TY_PTR_U8);
    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        main_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 128),
    );
    let banner_sym = fcu.pool.intern_sym(ThreadId::MAIN, banner);
    let msg = b.emit_lit_str(banner_sym, ptr_u8_ty, span(1, 10));
    let puts_ref = b.emit_function(puts_decl, i32_ty, span(11, 15));
    let puts_call = b.emit_call_simple(puts_ref, &[msg], i32_ty, span(11, 20));
    let discard_puts = b.emit_discard(puts_call, TypeRef::from_closed(TermId::VOID), span(11, 21));

    let arg_a = b.emit_lit_i64(a, i32_ty, span(30, 32));
    let arg_b = b.emit_lit_i64(b_val, i32_ty, span(33, 35));
    let math_ref = b.emit_function(math_decl, i32_ty, span(25, 29));
    let math_call = b.emit_call_simple(math_ref, &[arg_a, arg_b], i32_ty, span(25, 40));

    let root = b.emit_block(&[discard_puts], math_call, i32_ty, span(0, 50));
    b.finish(root)
}

/// Helper to build a 2-module (`lib_math` + `app_main`) program with cross-CGU `fastcc` call
/// and C `puts` stdout output.
fn build_two_cgu_units(
    fcu: &Fcu,
    banner: &str,
    a: i64,
    b_val: i64,
) -> (Vec<IirUnit>, DeclId, DeclId) {
    let math_decl = reg_decl(
        fcu,
        PackageId(0),
        ModuleId(0),
        "math_compute",
        "lib_math.ops.math_compute",
        DeclKind::Function,
        DeclFlags::IS_PUBLIC,
        DeclAttrBits::empty(),
    );
    let puts_decl = reg_decl(
        fcu,
        PackageId(0),
        ModuleId(99),
        "puts",
        "c.puts",
        DeclKind::Function,
        DeclFlags::IS_PUBLIC | DeclFlags::C_ABI,
        DeclAttrBits::NO_MANGLE | DeclAttrBits::EXPORT_C,
    );
    let main_decl = reg_decl(
        fcu,
        PackageId(1),
        ModuleId(1),
        "main",
        "app.main.main",
        DeclKind::Function,
        DeclFlags::IS_PUBLIC | DeclFlags::C_ABI,
        DeclAttrBits::NO_MANGLE | DeclAttrBits::EXPORT_C,
    );

    let pure_sum = publish_pure_summary(fcu);
    let io_sum = publish_io_summary(fcu);

    let math_body = build_math_compute_body(math_decl);
    let main_body = build_main_body(fcu, main_decl, math_decl, puts_decl, banner, a, b_val);

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let u_math = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(math_decl),
        math_body.as_ref(),
        &pure_sum,
    )
    .expect("lower lib_math::math_compute");
    let u_main = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(main_decl),
        main_body.as_ref(),
        &io_sum,
    )
    .expect("lower app_main::main");

    (vec![u_math, u_main], math_decl, main_decl)
}

#[test]
fn multi_cgu_native_elf_compile_execute_and_incremental_flobj_cache_hit() {
    let engine = LlvmBuilderEngine::discover_default()
        .expect("host libLLVM must load via dlopen for direct LLVM-C IRBuilder");
    let tmp = TempTestDir::new("flobj_incremental");
    let cache_dir = tmp.path().join("cache");
    let bin_v1 = tmp.path().join("prog_v1");
    let bin_v2 = tmp.path().join("prog_v2");

    let fcu = Fcu::new(2);
    let math_decl = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "math_compute",
        "lib_math.ops.math_compute",
        DeclKind::Function,
        DeclFlags::IS_PUBLIC,
        DeclAttrBits::empty(),
    );
    let puts_decl = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(99),
        "puts",
        "c.puts",
        DeclKind::Function,
        DeclFlags::IS_PUBLIC | DeclFlags::C_ABI,
        DeclAttrBits::NO_MANGLE | DeclAttrBits::EXPORT_C,
    );
    let main_decl = reg_decl(
        &fcu,
        PackageId(1),
        ModuleId(1),
        "main",
        "app.main.main",
        DeclKind::Function,
        DeclFlags::IS_PUBLIC | DeclFlags::C_ABI,
        DeclAttrBits::NO_MANGLE | DeclAttrBits::EXPORT_C,
    );

    let pure_sum = publish_pure_summary(&fcu);
    let io_sum = publish_io_summary(&fcu);

    let math_body = build_math_compute_body(math_decl);
    let main_body_v1 =
        build_main_body(&fcu, main_decl, math_decl, puts_decl, "flurry-cgu-v1", 4, 6);
    let main_body_v2 =
        build_main_body(&fcu, main_decl, math_decl, puts_decl, "flurry-cgu-v2", 7, 8);

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let u_math = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(math_decl),
        math_body.as_ref(),
        &pure_sum,
    )
    .expect("lower math_compute");
    let u_main_v1 = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(main_decl),
        main_body_v1.as_ref(),
        &io_sum,
    )
    .expect("lower main v1");
    let u_main_v2 = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(main_decl),
        main_body_v2.as_ref(),
        &io_sum,
    )
    .expect("lower main v2");

    let cg_cfg = FcuCodegenConfig::fast_debug(2);
    let planner_cfg = cg_cfg.planner_config(engine).expect("planner config");

    // ── Build #1 (cold cache): compiles BOTH CGUs (`lib_math` + `app_main`) in parallel ──
    let units_v1 = vec![u_math.clone(), u_main_v1];
    let plan_v1 = plan_cgus(&fcu, &units_v1, &planner_cfg);
    assert_eq!(
        plan_v1.cgus.len(),
        2,
        "expected 2 distinct module CGUs (lib_math + app_main)"
    );

    let report_v1 =
        build_executable_from_iir(&fcu, &units_v1, &plan_v1, &cache_dir, &bin_v1, &cg_cfg)
            .expect("v1 multi-CGU native ELF build must succeed");
    assert_eq!(report_v1.cache_hits, 0);
    assert_eq!(report_v1.cache_misses, 2);
    for art in &report_v1.artifacts {
        assert_eq!(art.artifact_kind, CguArtifactKind::Flobj);
        assert!(art.path.is_file(), "cached .flobj must exist on disk");
    }

    // Execute real compiled ELF binary v1 and verify exact stdout + exit code (4*3 + 6*5 = 42)!
    let out_v1 = Command::new(&bin_v1)
        .output()
        .expect("execute compiled v1 native ELF binary");
    assert_eq!(
        String::from_utf8_lossy(&out_v1.stdout),
        "flurry-cgu-v1\n",
        "unexpected stdout from v1 binary"
    );
    assert_eq!(
        out_v1.status.code(),
        Some(42),
        "expected exit code 4*3 + 6*5 = 42 from cross-CGU math_compute call"
    );

    // ── Build #2 (edit ONLY `main` CGU): `lib_math` MUST get 100% `.flobj` cache hit! ──
    let units_v2 = vec![u_math, u_main_v2];
    let plan_v2 = plan_cgus(&fcu, &units_v2, &planner_cfg);
    assert_eq!(plan_v2.cgus.len(), 2);

    let report_v2 =
        build_executable_from_iir(&fcu, &units_v2, &plan_v2, &cache_dir, &bin_v2, &cg_cfg)
            .expect("v2 incremental multi-CGU native ELF build must succeed");
    assert_eq!(
        report_v2.cache_hits, 1,
        "lib_math CGU MUST get a 100% .flobj disk cache hit"
    );
    assert_eq!(
        report_v2.cache_misses, 1,
        "only the edited app_main CGU should recompile"
    );

    let lib_math_art = report_v2.find_by_module(PackageId(0), ModuleId(0))[0];
    let app_main_art = report_v2.find_by_module(PackageId(1), ModuleId(1))[0];
    assert!(
        lib_math_art.cache_hit,
        "lib_math CGU must be a cache hit after editing only main"
    );
    assert!(
        !app_main_art.cache_hit,
        "edited app_main CGU must recompile as a cache miss"
    );

    // Execute real compiled ELF binary v2 and verify exact stdout + exit code (7*3 + 8*5 = 61)!
    let out_v2 = Command::new(&bin_v2)
        .output()
        .expect("execute compiled v2 native ELF binary");
    assert_eq!(
        String::from_utf8_lossy(&out_v2.stdout),
        "flurry-cgu-v2\n",
        "unexpected stdout from v2 binary"
    );
    assert_eq!(
        out_v2.status.code(),
        Some(61),
        "expected exit code 7*3 + 8*5 = 61 from v2 binary calling cached lib_math .flobj"
    );
}

#[test]
fn multi_cgu_thinlto_flbc_o3_compile_execute_and_cache_hit() {
    let engine = LlvmBuilderEngine::discover_default()
        .expect("host libLLVM must load via dlopen for ThinLTO test");
    let tmp = TempTestDir::new("thinlto_o3");
    let cache_dir = tmp.path().join("cache");
    let bin_path = tmp.path().join("prog_o3_thinlto");

    let fcu = Fcu::new(2);
    let (units, _, _) = build_two_cgu_units(&fcu, "flurry-thinlto-o3", 4, 6);

    let cg_cfg = FcuCodegenConfig::release_thinlto(FcuOptLevel::O3, 2);
    let planner_cfg = cg_cfg.planner_config(engine).expect("planner config");
    let plan = plan_cgus(&fcu, &units, &planner_cfg);
    assert_eq!(plan.cgus.len(), 2);

    // Cold ThinLTO -O3 build: emits `.flbc` bitcode CGUs and links with `lld --thinlto-jobs --thinlto-cache-dir`.
    let report1 = build_executable_from_iir(&fcu, &units, &plan, &cache_dir, &bin_path, &cg_cfg)
        .expect("ThinLTO -O3 multi-CGU build must succeed");
    assert_eq!(report1.cache_hits, 0);
    assert_eq!(report1.cache_misses, 2);
    for art in &report1.artifacts {
        assert_eq!(art.artifact_kind, CguArtifactKind::Flbc);
        let bytes = std::fs::read(&art.path).expect("read cached .flbc");
        assert!(
            bytes.starts_with(b"BC\xc0\xde"),
            "cached ThinLTO CGU must start with LLVM bitcode magic"
        );
    }

    let out = Command::new(&bin_path)
        .output()
        .expect("execute ThinLTO -O3 native ELF binary");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "flurry-thinlto-o3\n");
    assert_eq!(out.status.code(), Some(42));

    // Warm ThinLTO rebuild: 100% `.flbc` cache hit!
    let bin_path2 = tmp.path().join("prog_o3_thinlto_warm");
    let report2 = build_executable_from_iir(&fcu, &units, &plan, &cache_dir, &bin_path2, &cg_cfg)
        .expect("warm ThinLTO -O3 build must succeed");
    assert_eq!(report2.cache_hits, 2);
    assert_eq!(report2.cache_misses, 0);
}

#[test]
fn certified_llvm_attributes_emitted_directly_into_llvm_module() {
    let engine = LlvmBuilderEngine::discover_default().expect("host libLLVM must load via dlopen");
    let triple = engine.default_target_triple().expect("default triple");
    let layout = engine.probe_layout(&triple).expect("target layout");

    let fcu = Fcu::new(1);
    let decl = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "copy_byte",
        "std.mem.copy_byte",
        DeclKind::Function,
        DeclFlags::IS_PUBLIC,
        DeclAttrBits::INLINE_ALWAYS,
    );

    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        decl,
        FunctionPhase::Runtime,
        BodySafety::Verified,
        BodyBoundary::Public,
        span(0, 80),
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
    let src_ref = b.emit_local(p_src, TypeRef::from_closed(TermId::TY_PTR_U8), span(1, 4));
    let dst_ref = b.emit_local(p_dst, TypeRef::from_closed(TermId::TY_PTR_U8), span(5, 8));
    let byte_val = b.emit_read_ptr(src_ref, TypeRef::from_closed(TermId::U8), span(10, 15));
    let write_op = b.emit_write_ptr(
        dst_ref,
        byte_val,
        TypeRef::from_closed(TermId::VOID),
        span(16, 25),
    );
    let root = b.emit_block(
        &[write_op],
        byte_val,
        TypeRef::from_closed(TermId::U8),
        span(0, 30),
    );
    let body = b.finish(root);

    let param_words = encode_param_contracts(&ParamContractsSummary {
        params: vec![
            (
                PointerParamAttrs::WRITEONLY
                    | PointerParamAttrs::NONNULL
                    | PointerParamAttrs::NO_CAPTURE,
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
        ..SummaryInput::default()
    });
    let summary = *fcu.summaries.get(sum_id).unwrap();

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let unit = lower_mono_unit(&mut pt, MonoKey::monomorphic(decl), body.as_ref(), &summary)
        .expect("lower copy_byte");

    let opts = LlvmBuilderOptions::new(layout, FcuOptLevel::O0, fcu_iir::LtoMode::None);
    let mut sink = LlvmCapiBuilderSink::new(engine, opts);
    let fid = {
        let mut emitter = IirToLlvmEmitter::new(&fcu, &mut sink);
        emitter
            .emit_unit(&unit, &triple)
            .expect("direct LLVM-C emission of copy_byte")
    };
    sink.add_param_dereferenceable(fid, 0, 1);

    let ir_dump = sink
        .print_module_ir_for_inspection()
        .expect("inspect built LLVM module");
    for expected in [
        "noalias",
        "writeonly",
        "readonly",
        "nonnull",
        "dereferenceable(1)",
        "nounwind",
        "willreturn",
        "nofree",
        "nosync",
        "alwaysinline",
        "memory(argmem: readwrite)",
    ] {
        assert!(
            ir_dump.contains(expected),
            "expected certified LLVM attribute `{expected}` in direct-built module:\n{ir_dump}"
        );
    }
    assert!(
        ir_dump.contains("captures(none)") || ir_dump.contains("nocapture"),
        "expected captures(none)/nocapture in direct-built module:\n{ir_dump}"
    );

    let obj = sink
        .emit_artifact(CguArtifactKind::Flobj)
        .expect("emit native ELF object from direct-built LLVM module");
    assert!(
        obj.starts_with(b"\x7fELF"),
        "emitted .flobj must be a valid ELF relocatable object"
    );
}

#[test]
fn test_suite_shared_lib_reuses_library_cgu_and_so_across_test_edits() {
    let engine = LlvmBuilderEngine::discover_default().expect("host libLLVM must load via dlopen");
    let tmp = TempTestDir::new("test_shard_reuse");
    let cache_dir = tmp.path().join("cache");
    let out_dir = tmp.path().join("test_out");

    let fcu = Fcu::new(2);
    let math_decl = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "math_compute",
        "lib_math.ops.math_compute",
        DeclKind::Function,
        DeclFlags::IS_PUBLIC,
        DeclAttrBits::empty(),
    );
    let puts_decl = reg_decl(
        &fcu,
        PackageId(0),
        ModuleId(99),
        "puts",
        "c.puts",
        DeclKind::Function,
        DeclFlags::IS_PUBLIC | DeclFlags::C_ABI,
        DeclAttrBits::NO_MANGLE | DeclAttrBits::EXPORT_C,
    );
    let test_main_decl = reg_decl(
        &fcu,
        PackageId(1),
        ModuleId(1),
        "main",
        "tests.suite.main",
        DeclKind::Test,
        DeclFlags::IS_PUBLIC | DeclFlags::C_ABI,
        DeclAttrBits::TEST | DeclAttrBits::NO_MANGLE | DeclAttrBits::EXPORT_C,
    );

    let pure_sum = publish_pure_summary(&fcu);
    let io_sum = publish_io_summary(&fcu);
    let math_body = build_math_compute_body(math_decl);
    let test_body_v1 = build_main_body(
        &fcu,
        test_main_decl,
        math_decl,
        puts_decl,
        "shard-v1",
        10,
        2,
    );
    let test_body_v2 =
        build_main_body(&fcu, test_main_decl, math_decl, puts_decl, "shard-v2", 6, 7);

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let u_math = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(math_decl),
        math_body.as_ref(),
        &pure_sum,
    )
    .unwrap();
    let u_test_v1 = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(test_main_decl),
        test_body_v1.as_ref(),
        &io_sum,
    )
    .unwrap();
    let u_test_v2 = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(test_main_decl),
        test_body_v2.as_ref(),
        &io_sum,
    )
    .unwrap();

    let cg_cfg = FcuCodegenConfig::fast_test(2);
    let planner_cfg = cg_cfg.planner_config(engine).unwrap();

    // Run 1: builds library `.flobj` + shared lib `.so` + test shard executable.
    let units_v1 = vec![u_math.clone(), u_test_v1];
    let plan_v1 = plan_cgus(&fcu, &units_v1, &planner_cfg);
    let res1 = build_test_suite_with_shared_libs(
        &fcu, &units_v1, &plan_v1, &cache_dir, &out_dir, &cg_cfg, true,
    )
    .expect("test suite v1 shared-lib link");
    assert!(res1.shared_lib_path.is_some());
    assert!(!res1.shared_lib_reused);
    assert_eq!(res1.codegen.cache_hits, 0);
    assert_eq!(res1.codegen.cache_misses, 2);

    let out1 = Command::new(&res1.test_shard_outputs[0].1)
        .output()
        .expect("run test shard v1");
    assert_eq!(String::from_utf8_lossy(&out1.stdout), "shard-v1\n");
    assert_eq!(out1.status.code(), Some(40)); // 10*3 + 2*5 = 40

    // Run 2 (edit ONLY test shard): library CGU `.flobj` AND shared library `.so` BOTH reused!
    let units_v2 = vec![u_math, u_test_v2];
    let plan_v2 = plan_cgus(&fcu, &units_v2, &planner_cfg);
    let res2 = build_test_suite_with_shared_libs(
        &fcu, &units_v2, &plan_v2, &cache_dir, &out_dir, &cg_cfg, true,
    )
    .expect("test suite v2 shared-lib reuse link");
    assert!(
        res2.shared_lib_reused,
        "unchanged library shared object must be reused without relinking"
    );
    assert_eq!(res2.codegen.cache_hits, 1);
    assert_eq!(res2.codegen.cache_misses, 1);
    assert!(res2.codegen.find_by_module(PackageId(0), ModuleId(0))[0].cache_hit);

    let out2 = Command::new(&res2.test_shard_outputs[0].1)
        .output()
        .expect("run test shard v2");
    assert_eq!(String::from_utf8_lossy(&out2.stdout), "shard-v2\n");
    assert_eq!(out2.status.code(), Some(53)); // 6*3 + 7*5 = 53
}
