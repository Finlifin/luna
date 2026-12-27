//! Stage 5C-1B End-to-End Native Execution Tests for FCU Pooled-Stack Delimited Continuations
//! (`EffectAbi::Capturing`, `Direct`, `DirectPassing`, `builtin.Continuation`, guard pages,
//! and cached `flurry_cont_rt.flobj` runtime CGU) — ZERO `nir::Package`, ZERO `iir::Package`,
//! ZERO textual `.ll`!

#[path = "common/scratch.rs"]
mod scratch;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{
    CallConv, CguArtifactKind, CguDiskCache, LlvmBuilderSink, LlvmCmpPred, LlvmTypeDesc, LtoMode,
    OptimizationLevel,
};
use luna::fcu_driver::{FcuBuildOptions, FcuBuildReport, build_path_fcu};
use luna::host::fcu_codegen::{FcuCodegenConfig, LinkOutputKind, link_cgu_artifacts};
use luna::host::fcu_continuations::compile_continuation_runtime_cgu;
use luna::host::llvm_capi_builder::{LlvmBuilderEngine, LlvmBuilderOptions, LlvmCapiBuilderSink};

struct TempFcuProject {
    root: PathBuf,
    cache_dir: PathBuf,
}

impl TempFcuProject {
    fn new(tag: &str, main_source: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "luna-fcu-cont-e2e-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("main.fl"), main_source).unwrap();
        let cache_dir = root.join(".fcu_cache");
        fs::create_dir_all(&cache_dir).unwrap();
        Self { root, cache_dir }
    }

    fn sysroot() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library")
    }

    fn entry_file(&self) -> PathBuf {
        self.root.join("main.fl")
    }

    fn build(&self, bin_name: &str, opts: FcuBuildOptions) -> FcuBuildReport {
        let out = self.root.join(bin_name);
        build_path_fcu(
            &self.entry_file(),
            &Self::sysroot(),
            &self.cache_dir,
            &out,
            opts,
        )
        .unwrap_or_else(|e| panic!("build_path_fcu failed for `{bin_name}`:\n{e}"))
    }

    fn run(&self, bin_name: &str) -> Output {
        Command::new(self.root.join(bin_name))
            .current_dir(&self.root)
            .output()
            .unwrap_or_else(|e| panic!("failed to run `{bin_name}`: {e}"))
    }
}

impl Drop for TempFcuProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn assert_exit_code(out: &Output, expected: i32, ctx: &str) {
    assert_eq!(
        out.status.code(),
        Some(expected),
        "{ctx}: expected exit code {expected}, got {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// (a) `EffectAbi::Capturing` perform + single-shot `resume(v)` across nested function calls,
/// verifying address-stable stack pointers, handler-mutated state, multiple suspensions,
/// `-O0` & `-O3` ThinLTO execution, and runtime CGU `.flobj` disk-cache reuse!
#[test]
fn capturing_resume_single_shot_and_nested_calls_e2e() {
    let source = r#"
use std.prelude.*;

effect yield_num(v: u32, catch k: builtin.Continuation);
effect ask_step(x: u32, catch k: builtin.Continuation) -> u32;

fn addr_of(p: *T) -> usize where T {
    unsafe { builtin.mem.ptr_addr(p) }
}

fn helper(base: u32) -> #[yield_num, ask_step] u32 {
    yield_num(base)#;
    let first = ask_step(base + 2u32)#;
    let second = ask_step(first + 3u32)#;
    second
}

fn produce(prod_log: *u32) -> #[yield_num, ask_step] u32 {
    var pinned: u64 = 98765u64;
    let before = addr_of(pinned.ref);
    let val = helper(10u32)#;
    let after = addr_of(pinned.ref);
    if before == after and pinned == 98765u64 {
        prod_log.* = val;
        val + 100u32
    } else {
        0u32
    }
}

pub fn main() -> i32 {
    var prod_log: u32 = 0u32;
    var handler_log: u32 = 0u32;
    let out = produce(prod_log.ref)# {
        yield_num(v, _k) => {
            handler_log = handler_log + v;
            resume;
            0u32
        },
        ask_step(x, _k) => {
            handler_log = handler_log + x;
            resume (x * 2u32);
            0u32
        },
    };
    -- Trace:
    -- yield_num(10): handler_log = 10
    -- ask_step(12): handler_log = 22, resumes 24
    -- ask_step(27): handler_log = 49, resumes 54
    -- prod_log = 54, out = 154
    if out == 154u32 and prod_log == 54u32 and handler_log == 49u32 {
        0i32
    } else {
        1i32
    }
}
"#;

    let proj = TempFcuProject::new("resume", source);

    // 1. Cold -O0 native ELF build + run
    let rep_o0_cold = proj.build(
        "prog_o0_cold",
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    );
    let rt_cold = rep_o0_cold
        .codegen
        .find_by_cgu_name("flurry_cont_rt")
        .expect("capturing program must link flurry_cont_rt CGU");
    assert!(!rt_cold.cache_hit, "cold build must compile flurry_cont_rt");
    assert_exit_code(&proj.run("prog_o0_cold"), 0, "capturing resume -O0 cold");

    // 2. Warm -O0 rebuild must hit the disk cache for `flurry_cont_rt.flobj`!
    let rep_o0_warm = proj.build(
        "prog_o0_warm",
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    );
    let rt_warm = rep_o0_warm
        .codegen
        .find_by_cgu_name("flurry_cont_rt")
        .expect("warm capturing build must still link flurry_cont_rt CGU");
    assert!(
        rt_warm.cache_hit,
        "warm build must reuse cached flurry_cont_rt.flobj"
    );
    assert_exit_code(&proj.run("prog_o0_warm"), 0, "capturing resume -O0 warm");

    // 3. -O3 ThinLTO native ELF build + run
    let rep_o3 = proj.build(
        "prog_o3",
        FcuBuildOptions {
            opt_level: OptimizationLevel::O3,
            lto_mode: LtoMode::ThinLto,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    );
    assert!(rep_o3.codegen.find_by_cgu_name("flurry_cont_rt").is_some());
    assert_exit_code(&proj.run("prog_o3"), 0, "capturing resume -O3 ThinLTO");
}

/// (b) Abort / early return from handler without calling `resume`:
/// verifies suspended computation stops at `pause()#`, LIFO drops run on suspended stack frames,
/// outer computation continues cleanly, and repeated aborts return stacks cleanly to the TLS pool.
#[test]
fn capturing_abort_early_return_and_cleanup_e2e() {
    let source = r#"
use std.prelude.*;
use std.os.linux;

effect pause(v: u32, catch k: builtin.Continuation) -> u32;

struct DropTracer {
    id: u32,
}

impl Drop for DropTracer {
    fn drop(*self) {
        let id = self.id.*;
        if id == 1u32 {
            let _ = linux.write_str(2, "drop:1\n", 0);
        } else if id == 2u32 {
            let _ = linux.write_str(2, "drop:2\n", 0);
        } else if id == 3u32 {
            let _ = linux.write_str(2, "drop:3\n", 0);
        }
    }
}

fn deep_pause(after_flag: *u32, tag: u32) -> #pause u32 {
    let d1 = DropTracer { id: 1u32 };
    let d2 = DropTracer { id: 2u32 };
    let y = pause(tag)#;
    after_flag.* = 999u32;
    y + 100u32
}

fn outer_pause(after_flag: *u32, tag: u32) -> #pause u32 {
    let d3 = DropTracer { id: 3u32 };
    let r = deep_pause(after_flag, tag)#;
    after_flag.* = 888u32;
    r + 1u32
}

fn silent_abort_body(v: u32) -> #pause u32 {
    let _ = pause(v)#;
    9999u32
}

pub fn main() -> i32 {
    var after_flag: u32 = 0u32;
    let abandoned = outer_pause(after_flag.ref, 41u32)# {
        pause(v, _) => v + 1u32,
    };

    -- Repeat 48 aborts to exercise TLS stack pool return & reuse (cap = 16 -> reuse + munmap).
    var sum: u32 = 0u32;
    var i: u32 = 0u32;
    while i < 48u32 {
        let v = silent_abort_body(i)# {
            pause(x, _k) => x + 2u32,
        };
        sum = sum + v;
        i = i + 1u32;
    }

    -- sum = sum_{i=0..47} (i + 2) = 48*47/2 + 96 = 1128 + 96 = 1224
    if abandoned == 42u32 and after_flag == 0u32 and sum == 1224u32 {
        0i32
    } else {
        1i32
    }
}
"#;

    let proj = TempFcuProject::new("abort", source);
    for (name, opt, lto) in [
        ("abort_o0", OptimizationLevel::O0, LtoMode::None),
        ("abort_o3", OptimizationLevel::O3, LtoMode::ThinLto),
    ] {
        let _ = proj.build(
            name,
            FcuBuildOptions {
                opt_level: opt,
                lto_mode: lto,
                jobs: 1,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
        );
        let out = proj.run(name);
        assert_exit_code(&out, 0, name);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            stderr, "drop:2\ndrop:1\ndrop:3\n",
            "{name}: expected LIFO drop unwind across deep_pause -> outer_pause"
        );
    }
}

/// (c) Nested capturing handlers for two distinct capturing effects at different depths:
/// tests suspending inner stack S2 directly to outer boundary S0, resuming back into S2,
/// performing inner effect again, AND aborting outer boundary across an active inner stack!
#[test]
fn capturing_nested_handlers_two_effects_e2e() {
    let source = r#"
use std.prelude.*;

effect outer_ask(x: u32, catch k: builtin.Continuation) -> u32;
effect inner_ask(x: u32, catch k: builtin.Continuation) -> u32;

fn inner_work() -> #[outer_ask, inner_ask] u32 {
    let a = inner_ask(3u32)#;
    let b = outer_ask(10u32)#;
    let c = inner_ask(4u32)#;
    a + b + c
}

fn middle_stage(do_abort: bool) -> #outer_ask u32 {
    inner_work()# {
        inner_ask(x, _k) => {
            if do_abort and x == 4u32 {
                let _ = outer_ask(999u32)#;
                0u32
            } else {
                resume (x * 10u32);
                0u32
            }
        },
    }
}

pub fn main() -> i32 {
    -- Case 1: both inner_ask and outer_ask resume across nested stacks S2 -> S1 -> S0.
    -- inner_ask(3) -> 30, outer_ask(10) -> 105, inner_ask(4) -> 40 => 175.
    let res1 = middle_stage(false)# {
        outer_ask(x, _k) => {
            resume (x * 10u32 + 5u32);
            0u32
        },
    };

    -- Case 2: outer_ask(10) aborts cleanly across BOTH inner stack S2 and outer stack S1!
    let res2 = middle_stage(false)# {
        outer_ask(x, _) => x + 77u32,
    };

    if res1 == 175u32 and res2 == 87u32 {
        0i32
    } else {
        1i32
    }
}
"#;

    let proj = TempFcuProject::new("nested", source);
    for (name, opt, lto) in [
        ("nested_o0", OptimizationLevel::O0, LtoMode::None),
        ("nested_o3", OptimizationLevel::O3, LtoMode::ThinLto),
    ] {
        let _ = proj.build(
            name,
            FcuBuildOptions {
                opt_level: opt,
                lto_mode: lto,
                jobs: 1,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
        );
        assert_exit_code(&proj.run(name), 0, name);
    }
}

/// (d) `Direct` and `DirectPassing` handlers stay zero-overhead:
/// - NO continuation runtime CGU (`flurry_cont_rt`) is compiled or linked!
/// - `DirectPassing` evaluates its provider branch ONCE at installation even across multiple requests!
#[test]
fn direct_and_direct_passing_stay_zero_overhead_e2e() {
    let source = r#"
use std.prelude.*;

effect direct_add(x: u32) -> u32;

^attrs.effects.direct_passing
effect installed_cfg() -> u32;

fn use_effects() -> #[direct_add, installed_cfg] u32 {
    let c1 = installed_cfg()#;
    let c2 = installed_cfg()#;
    let c3 = installed_cfg()#;
    let d1 = direct_add(5u32)#;
    let d2 = direct_add(7u32)#;
    c1 + c2 + c3 + d1 + d2
}

pub fn main() -> i32 {
    var dp_evals: u32 = 0u32;
    var direct_calls: u32 = 0u32;
    let res = use_effects()# {
        installed_cfg() => {
            dp_evals = dp_evals + 1u32;
            10u32
        },
        direct_add(x) => {
            direct_calls = direct_calls + 1u32;
            x * 2u32
        },
    };
    -- installed_cfg evaluated ONCE (dp_evals == 1), yields 10 three times (30).
    -- direct_add called TWICE (direct_calls == 2), yields 10 + 14 = 24. Total = 54.
    if res == 54u32 and dp_evals == 1u32 and direct_calls == 2u32 {
        0i32
    } else {
        1i32
    }
}
"#;

    let proj = TempFcuProject::new("direct_dp", source);
    let rep = proj.build(
        "direct_dp_o0",
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    );
    assert!(
        rep.codegen.find_by_cgu_name("flurry_cont_rt").is_none(),
        "Direct & DirectPassing effects MUST NOT compile or link flurry_cont_rt (zero overhead!)"
    );
    assert_exit_code(&proj.run("direct_dp_o0"), 0, "direct & direct_passing -O0");
}

/// (e) Escaping `builtin.Continuation` (`resume_raw`, `abort_raw`, `crosses_c_frame`,
/// `origin_thread_id`) works natively through `LlvmCapiBuilderSink`.
#[test]
fn escaping_continuation_resume_raw_and_abort_raw_e2e() {
    let source = r#"
use std.prelude.*;

effect suspend_u32(v: u32, catch k: builtin.Continuation) -> u32;

fn addr_of(p: *T) -> usize where T {
    unsafe { builtin.mem.ptr_addr(p) }
}

enum Step {
    done(u32),
    paused(builtin.Continuation),
}

fn step_body() -> #suspend_u32 Step {
    let x = suspend_u32(5u32)#;
    Step.done(x * 3u32)
}

pub fn main() -> i32 {
    -- 1. Escape continuation, inspect queries, resume_raw outside handler!
    let s1 = step_body()# {
        suspend_u32(_v, k) => Step.paused(k),
    };
    var out1: Step = Step.done(0u32);
    let ok1 = s1 match {
        Step.paused(k) => {
            let no_c = not k.ref.crosses_c_frame();
            let tid = k.ref.origin_thread_id();
            var arg: u32 = 14u32;
            let ctrl = unsafe { k.resume_raw(addr_of(arg.ref), addr_of(out1.ref)) };
            let val_ok = out1 match {
                Step.done(v) => v == 42u32,
                Step.paused(rem) => {
                    unsafe { rem.abort_raw(); }
                    false
                },
            };
            no_c and tid != 0u64 and ctrl == 0 and val_ok
        },
        Step.done(_) => false,
    };

    -- 2. Escape continuation and explicitly abort_raw outside handler!
    let s2 = step_body()# {
        suspend_u32(_v, k) => Step.paused(k),
    };
    let ok2 = s2 match {
        Step.paused(k) => {
            unsafe { k.abort_raw(); }
            true
        },
        Step.done(_) => false,
    };

    if ok1 and ok2 {
        0i32
    } else {
        1i32
    }
}
"#;

    let proj = TempFcuProject::new("escape", source);
    for (name, opt, lto) in [
        ("escape_o0", OptimizationLevel::O0, LtoMode::None),
        ("escape_o3", OptimizationLevel::O3, LtoMode::ThinLto),
    ] {
        let _ = proj.build(
            name,
            FcuBuildOptions {
                opt_level: opt,
                lto_mode: lto,
                jobs: 1,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
        );
        assert_exit_code(&proj.run(name), 0, name);
    }
}

/// (f) Low-level runtime CGU verification (directly via `LlvmCapiBuilderSink`, ZERO `.ll`):
/// verifies `mprotect(PROT_NONE)` guard-page SIGSEGV on stack underflow AND custom stack pool
/// vtable dispatch + OOM `inttoptr 1` failure sentinel!
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
#[test]
fn runtime_cgu_guard_page_and_custom_pool_oom_native() {
    let dir = scratch::TempDir::new("rt-lowlevel");
    let cache_dir = dir.join("cache");
    let disk_cache = CguDiskCache::new(&cache_dir);

    let cfg = FcuCodegenConfig::fast_debug(1);
    let engine = LlvmBuilderEngine::load_for_toolchain(&cfg.toolchain).unwrap();
    let triple = engine.default_target_triple().unwrap();
    let target = engine.probe_layout(&triple).unwrap();

    let rt_art = compile_continuation_runtime_cgu(
        engine,
        &target,
        None,
        None,
        OptimizationLevel::O0,
        true,
        &disk_cache,
        fcu::CguId(0),
    )
    .unwrap();

    // Helper to compile a tiny native driver CGU via `LlvmCapiBuilderSink` and link with `rt_art`.
    let build_and_run = |name: &str, emit_main: &dyn Fn(&mut LlvmCapiBuilderSink)| -> Output {
        let opts = LlvmBuilderOptions::new(target.clone(), OptimizationLevel::O0, LtoMode::None);
        let mut sink = LlvmCapiBuilderSink::new(engine, opts);
        sink.begin_module(name, &target.triple);
        emit_main(&mut sink);
        sink.end_module();
        let bytes = sink.emit_artifact(CguArtifactKind::Flobj).unwrap();
        let obj_path = dir.join(format!("{name}.flobj"));
        fs::write(&obj_path, &bytes).unwrap();
        let exe_path = dir.join(name);
        link_cgu_artifacts(
            &[obj_path, rt_art.path.clone()],
            &exe_path,
            LinkOutputKind::Executable,
            &cfg,
            &cache_dir,
        )
        .unwrap();
        Command::new(&exe_path).output().unwrap()
    };

    // 1. Touching 8 bytes below `flurry_stack_acquire`'s usable base MUST fault (mprotect PROT_NONE).
    let guard_out = build_and_run("guard_test", &|sink| {
        let ptr_ty = sink.define_type(LlvmTypeDesc::Ptr);
        let i8_ty = sink.define_type(LlvmTypeDesc::Int(8));
        let i32_ty = sink.define_type(LlvmTypeDesc::Int(32));
        let i64_ty = sink.define_type(LlvmTypeDesc::Int(64));
        let acq = sink.declare_external_fn(
            "flurry_stack_acquire",
            CallConv::C,
            &[ptr_ty, i64_ty, ptr_ty],
            ptr_ty,
        );
        let main_fn = sink.define_fn("main", CallConv::C, &[], i32_ty);
        let entry = sink.append_block(main_fn, "entry");
        let touch_bb = sink.append_block(main_fn, "touch_guard");
        let fail_bb = sink.append_block(main_fn, "fail");
        sink.position_at_end(entry);
        let out_bytes = sink.build_alloca(i64_ty, "out_bytes");
        let null_p = sink.const_null(ptr_ty);
        let req = sink.const_int(i64_ty, 65536, false);
        let base = sink.build_call(acq, &[null_p, req, out_bytes], ptr_ty, "base");
        let ok = sink.build_icmp(LlvmCmpPred::Ne, base, null_p, "ok");
        sink.build_cond_br(ok, touch_bb, fail_bb);
        sink.position_at_end(fail_bb);
        let z0 = sink.const_int(i32_ty, 0, false);
        sink.build_ret(z0);
        sink.position_at_end(touch_bb);
        let neg8 = sink.const_int(i64_ty, (-8i64) as u64, true);
        let guard_p = sink.build_gep(i8_ty, base, &[neg8], "guard_p");
        let v42 = sink.const_int(i8_ty, 42, false);
        sink.build_store_aligned(v42, guard_p, 1);
        sink.build_ret(z0);
    });
    assert!(
        !guard_out.status.success(),
        "touching guard page below stack base must fault via mprotect(PROT_NONE)"
    );

    // 2. Custom stack pool returning null (OOM) MUST return failure sentinel `inttoptr 1` (no trap!).
    for (name, capacity) in [
        ("oom_test", None),
        ("short_slot", Some(1)),
        ("overflow_slot", Some(u64::MAX)),
    ] {
        let oom_out = build_and_run(name, &|sink| {
            let void_ty = sink.define_type(LlvmTypeDesc::Void);
            let ptr_ty = sink.define_type(LlvmTypeDesc::Ptr);
            let i8_ty = sink.define_type(LlvmTypeDesc::Int(8));
            let i32_ty = sink.define_type(LlvmTypeDesc::Int(32));
            let i64_ty = sink.define_type(LlvmTypeDesc::Int(64));
            let task_ty = sink.define_type(LlvmTypeDesc::Struct {
                fields: vec![i8_ty, ptr_ty],
                packed: false,
            });
            let pool_ty = sink.define_type(LlvmTypeDesc::Struct {
                fields: vec![ptr_ty, ptr_ty, ptr_ty],
                packed: false,
            });

            let task_init = sink.declare_external_fn(
                "flurry_task_init",
                CallConv::C,
                &[ptr_ty, ptr_ty],
                void_ty,
            );
            let cap_run = sink.declare_external_fn(
                "flurry_cap_run",
                CallConv::C,
                &[ptr_ty, ptr_ty, ptr_ty, i64_ty, ptr_ty],
                ptr_ty,
            );

            let oom_acq = sink.define_fn(
                "oom_acquire",
                CallConv::C,
                &[ptr_ty, i64_ty, ptr_ty],
                ptr_ty,
            );
            let oa_bb = sink.append_block(oom_acq, "entry");
            sink.position_at_end(oa_bb);
            let null_p = sink.const_null(ptr_ty);
            if let Some(capacity) = capacity {
                let out_size = sink.fn_param(oom_acq, 2);
                let size = sink.const_int(i64_ty, capacity, false);
                sink.build_store(size, out_size);
                let base = sink.fn_param(oom_acq, 0);
                sink.build_ret(base);
            } else {
                sink.build_ret(null_p);
            }

            let dummy_rel = sink.define_fn(
                "dummy_release",
                CallConv::C,
                &[ptr_ty, ptr_ty, i64_ty],
                void_ty,
            );
            let dr_bb = sink.append_block(dummy_rel, "entry");
            sink.position_at_end(dr_bb);
            let ctx = sink.fn_param(dummy_rel, 0);
            let before = sink.build_load(i32_ty, ctx, "before");
            let inc = sink.const_int(i32_ty, 1, false);
            let count = sink.build_int_binop(body_ir::IntegerOp::Add, before, inc, "count");
            sink.build_store(count, ctx);
            sink.build_ret_void();

            let dummy_body =
                sink.define_fn("dummy_body", CallConv::C, &[ptr_ty, ptr_ty, ptr_ty], ptr_ty);
            let db_bb = sink.append_block(dummy_body, "entry");
            sink.position_at_end(db_bb);
            sink.build_ret(null_p);

            let main_fn = sink.define_fn("main", CallConv::C, &[], i32_ty);
            let entry = sink.append_block(main_fn, "entry");
            sink.position_at_end(entry);
            let vt = sink.build_alloca(pool_ty, "vt");
            let f0 = sink.build_struct_gep(pool_ty, vt, 0, "f0");
            let acq_ptr = sink.fn_ptr_val(oom_acq);
            sink.build_store(acq_ptr, f0);
            let f1 = sink.build_struct_gep(pool_ty, vt, 1, "f1");
            let rel_ptr = sink.fn_ptr_val(dummy_rel);
            sink.build_store(rel_ptr, f1);
            let f2 = sink.build_struct_gep(pool_ty, vt, 2, "f2");
            let releases = sink.build_alloca(i32_ty, "releases");
            let zero = sink.const_int(i32_ty, 0, false);
            sink.build_store(zero, releases);
            sink.build_store(releases, f2);

            let task = sink.build_alloca(task_ty, "task");
            let _ = sink.build_call(task_init, &[task, vt], void_ty, "");
            let body_ptr = sink.fn_ptr_val(dummy_body);
            let zero64 = sink.const_int(i64_ty, 0, false);
            let ctrl = sink.build_call(
                cap_run,
                &[body_ptr, null_p, null_p, zero64, task],
                ptr_ty,
                "ctrl",
            );
            let ctrl_i = sink.build_ptr_to_int(ctrl, i64_ty, "ctrl_i");
            let one64 = sink.const_int(i64_ty, 1, false);
            let is_oom = sink.build_icmp(LlvmCmpPred::Eq, ctrl_i, one64, "is_oom");
            let z0 = sink.const_int(i32_ty, 0, false);
            let z1 = sink.const_int(i32_ty, 1, false);
            let expected = if capacity.is_some() { z1 } else { z0 };
            let actual = sink.build_load(i32_ty, releases, "actual");
            let once = sink.build_icmp(LlvmCmpPred::Eq, actual, expected, "released");
            let ok = sink.build_and(is_oom, once, "ok");
            let code = sink.build_select(ok, z0, z1, "code");
            sink.build_ret(code);
        });
        assert_exit_code(&oom_out, 0, name);
    }
}

/// (g) Closed `inline effect` joint inlining & handler elimination + Evidence Passing ABI:
/// verifies `inline effect` iterators (basic, chained adapters, early `return`, `resume`)
/// execute natively with zero `flurry_cont_rt` linkage and zero TLS symbols in `-O3` output.
#[test]
fn inline_effect_iterator_and_evidence_passing_zero_tls_e2e() {
    let source = r#"
inline effect yield_u64(x: u64);

inline fn range_iter(n: u64) -> #[yield_u64] void {
    var i: u64 = 0u64;
    while i < n {
        yield_u64(i)#;
        i = i + 1u64;
    }
}

inline fn filter_even_iter(n: u64) -> #[yield_u64] void {
    range_iter(n)# {
        yield_u64(x) => {
            if (x % 2u64) == 0u64 {
                yield_u64(x)#;
            }
        },
    }
}

fn sum_range(n: u64) -> u64 {
    var acc: u64 = 0u64;
    range_iter(n)# {
        yield_u64(x) => {
            acc = acc + x;
        },
    };
    acc
}

fn sum_even(n: u64) -> u64 {
    var acc: u64 = 0u64;
    filter_even_iter(n)# {
        yield_u64(x) => {
            acc = acc + x;
        },
    };
    acc
}

fn find_first_gt(n: u64, target: u64) -> u64 {
    range_iter(n)# {
        yield_u64(x) => {
            if x > target {
                return x;
            }
        },
    };
    0u64
}

inline effect transform(x: u64) -> u64;

inline fn map_sum(n: u64) -> #[transform] u64 {
    var s: u64 = 0u64;
    var i: u64 = 0u64;
    while i < n {
        s = s + transform(i)#;
        i = i + 1u64;
    }
    s
}

fn run_resume_test(n: u64) -> u64 {
    map_sum(n)# {
        transform(x) => {
            if x == 3u64 {
                resume 100u64;
            }
            x * 2u64
        },
    }
}

-- Non-inline Direct effect (Evidence Passing ABI, zero TLS)
effect emit_val(x: u64);

fn produce_non_inline(n: u64) -> #[emit_val] void {
    var i: u64 = 0u64;
    while i < n {
        emit_val(i)#;
        i = i + 1u64;
    }
}

fn middle_forward(n: u64) -> #[emit_val] void {
    produce_non_inline(n)# {
        emit_val(x) => {
            emit_val(x * 2u64)#;
        },
    }
}

fn non_inline_early_return(n: u64, stop: u64) -> u64 {
    middle_forward(n)# {
        emit_val(x) => {
            if x >= stop {
                return x + 1000u64;
            }
        },
    };
    0u64
}

-- Non-inline DirectPassing effect (Evidence Passing ABI, zero TLS)
^attrs.effects.direct_passing
effect config_mul() -> u64;

fn apply_mul(x: u64) -> #[config_mul] u64 {
    x * config_mul()#
}

fn nested_dp(x: u64) -> #[config_mul] u64 {
    let a = apply_mul(x);
    let b = apply_mul(x)# {
        config_mul() => 10u64,
    };
    let c = apply_mul(x);
    a + b + c
}

pub fn main() -> i32 {
    if sum_range(10u64) != 45u64 { return 1i32; }
    if sum_even(10u64) != 20u64 { return 2i32; }
    if find_first_gt(10u64, 5u64) != 6u64 { return 3i32; }
    if find_first_gt(10u64, 99u64) != 0u64 { return 4i32; }
    if run_resume_test(5u64) != 114u64 { return 5i32; }

    var sum: u64 = 0u64;
    middle_forward(5u64)# {
        emit_val(x) => { sum = sum + x; },
    };
    if sum != 20u64 { return 6i32; }
    if non_inline_early_return(10u64, 6u64) != 1006u64 { return 7i32; }

    var installs: u64 = 0u64;
    let dp_res = nested_dp(3u64)# {
        config_mul() => {
            installs = installs + 1u64;
            2u64
        },
    };
    if dp_res != 42u64 or installs != 1u64 { return 8i32; }
    0i32
}
"#;

    let proj = TempFcuProject::new("inline_eff_ev", source);
    let rep = proj.build(
        "inline_eff_ev_o3",
        FcuBuildOptions {
            opt_level: OptimizationLevel::O3,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    );
    assert!(
        rep.codegen.find_by_cgu_name("flurry_cont_rt").is_none(),
        "Inline, Direct, and DirectPassing effects must not link flurry_cont_rt"
    );
    // Verify the compiled binary has zero `_FL_eff_` or `__flurry_direct_abort_flag` TLS symbols!
    let bin_bytes = fs::read(&rep.output_path).expect("read built binary");
    let bin_text = String::from_utf8_lossy(&bin_bytes);
    assert!(
        !bin_text.contains("_FL_eff_fn_")
            && !bin_text.contains("_FL_eff_env_")
            && !bin_text.contains("__flurry_direct_abort_flag"),
        "Evidence Passing ABI & inline effect elimination must emit ZERO effect TLS globals!"
    );
    assert_exit_code(&proj.run("inline_eff_ev_o3"), 0, "inline_eff_ev -O3");
}

/// (h) Zero-TLS hard ABI gate for `EffectAbi::Capturing`, nested handler re-binding
/// across escaped continuations, `Direct`/`DirectPassing` inside capturing bodies,
/// synchronous `.use(pool)` (`BoundedStackPool`), and implicit abort `Drop` unwinding.
/// Verifies at both `-O0` and `-O3` that the compiled native ELF binary contains ZERO
/// TLS sections (`.tdata`/`.tbss`), ZERO `TLS` symbols, and ZERO legacy effect/runtime TLS names.
#[test]
fn capturing_continuations_and_stack_pool_zero_tls_e2e() {
    let source = r#"
use std.prelude.*;
use std.runtime.BoundedStackPool;

^attrs.effects.direct_passing
effect scale_dp() -> u32;

effect add_bias(v: u32) -> u32;

effect yield_val(v: u32, catch k: builtin.Continuation) -> u32;

struct DropCounter {
    ptr: *u32,
}

impl Drop for DropCounter {
    fn drop(*self) {
        self.ptr.*.* = self.ptr.*.* + 1u32;
    }
}

enum Step {
    done(u32),
    paused(u32, builtin.Continuation),
}

fn addr_of(p: *T) -> usize where T {
    unsafe { builtin.mem.ptr_addr(p) }
}

fn worker(drops_ptr: *u32) -> #[scale_dp, add_bias, yield_val] Step {
    let _g = DropCounter { ptr: drops_ptr };
    let a = yield_val(10u32)#;
    let b = yield_val(20u32)#;
    let s = scale_dp()#;
    Step.done(add_bias(a + b)# * s)
}

fn resume_under_new_handler(k: builtin.Continuation, arg_val: u32) -> #[scale_dp, add_bias, yield_val] Step {
    var arg = arg_val;
    var out = Step.done(0u32);
    let _ = unsafe { k.resume_raw(addr_of(arg.ref), addr_of(out.ref)) };
    out
}

pub fn main() -> i32 {
    var drops: u32 = 0u32;
    var pool = unsafe { BoundedStackPool<65536usize>.new(4usize) }! { _ => abort() };

    -- 1. Escape on first yield under outer handlers (scale=2, bias=+1),
    --    then resume under NEW outer handlers (scale=3, bias=+5)!
    let s1 = (worker(drops.ref)# {
        scale_dp() => 2u32,
        add_bias(x) => x + 1u32,
        yield_val(v, k) => Step.paused(v, k),
    }).use(pool.ref);

    let ok1 = s1 match {
        Step.paused(v1, k1) => {
            let s2 = (resume_under_new_handler(k1, 4u32)# {
                scale_dp() => 3u32,
                add_bias(x) => x + 5u32,
                yield_val(v, k) => Step.paused(v, k),
            }).use(pool.ref);
            s2 match {
                Step.paused(v2, k2) => {
                    let s3 = (resume_under_new_handler(k2, 6u32)# {
                        scale_dp() => 3u32,
                        add_bias(x) => x + 5u32,
                        yield_val(v, k) => Step.paused(v, k),
                    }).use(pool.ref);
                    s3 match {
                        -- (4 + 6 + 5) * 3 = 45
                        Step.done(total) => v1 == 10u32 and v2 == 20u32 and total == 45u32,
                        Step.paused(_, rem) => {
                            unsafe { rem.abort_raw(); }
                            false
                        },
                    }
                },
                Step.done(_) => false,
            }
        },
        Step.done(_) => false,
    };

    -- 2. Abort mid-continuation and verify RAII DropCounter runs cleanly (drops == 2).
    let s_ab = (worker(drops.ref)# {
        scale_dp() => 1u32,
        add_bias(x) => x,
        yield_val(_v, _k) => Step.done(99u32),
    }).use(pool.ref);
    let ok2 = s_ab match {
        Step.done(v) => v == 99u32,
        Step.paused(_, rem) => {
            unsafe { rem.abort_raw(); }
            false
        },
    };

    if ok1 and ok2 and drops == 2u32 {
        0i32
    } else {
        1i32
    }
}
"#;

    let proj = TempFcuProject::new("cap_zero_tls", source);
    for (name, opt) in [
        ("cap_zero_tls_o0", OptimizationLevel::O0),
        ("cap_zero_tls_o3", OptimizationLevel::O3),
    ] {
        let rep = proj.build(
            name,
            FcuBuildOptions {
                opt_level: opt,
                lto_mode: LtoMode::None,
                jobs: 1,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
        );
        assert!(
            rep.codegen.find_by_cgu_name("flurry_cont_rt").is_some(),
            "{name}: capturing program must link flurry_cont_rt"
        );
        assert_exit_code(&proj.run(name), 0, name);

        let bin_bytes = fs::read(&rep.output_path).expect("read built binary");
        let bin_text = String::from_utf8_lossy(&bin_bytes);
        for forbidden in [
            "_FL_eff_fn_",
            "_FL_eff_env_",
            "__flurry_direct_abort_flag",
            "flurry_active_cont",
            "flurry_abort_pending",
            "flurry_c_frame_depth",
            "flurry_stack_pool_head",
            "flurry_stack_pool_count",
            "flurry_default_task",
        ] {
            assert!(
                !bin_text.contains(forbidden),
                "{name}: Zero-TLS effect/continuation ABI must NOT emit `{forbidden}`"
            );
        }

        // On Linux with `readelf`, assert zero `.tdata`/`.tbss` sections and zero `TLS` symbols.
        if let Ok(sec_out) = Command::new("readelf")
            .args(["-S"])
            .arg(&rep.output_path)
            .output()
            && sec_out.status.success()
        {
            let sec_txt = String::from_utf8_lossy(&sec_out.stdout);
            assert!(
                !sec_txt.contains(".tdata") && !sec_txt.contains(".tbss"),
                "{name}: Zero-TLS binary must not contain .tdata/.tbss sections:\n{sec_txt}"
            );
        }
        if let Ok(sym_out) = Command::new("readelf")
            .args(["-Ws"])
            .arg(&rep.output_path)
            .output()
            && sym_out.status.success()
        {
            let sym_txt = String::from_utf8_lossy(&sym_out.stdout);
            let tls_lines: Vec<&str> = sym_txt
                .lines()
                .filter(|line| line.split_whitespace().any(|tok| tok == "TLS"))
                .collect();
            assert!(
                tls_lines.is_empty(),
                "{name}: Zero-TLS binary must not contain any ELF TLS symbols, found:\n{}",
                tls_lines.join("\n")
            );
        }
    }
}

/// (i) OSDCU (Proposal 0004 Phase B) end-to-end verification:
/// - Strict LIFO out-of-stack Drop order across Drop-free intermediate frames;
/// - Uninitialized locals after a suspend point are NOT dropped if cancelled before init;
/// - Move-Exactly-Once across suspend points (`let g = ...; yield#; consume(g); yield#;`);
/// - Loop-scoped Drop locals without re-linking `DropNode` inside the loop;
/// - Nested capturing continuations (`S2 -> S1`) cancelled from `S1` run `S2` Drops before `S1` Drops;
/// - ELF verification: Drop-bearing functions emit FL3 cleanup thunks in `.text.unlikely`,
///   Drop-free functions emit NO FL3 cleanup thunks, ZERO `flurry_cont_is_aborting` calls in user code,
///   and ZERO ELF TLS sections/symbols.
#[test]
fn osdc_lifo_skip_frames_move_once_and_cold_thunk_section_e2e() {
    let source = r#"
use std.prelude.*;

effect yield_a(v: u32, catch k: builtin.Continuation) -> u32;
effect yield_b(v: u32, catch k: builtin.Continuation) -> u32;

struct DropLog {
    id: u64,
    seq: *u64,
    count: *u32,
}

impl Drop for DropLog {
    fn drop(*self) {
        self.seq.*.* = self.seq.*.* * 1000u64 + self.id.*;
        self.count.*.* = self.count.*.* + 1u32;
    }
}

fn consume_drop(g: DropLog) -> u32 {
    g.id.as(u32)
}

-- Drop-free intermediate frame: MUST NOT emit FL3 cleanup thunks!
fn drop_free_middle(seq: *u64, cnt: *u32) -> #[yield_a] u32 {
    inner_with_drop(seq, cnt)# + 1u32
}

fn inner_with_drop(seq: *u64, cnt: *u32) -> #[yield_a] u32 {
    let _in = DropLog { id: 2u64, seq: seq, count: cnt };
    let v = yield_a(20u32)#;
    v
}

fn outer_with_drop(seq: *u64, cnt: *u32) -> #[yield_a] u32 {
    let _out = DropLog { id: 1u64, seq: seq, count: cnt };
    drop_free_middle(seq, cnt)#
}

fn late_init_worker(seq: *u64, cnt: *u32) -> #[yield_a] u32 {
    let a = yield_a(1u32)#;
    let _late = DropLog { id: 3u64, seq: seq, count: cnt };
    let b = yield_a(2u32)#;
    a + b
}

fn move_once_worker(seq: *u64, cnt: *u32) -> #[yield_a] u32 {
    let g = DropLog { id: 4u64, seq: seq, count: cnt };
    let a = yield_a(1u32)#;
    let id = consume_drop(g);
    let b = yield_a(2u32)#;
    a + b + id
}

fn loop_drop_worker(seq: *u64, cnt: *u32) -> #[yield_a] u32 {
    var i: u32 = 0u32;
    while i < 3u32 {
        let _iter_g = DropLog { id: 100u64 + i.as(u64), seq: seq, count: cnt };
        let _ = yield_a(i)#;
        i = i + 1u32;
    }
    i
}

fn nested_inner(seq: *u64, cnt: *u32) -> #[yield_a, yield_b] u32 {
    let _s2 = DropLog { id: 20u64, seq: seq, count: cnt };
    let _ = yield_a(99u32)#;
    0u32
}

fn nested_outer(seq: *u64, cnt: *u32) -> #[yield_a] u32 {
    let _s1 = DropLog { id: 10u64, seq: seq, count: cnt };
    nested_inner(seq, cnt)# {
        yield_b(v, _k) => { resume (v); },
    }
}

pub fn main() -> i32 {
    var seq: u64 = 0u64;
    var cnt: u32 = 0u32;

    -- 1. Skip Drop-free middle frame: cancel inside inner -> must drop [2, 1] LIFO (seq == 2001)!
    let r1 = outer_with_drop(seq.ref, cnt.ref)# {
        yield_a(_v, _k) => 11u32,
    };
    if r1 != 11u32 or cnt != 2u32 or seq != 2001u64 {
        return 1i32;
    }

    -- 2a. Late init cancelled BEFORE init -> 0 drops!
    seq = 0u64;
    cnt = 0u32;
    let _ = late_init_worker(seq.ref, cnt.ref)# {
        yield_a(v, _k) => v,
    };
    if cnt != 0u32 or seq != 0u64 {
        return 2i32;
    }

    -- 2b. Late init resumed past init, cancelled at 2nd yield -> drops [3]!
    seq = 0u64;
    cnt = 0u32;
    let _ = late_init_worker(seq.ref, cnt.ref)# {
        yield_a(v, _k) => {
            if v == 1u32 {
                resume (10u32);
            } else {
                77u32
            }
        },
    };
    if cnt != 1u32 or seq != 3u64 {
        return 3i32;
    }

    -- 3a. Move-Exactly-Once cancelled BEFORE move -> drops [4] once!
    seq = 0u64;
    cnt = 0u32;
    let _ = move_once_worker(seq.ref, cnt.ref)# {
        yield_a(_v, _k) => 0u32,
    };
    if cnt != 1u32 or seq != 4u64 {
        return 4i32;
    }

    -- 3b. Move-Exactly-Once resumed past `consume_drop(g)`, cancelled at 2nd yield:
    --     `g` was dropped ONCE inside `consume_drop(g)` and MUST NOT double-drop on cancel!
    seq = 0u64;
    cnt = 0u32;
    let _ = move_once_worker(seq.ref, cnt.ref)# {
        yield_a(v, _k) => {
            if v == 1u32 {
                resume (10u32);
            } else {
                88u32
            }
        },
    };
    if cnt != 1u32 or seq != 4u64 {
        return 5i32;
    }

    -- 4. Loop local Drop: iter 0 resumes & drops 100 normally; iter 1 cancels & drops 101 via OSDCU!
    seq = 0u64;
    cnt = 0u32;
    let _ = loop_drop_worker(seq.ref, cnt.ref)# {
        yield_a(v, _k) => {
            if v == 0u32 {
                resume (0u32);
            } else {
                55u32
            }
        },
    };
    if cnt != 2u32 or seq != 100101u64 {
        return 6i32;
    }

    -- 5. Nested capturing continuations (S2 -> S1): cancel at S1 drops S2 (20) BEFORE S1 (10)!
    seq = 0u64;
    cnt = 0u32;
    let _ = nested_outer(seq.ref, cnt.ref)# {
        yield_a(_v, _k) => 99u32,
    };
    if cnt != 2u32 or seq != 20010u64 {
        return 7i32;
    }

    0i32
}
"#;

    let proj = TempFcuProject::new("osdc_e2e", source);
    for (name, opt) in [
        ("osdc_e2e_o0", OptimizationLevel::O0),
        ("osdc_e2e_o3", OptimizationLevel::O3),
    ] {
        let rep = proj.build(
            name,
            FcuBuildOptions {
                debug: luna::debug_info::DebugOptions {
                    level: if opt == OptimizationLevel::O0 {
                        luna::debug_info::DebugLevel::Full
                    } else {
                        luna::debug_info::DebugLevel::None
                    },
                    ..Default::default()
                },
                opt_level: opt,
                lto_mode: LtoMode::None,
                jobs: 1,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
        );
        assert_exit_code(&proj.run(name), 0, name);

        // Verify cold thunks are placed in `.text.unlikely` in the compiled user `.flobj`
        // (before `ld`/`lld` merges `.text.*` into `.text` at the cold tail of the executable),
        // Drop-free `drop_free_middle` has NO thunk, user `.flobj` has ZERO `flurry_cont_is_aborting`
        // references, and the final ELF binary has 0 TLS sections/symbols!
        let mut saw_text_unlikely = false;
        for cgu in &rep.codegen.artifacts {
            if cgu.name == "flurry_cont_rt" {
                continue;
            }
            if let Ok(sec_out) = Command::new("readelf")
                .args(["-S"])
                .arg(&cgu.path)
                .output()
                && sec_out.status.success()
            {
                let sec_txt = String::from_utf8_lossy(&sec_out.stdout);
                if sec_txt.contains(".text.unlikely") {
                    saw_text_unlikely = true;
                }
            }
            if let Ok(sym_out) = Command::new("readelf")
                .args(["-Ws"])
                .arg(&cgu.path)
                .output()
                && sym_out.status.success()
            {
                let sym_txt = String::from_utf8_lossy(&sym_out.stdout);
                assert!(
                    !sym_txt.contains("flurry_cont_is_aborting"),
                    "{name}: OSDCU user CGU `{}` must NOT reference `flurry_cont_is_aborting`:\n{sym_txt}",
                    cgu.name
                );
            }
        }
        assert!(
            saw_text_unlikely,
            "{name}: compiled user `.flobj` must emit `.text.unlikely` section for cold Drop thunks"
        );
        if let Ok(sec_out) = Command::new("readelf")
            .args(["-S"])
            .arg(&rep.output_path)
            .output()
            && sec_out.status.success()
        {
            let sec_txt = String::from_utf8_lossy(&sec_out.stdout);
            assert!(
                !sec_txt.contains(".tdata") && !sec_txt.contains(".tbss"),
                "{name}: OSDCU binary must not contain .tdata/.tbss sections:\n{sec_txt}"
            );
        }
        if let Ok(sym_out) = Command::new("readelf")
            .args(["-Ws"])
            .arg(&rep.output_path)
            .output()
            && sym_out.status.success()
        {
            let sym_txt = String::from_utf8_lossy(&sym_out.stdout);
            let decoded: Vec<_> = sym_txt
                .lines()
                .filter_map(|line| fcu_iir::fl3::decode(line.split_whitespace().last()?).ok())
                .collect();
            assert!(
                decoded.iter().any(|s| s.role == "thunk"),
                "{name}: no FL3 cleanup thunk"
            );
            assert!(
                !decoded
                    .iter()
                    .any(|s| s.name.contains("drop_free_middle") && s.role == "thunk"),
                "{name}: drop-free frame must not emit an OSDCU drop thunk"
            );
            if opt == OptimizationLevel::O0 {
                assert!(
                    decoded.iter().any(|s| s.role == "effect"),
                    "missing lifted handler"
                );
            }
            let tls_lines: Vec<&str> = sym_txt
                .lines()
                .filter(|line| line.split_whitespace().any(|tok| tok == "TLS"))
                .collect();
            assert!(
                tls_lines.is_empty(),
                "{name}: OSDCU binary must not contain any ELF TLS symbols, found:\n{}",
                tls_lines.join("\n")
            );
        }
    }
}

/// (j) Low-level OSDCU runtime invariants (Proposal 0004 Phase B):
/// 1. `CBarrierNode` on the drop chain triggers a deterministic hardware trap when abandoned;
/// 2. `flurry_abort_enter` unwinds `DropNode`s directly on outer stack `S0` (NOT frozen stack `S`)
///    and delivers the payload to `flurry_cap_run`;
/// 3. Double-Abort (`flurry_abort_enter` called inside a `DropNode` thunk during an active abort)
///    triggers an immediate deterministic hardware trap!
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
#[test]
fn osdc_c_barrier_and_double_abort_deterministic_traps_native() {
    let dir = scratch::TempDir::new("osdc-traps");
    let cache_dir = dir.join("cache");
    let disk_cache = CguDiskCache::new(&cache_dir);

    let cfg = FcuCodegenConfig::fast_debug(1);
    let engine = LlvmBuilderEngine::load_for_toolchain(&cfg.toolchain).unwrap();
    let triple = engine.default_target_triple().unwrap();
    let target = engine.probe_layout(&triple).unwrap();

    let rt_art = compile_continuation_runtime_cgu(
        engine,
        &target,
        None,
        None,
        OptimizationLevel::O0,
        true,
        &disk_cache,
        fcu::CguId(0),
    )
    .unwrap();

    let build_and_run = |name: &str, emit_mod: &dyn Fn(&mut LlvmCapiBuilderSink)| -> Output {
        let opts = LlvmBuilderOptions::new(target.clone(), OptimizationLevel::O0, LtoMode::None);
        let mut sink = LlvmCapiBuilderSink::new(engine, opts);
        sink.begin_module(name, &target.triple);
        emit_mod(&mut sink);
        sink.end_module();
        let bytes = sink.emit_artifact(CguArtifactKind::Flobj).unwrap();
        let obj_path = dir.join(format!("{name}.flobj"));
        fs::write(&obj_path, &bytes).unwrap();
        let exe_path = dir.join(name);
        link_cgu_artifacts(
            &[obj_path, rt_art.path.clone()],
            &exe_path,
            LinkOutputKind::Executable,
            &cfg,
            &cache_dir,
        )
        .unwrap();
        Command::new(&exe_path).output().unwrap()
    };

    // 1. CBarrierNode trap: pushing a CBarrierNode inside `flurry_osdc_unwind` MUST trap!
    let cb_out = build_and_run("osdc_c_barrier_trap", &|sink| {
        let void_ty = sink.define_type(LlvmTypeDesc::Void);
        let i8_ty = sink.define_type(LlvmTypeDesc::Int(8));
        let i32_ty = sink.define_type(LlvmTypeDesc::Int(32));
        let i64_ty = sink.define_type(LlvmTypeDesc::Int(64));
        let ptr_ty = sink.define_type(LlvmTypeDesc::Ptr);
        let ctx_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![
                ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty, i64_ty, i64_ty, i8_ty, i8_ty, i32_ty,
                ptr_ty, ptr_ty,
            ],
            packed: false,
        });
        let node_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![ptr_ty, ptr_ty, ptr_ty, i32_ty, i32_ty],
            packed: false,
        });
        let ctx_init = sink.declare_external_fn("flurry_ctx_init", CallConv::C, &[ptr_ty, ptr_ty], void_ty);
        let cb_push = sink.declare_external_fn("flurry_c_barrier_push", CallConv::C, &[ptr_ty, ptr_ty], void_ty);
        let unwind = sink.declare_external_fn("flurry_osdc_unwind", CallConv::C, &[ptr_ty, ptr_ty, ptr_ty], void_ty);

        let main_fn = sink.define_fn("main", CallConv::C, &[], i32_ty);
        let entry = sink.append_block(main_fn, "entry");
        sink.position_at_end(entry);
        let ctx = sink.build_alloca(ctx_ty, "ctx");
        let barrier = sink.build_alloca(node_ty, "barrier");
        let null_p = sink.const_null(ptr_ty);
        let _ = sink.build_call(ctx_init, &[ctx, null_p], void_ty, "");
        let _ = sink.build_call(cb_push, &[ctx, barrier], void_ty, "");
        let dh_p = sink.build_struct_gep(ctx_ty, ctx, 10, "dh_p");
        let head = sink.build_load(ptr_ty, dh_p, "head");
        let _ = sink.build_call(unwind, &[ctx, head, null_p], void_ty, "");
        let z = sink.const_int(i32_ty, 0, false);
        sink.build_ret(z);
    });
    assert!(
        !cb_out.status.success(),
        "CBarrierNode encounter during OSDCU unwind MUST trap, got status={:?}",
        cb_out.status
    );

    // 2a. New Abort on pooled stack S unwinds DropNode on outer stack S0 and returns payload!
    let ab_ok_out = build_and_run("osdc_new_abort_s0_unwind", &|sink| {
        let void_ty = sink.define_type(LlvmTypeDesc::Void);
        let i8_ty = sink.define_type(LlvmTypeDesc::Int(8));
        let i32_ty = sink.define_type(LlvmTypeDesc::Int(32));
        let i64_ty = sink.define_type(LlvmTypeDesc::Int(64));
        let ptr_ty = sink.define_type(LlvmTypeDesc::Ptr);
        let ctx_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![
                ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty, i64_ty, i64_ty, i8_ty, i8_ty, i32_ty,
                ptr_ty, ptr_ty,
            ],
            packed: false,
        });
        let node_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![ptr_ty, ptr_ty, ptr_ty, i32_ty, i32_ty],
            packed: false,
        });
        let ab_enter = sink.declare_external_fn("flurry_abort_enter", CallConv::C, &[ptr_ty, ptr_ty], void_ty);
        let cap_run = sink.declare_external_fn(
            "flurry_cap_run",
            CallConv::C,
            &[ptr_ty, ptr_ty, ptr_ty, i64_ty, ptr_ty],
            ptr_ty,
        );

        // Cold Drop thunk: writes `live_state` into `*frame_ptr` and verifies `state_flags & 4 != 0`.
        let thunk_fn = sink.define_fn("test_ab_thunk", CallConv::Cold, &[ptr_ty, i32_ty, ptr_ty], void_ty);
        let t_bb = sink.append_block(thunk_fn, "entry");
        sink.position_at_end(t_bb);
        let fp = sink.fn_param(thunk_fn, 0);
        let ls = sink.fn_param(thunk_fn, 1);
        let root = sink.fn_param(thunk_fn, 2);
        let sf_p = sink.build_struct_gep(ctx_ty, root, 9, "sf_p");
        let sf = sink.build_load(i32_ty, sf_p, "sf");
        let sum = sink.build_int_binop(body_ir::IntegerOp::Add, ls, sf, "sum");
        sink.build_store(sum, fp);
        sink.build_ret_void();

        // Body running on pooled stack S: pushes DropNode with live_state=7, then calls flurry_abort_enter!
        let body_fn = sink.define_fn("test_ab_body", CallConv::C, &[ptr_ty, ptr_ty, ptr_ty], ptr_ty);
        let b_bb = sink.append_block(body_fn, "entry");
        sink.position_at_end(b_bb);
        let env_p = sink.fn_param(body_fn, 0);
        let inner_ctx = sink.fn_param(body_fn, 2);
        let dnode = sink.build_alloca(node_ty, "dnode");
        let root = sink.build_load(ptr_ty, inner_ctx, "root");
        let dh_p = sink.build_struct_gep(ctx_ty, root, 10, "dh_p");
        let prev = sink.build_load(ptr_ty, dh_p, "prev");
        let f0 = sink.build_struct_gep(node_ty, dnode, 0, "f0");
        sink.build_store(prev, f0);
        let f1 = sink.build_struct_gep(node_ty, dnode, 1, "f1");
        let th_p = sink.fn_ptr_val(thunk_fn);
        sink.build_store(th_p, f1);
        let f2 = sink.build_struct_gep(node_ty, dnode, 2, "f2");
        sink.build_store(env_p, f2);
        let f3 = sink.build_struct_gep(node_ty, dnode, 3, "f3");
        let ls7 = sink.const_int(i32_ty, 7, false);
        sink.build_store(ls7, f3);
        let f4 = sink.build_struct_gep(node_ty, dnode, 4, "f4");
        let z32 = sink.const_int(i32_ty, 0, false);
        sink.build_store(z32, f4);
        sink.build_store(dnode, dh_p);
        let pay_i = sink.const_int(i64_ty, 0x42, false);
        let pay_p = sink.build_int_to_ptr(pay_i, ptr_ty, "pay");
        let _ = sink.build_call(ab_enter, &[inner_ctx, pay_p], void_ty, "");
        let null_p = sink.const_null(ptr_ty);
        sink.build_ret(null_p);

        let main_fn = sink.define_fn("main", CallConv::C, &[], i32_ty);
        let entry = sink.append_block(main_fn, "entry");
        sink.position_at_end(entry);
        let out_slot = sink.build_alloca(i32_ty, "out_slot");
        let z32 = sink.const_int(i32_ty, 0, false);
        sink.build_store(z32, out_slot);
        let null_p = sink.const_null(ptr_ty);
        let z64 = sink.const_int(i64_ty, 0, false);
        let bf = sink.fn_ptr_val(body_fn);
        let ctrl = sink.build_call(cap_run, &[bf, out_slot, null_p, z64, null_p], ptr_ty, "ctrl");
        let ctrl_i = sink.build_ptr_to_int(ctrl, i64_ty, "ctrl_i");
        let expect_ctrl = sink.const_int(i64_ty, 0x42, false);
        let c_ok = sink.build_icmp(LlvmCmpPred::Eq, ctrl_i, expect_ctrl, "c_ok");
        let got = sink.build_load(i32_ty, out_slot, "got");
        // Expect `live_state(7) + STATE_UNWINDING_ABORT(4) == 11`.
        let expect_got = sink.const_int(i32_ty, 11, false);
        let g_ok = sink.build_icmp(LlvmCmpPred::Eq, got, expect_got, "g_ok");
        let both = sink.build_and(c_ok, g_ok, "both");
        let r_ok = sink.const_int(i32_ty, 0, false);
        let r_bad = sink.const_int(i32_ty, 1, false);
        let rc = sink.build_select(both, r_ok, r_bad, "rc");
        sink.build_ret(rc);
    });
    assert_exit_code(&ab_ok_out, 0, "osdc_new_abort_s0_unwind");

    // 2b. Double-Abort trap: calling `flurry_abort_enter` from inside a Drop thunk during
    //     active abort unwinding MUST trap immediately!
    let dbl_out = build_and_run("osdc_double_abort_trap", &|sink| {
        let void_ty = sink.define_type(LlvmTypeDesc::Void);
        let i8_ty = sink.define_type(LlvmTypeDesc::Int(8));
        let i32_ty = sink.define_type(LlvmTypeDesc::Int(32));
        let i64_ty = sink.define_type(LlvmTypeDesc::Int(64));
        let ptr_ty = sink.define_type(LlvmTypeDesc::Ptr);
        let ctx_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![
                ptr_ty, ptr_ty, ptr_ty, ptr_ty, ptr_ty, i64_ty, i64_ty, i8_ty, i8_ty, i32_ty,
                ptr_ty, ptr_ty,
            ],
            packed: false,
        });
        let node_ty = sink.define_type(LlvmTypeDesc::Struct {
            fields: vec![ptr_ty, ptr_ty, ptr_ty, i32_ty, i32_ty],
            packed: false,
        });
        let ab_enter = sink.declare_external_fn("flurry_abort_enter", CallConv::C, &[ptr_ty, ptr_ty], void_ty);
        let cap_run = sink.declare_external_fn(
            "flurry_cap_run",
            CallConv::C,
            &[ptr_ty, ptr_ty, ptr_ty, i64_ty, ptr_ty],
            ptr_ty,
        );

        let dbl_thunk = sink.define_fn("test_dbl_thunk", CallConv::Cold, &[ptr_ty, i32_ty, ptr_ty], void_ty);
        let t_bb = sink.append_block(dbl_thunk, "entry");
        sink.position_at_end(t_bb);
        let root = sink.fn_param(dbl_thunk, 2);
        let null_p = sink.const_null(ptr_ty);
        let _ = sink.build_call(ab_enter, &[root, null_p], void_ty, "");
        sink.build_ret_void();

        let body_fn = sink.define_fn("test_dbl_body", CallConv::C, &[ptr_ty, ptr_ty, ptr_ty], ptr_ty);
        let b_bb = sink.append_block(body_fn, "entry");
        sink.position_at_end(b_bb);
        let inner_ctx = sink.fn_param(body_fn, 2);
        let dnode = sink.build_alloca(node_ty, "dnode");
        let root = sink.build_load(ptr_ty, inner_ctx, "root");
        let dh_p = sink.build_struct_gep(ctx_ty, root, 10, "dh_p");
        let prev = sink.build_load(ptr_ty, dh_p, "prev");
        let f0 = sink.build_struct_gep(node_ty, dnode, 0, "f0");
        sink.build_store(prev, f0);
        let f1 = sink.build_struct_gep(node_ty, dnode, 1, "f1");
        let th_p = sink.fn_ptr_val(dbl_thunk);
        sink.build_store(th_p, f1);
        let f2 = sink.build_struct_gep(node_ty, dnode, 2, "f2");
        let null_p = sink.const_null(ptr_ty);
        sink.build_store(null_p, f2);
        let f3 = sink.build_struct_gep(node_ty, dnode, 3, "f3");
        let ls1 = sink.const_int(i32_ty, 1, false);
        sink.build_store(ls1, f3);
        let f4 = sink.build_struct_gep(node_ty, dnode, 4, "f4");
        let z32 = sink.const_int(i32_ty, 0, false);
        sink.build_store(z32, f4);
        sink.build_store(dnode, dh_p);
        let _ = sink.build_call(ab_enter, &[inner_ctx, null_p], void_ty, "");
        sink.build_ret(null_p);

        let main_fn = sink.define_fn("main", CallConv::C, &[], i32_ty);
        let entry = sink.append_block(main_fn, "entry");
        sink.position_at_end(entry);
        let null_p = sink.const_null(ptr_ty);
        let z64 = sink.const_int(i64_ty, 0, false);
        let bf = sink.fn_ptr_val(body_fn);
        let _ = sink.build_call(cap_run, &[bf, null_p, null_p, z64, null_p], ptr_ty, "ctrl");
        let z32 = sink.const_int(i32_ty, 0, false);
        sink.build_ret(z32);
    });
    assert!(
        !dbl_out.status.success(),
        "Double-Abort inside Drop thunk MUST trap immediately, got status={:?}",
        dbl_out.status
    );
}

/// (k) Proposal 0004 Phase C: end-to-end `bounded_stack_bytes` reflection & compile-time
/// stack-bound certification gate (`meta.runtime.bounded_stack_bytes`, `bounded_stack_bytes_for`,
/// `verify_bounded_stack_bytes`, `require_bounded_stack_bytes`):
/// - Capturing coroutine with `yield_val#` + OSDCU `Drop` guard stays bounded (`<= 512B`) because
///   `perform` truncates at the delimited boundary and OSDCU runs `Drop` on `S0`;
/// - Large-frame coroutine (`> 512B`, `<= 2048B`) passes 2048B and fails `require_bounded_stack_bytes(..., 512)`;
/// - Recursive coroutine returns `null` and fails `require_bounded_stack_bytes(..., 65536)`.
#[test]
fn bounded_stack_bytes_reflection_and_compile_time_gate_e2e() {
    let ok_source = r#"
use std.prelude.*;
use std.runtime.{
    BoundedStackPool,
    bounded_stack_bytes_for,
    require_bounded_stack_bytes,
    verify_bounded_stack_bytes,
};

effect yield_val(v: u32, catch k: builtin.Continuation) -> u32;

struct TinyGuard {
    counter: *u32,
}

impl Drop for TinyGuard {
    fn drop(*self) {
        var scratch = [0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64];
        scratch[0].* = self.counter.*.*.as(u64);
        self.counter.*.* = (scratch[0].* + 1u64).as(u32);
    }
}

fn small_coro(p: *u32) -> #[yield_val] u32 {
    let _g = TinyGuard { counter: p };
    let a = yield_val(10u32)#;
    a + 1u32
}

struct Chunk64 {
    x0: u64, x1: u64, x2: u64, x3: u64,
    x4: u64, x5: u64, x6: u64, x7: u64,
}

struct Chunk256 {
    c0: Chunk64, c1: Chunk64, c2: Chunk64, c3: Chunk64,
}

struct BigBuf {
    a: Chunk256,
    b: Chunk256,
    c: Chunk256,
}

fn make_chunk64(s: u64) -> Chunk64 {
    Chunk64 { x0: s, x1: s, x2: s, x3: s, x4: s, x5: s, x6: s, x7: s }
}

fn make_chunk256(s: u64) -> Chunk256 {
    Chunk256 {
        c0: make_chunk64(s),
        c1: make_chunk64(s),
        c2: make_chunk64(s),
        c3: make_chunk64(s),
    }
}

fn big_coro(seed: u64) -> #[yield_val] u32 {
    let buf = BigBuf {
        a: make_chunk256(seed),
        b: make_chunk256(seed),
        c: make_chunk256(seed),
    };
    let v = yield_val(buf.a.c0.x0.as(u32))#;
    v + buf.b.c0.x0.as(u32) + buf.c.c0.x0.as(u32)
}

fn rec_coro(n: u32) -> #[yield_val] u32 {
    if n == 0u32 {
        yield_val(0u32)#
    } else {
        rec_coro(n - 1u32)# + 1u32
    }
}

const SMALL_BYTES: usize = require_bounded_stack_bytes(small_coro, 512usize);
const SMALL_OK: bool = verify_bounded_stack_bytes(small_coro, 512usize);
const BIG_FITS_512: bool = verify_bounded_stack_bytes(big_coro, 512usize);
const BIG_FITS_2048: bool = verify_bounded_stack_bytes(big_coro, 2048usize);
const REC_IS_NULL: bool = bounded_stack_bytes_for(rec_coro) match {
    _? => false,
    null => true,
};
const REC_FITS: bool = verify_bounded_stack_bytes(rec_coro, 65536usize);

pub fn main() -> i32 {
    if SMALL_BYTES == 0usize or SMALL_BYTES > 512usize {
        return 1i32;
    }
    if not SMALL_OK or BIG_FITS_512 or not BIG_FITS_2048 or not REC_IS_NULL or REC_FITS {
        return 2i32;
    }
    var drops: u32 = 0u32;
    var pool = unsafe { BoundedStackPool<1024usize>.new(4usize) }! { _ => abort() };
    let res = (small_coro(drops.ref)# {
        yield_val(v, _k) => { resume (v + 5u32); },
    }).use(pool.ref);
    if res != 16u32 or drops != 1u32 or pool.ref.active_slots() != 0usize {
        return 3i32;
    }
    0i32
}
"#;

    let proj = TempFcuProject::new("bounded_stack_ok", ok_source);
    let _rep = proj.build(
        "bounded_stack_ok_o3",
        FcuBuildOptions {
            opt_level: OptimizationLevel::O3,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    );
    assert_exit_code(&proj.run("bounded_stack_ok_o3"), 0, "bounded_stack_ok_o3");

    // The bound excludes TinyGuard.drop only when the generated normal
    // exit really hands the cleanup to S0, including a live glue address.
    let ir = luna::fcu_driver::emit_artifact_path_fcu(
        &proj.entry_file(),
        &TempFcuProject::sysroot(),
        &proj.cache_dir,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        luna::host::fcu_codegen::SingleModuleArtifact::LlvmIr,
    )
    .expect("emit root cleanup path");
    let ir = String::from_utf8(ir).unwrap();
    assert!(
        ir.split("define ").any(|function| {
            function
                .lines()
                .next()
                .is_some_and(|line| line.contains("small_coro"))
                && function.lines().any(|line| {
                    line.contains("call void @flurry_cont_drop_on_root(")
                        && line.split('@').skip(1).any(|tail| {
                            let sym = tail
                                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                                .next()
                                .unwrap_or_default();
                            fcu_iir::fl3::decode(sym).is_ok_and(|d| d.role == "drop")
                        })
                })
        }),
        "small_coro must hand off its ordinary destructor"
    );

    // Negative gate 1: `require_bounded_stack_bytes(big_coro, 512)` MUST fail at compile time!
    let reject_small = r#"
use std.prelude.*;
use std.runtime.require_bounded_stack_bytes;

effect yield_val(v: u32, catch k: builtin.Continuation) -> u32;

struct Chunk64 {
    x0: u64, x1: u64, x2: u64, x3: u64,
    x4: u64, x5: u64, x6: u64, x7: u64,
}

struct Chunk256 {
    c0: Chunk64, c1: Chunk64, c2: Chunk64, c3: Chunk64,
}

struct BigBuf {
    a: Chunk256,
    b: Chunk256,
    c: Chunk256,
}

fn make_chunk64(s: u64) -> Chunk64 {
    Chunk64 { x0: s, x1: s, x2: s, x3: s, x4: s, x5: s, x6: s, x7: s }
}

fn make_chunk256(s: u64) -> Chunk256 {
    Chunk256 {
        c0: make_chunk64(s),
        c1: make_chunk64(s),
        c2: make_chunk64(s),
        c3: make_chunk64(s),
    }
}

fn big_coro(seed: u64) -> #[yield_val] u32 {
    let buf = BigBuf {
        a: make_chunk256(seed),
        b: make_chunk256(seed),
        c: make_chunk256(seed),
    };
    let v = yield_val(buf.a.c0.x0.as(u32))#;
    v + buf.b.c0.x0.as(u32) + buf.c.c0.x0.as(u32)
}

const BAD: usize = require_bounded_stack_bytes(big_coro, 512usize);

pub fn main() -> i32 {
    BAD.as(i32)
}
"#;
    let proj_rej1 = TempFcuProject::new("bounded_stack_rej_small", reject_small);
    let err1 = build_path_fcu(
        &proj_rej1.entry_file(),
        &TempFcuProject::sysroot(),
        &proj_rej1.cache_dir,
        &proj_rej1.root.join("rej1"),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .expect_err("require_bounded_stack_bytes(big_coro, 512) must fail at compile time");
    assert!(
        err1.contains("smaller than statically bounded"),
        "expected stack-bound overflow diagnostic, got:\n{err1}"
    );

    // Negative gate 2: recursive coroutine MUST fail `require_bounded_stack_bytes`!
    let reject_rec = r#"
use std.prelude.*;
use std.runtime.require_bounded_stack_bytes;

effect yield_val(v: u32, catch k: builtin.Continuation) -> u32;

fn rec_coro(n: u32) -> #[yield_val] u32 {
    if n == 0u32 {
        yield_val(0u32)#
    } else {
        rec_coro(n - 1u32)# + 1u32
    }
}

const BAD: usize = require_bounded_stack_bytes(rec_coro, 65536usize);

pub fn main() -> i32 {
    BAD.as(i32)
}
"#;
    let proj_rej2 = TempFcuProject::new("bounded_stack_rej_rec", reject_rec);
    let err2 = build_path_fcu(
        &proj_rej2.entry_file(),
        &TempFcuProject::sysroot(),
        &proj_rej2.cache_dir,
        &proj_rej2.root.join("rej2"),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .expect_err("require_bounded_stack_bytes(rec_coro, 65536) must fail at compile time");
    assert!(
        err2.contains("unbounded"),
        "expected unbounded stack diagnostic, got:\n{err2}"
    );
}

/// (l) Proposal 0004 Phase C: **1,000,000 (1M) simultaneously suspended lightweight coroutines**
/// backed by contiguous-slab Zero-TLS `BoundedStackPool<1024usize>`!
/// Verifies:
/// - Compile-time `require_bounded_stack_bytes(tiny_coro, 1024usize)` certification;
/// - 1,000,000 live suspended coroutines simultaneously resident (`pool.active_slots() == 1_000_000`);
/// - Process VMA count from `/proc/self/maps` strictly `< 128` (zero per-stack `mprotect`, bypassing
///   Linux's 65530 `vm.max_map_count` wall!);
/// - 500,000 resumed to completion (checksum verified) + 500,000 cancelled via OSDCU `abort_raw()`
///   with zero stack leaks (`pool.active_slots() == 0`) and zero ELF TLS symbols!
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
#[test]
fn one_million_concurrent_bounded_stack_pool_coroutines_e2e() {
    let source = r#"
use std.prelude.*;
use std.collections.Vec;
use std.fs;
use std.runtime.{BoundedStackPool, require_bounded_stack_bytes};

effect pause_u32(v: u32, catch k: builtin.Continuation) -> u32;

enum CoroState {
    done(u32),
    suspended(builtin.Continuation),
}

fn addr_of(p: *T) -> usize where T {
    unsafe { builtin.mem.ptr_addr(p) }
}

fn tiny_coro(id: u32) -> #[pause_u32] CoroState {
    let delta = pause_u32(id)#;
    CoroState.done(id + delta)
}

const CERTIFIED_STACK: usize = require_bounded_stack_bytes(tiny_coro, 1024usize);

fn spawn_one(pool: *BoundedStackPool<1024usize>, id: u32) -> CoroState {
    (tiny_coro(id)# {
        pause_u32(_v, k) => CoroState.suspended(k),
    }).use(pool)
}

fn count_vmas() -> usize {
    let raw = fs.read("/proc/self/maps") match {
        v! => v,
        error _ => return 999999usize,
    };
    let bytes = raw.ref.as_slice();
    var lines: usize = 0usize;
    var i: usize = 0usize;
    while i < bytes.len() {
        if bytes[i].* == 10u8 {
            lines = lines + 1usize;
        }
        i = i + 1usize;
    }
    lines
}

pub fn main() -> i32 {
    if CERTIFIED_STACK == 0usize or CERTIFIED_STACK > 1024usize {
        return 1i32;
    }

    let total: usize = 1000000usize;
    -- 65536 slots * 1024B = 64 MiB per contiguous slab -> 16 slabs for 1,000,000 coroutines!
    var pool = unsafe { BoundedStackPool<1024usize>.new(65536usize) }! { _ => abort() };
    var coros = Vec<builtin.Continuation>.with_capacity(total);

    -- 1. Spawn and suspend ALL 1,000,000 coroutines simultaneously!
    var i: usize = 0usize;
    while i < total {
        let st = spawn_one(pool.ref, i.as(u32));
        st match {
            CoroState.suspended(k) => {
                coros.ref.push(k);
            },
            CoroState.done(_) => return 2i32,
        };
        i = i + 1usize;
    }

    if pool.ref.active_slots() != total {
        return 3i32;
    }

    -- 2. Verify Linux VMA count while ALL 1,000,000 coroutines are live is strictly < 128!
    let vmas = count_vmas();
    if vmas == 0usize or vmas >= 128usize {
        return 4i32;
    }

    -- 3. Resume 500,000 coroutines to completion and OSDCU-cancel the other 500,000!
    var checksum: u64 = 0u64;
    var expected_sum: u64 = 0u64;
    var idx: usize = total;
    while idx > 0usize {
        idx = idx - 1usize;
        let k_opt = coros.ref.pop();
        k_opt match {
            k? => {
                if (idx % 2usize) == 0usize {
                    var arg: u32 = 1u32;
                    var out = CoroState.done(0u32);
                    let _ = unsafe { k.resume_raw(addr_of(arg.ref), addr_of(out.ref)) };
                    out match {
                        CoroState.done(v) => {
                            checksum = checksum + v.as(u64);
                            expected_sum = expected_sum + idx.as(u64) + 1u64;
                        },
                        CoroState.suspended(rem) => {
                            unsafe { rem.abort_raw(); }
                            return 5i32;
                        },
                    };
                } else {
                    unsafe { k.abort_raw(); }
                }
            },
            null => return 6i32,
        };
    }

    if checksum != expected_sum {
        return 7i32;
    }
    if pool.ref.active_slots() != 0usize {
        return 8i32;
    }
    0i32
}
"#;

    let proj = TempFcuProject::new("one_million_coros", source);
    let rep = proj.build(
        "one_million_coros_o3",
        FcuBuildOptions {
            opt_level: OptimizationLevel::O3,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    );
    assert_exit_code(&proj.run("one_million_coros_o3"), 0, "one_million_coros_o3");

    // Verify 0 ELF TLS sections and 0 ELF TLS symbols even in the 1M-concurrency binary!
    if let Ok(sec_out) = Command::new("readelf")
        .args(["-S"])
        .arg(&rep.output_path)
        .output()
        && sec_out.status.success()
    {
        let sec_txt = String::from_utf8_lossy(&sec_out.stdout);
        assert!(
            !sec_txt.contains(".tdata") && !sec_txt.contains(".tbss"),
            "1M binary must not contain .tdata/.tbss sections:\n{sec_txt}"
        );
    }
    if let Ok(sym_out) = Command::new("readelf")
        .args(["-Ws"])
        .arg(&rep.output_path)
        .output()
        && sym_out.status.success()
    {
        let sym_txt = String::from_utf8_lossy(&sym_out.stdout);
        let tls_lines: Vec<&str> = sym_txt
            .lines()
            .filter(|line| line.split_whitespace().any(|tok| tok == "TLS"))
            .collect();
        assert!(
            tls_lines.is_empty(),
            "1M binary must not contain any ELF TLS symbols, found:\n{}",
            tls_lines.join("\n")
        );
    }
}

#[allow(dead_code)]
fn _keep_path_import(_: &Path) {}

#[test]
fn pool_guard_restores_before_drop_on_local_and_nonlocal_exit() {
    use luna::fcu_driver::emit_artifact_path_fcu;
    use luna::host::fcu_codegen::SingleModuleArtifact;
    let proj = TempFcuProject::new(
        "pool-guard",
        r#"
use std.runtime.BoundedStackPool;

fn main() -> i32 {
    var pool = unsafe { BoundedStackPool<65536>.new(1) }! { _ => return 1i32 };
    let n = (if true {
        return 7i32;
    } else { 0i32 }).use(pool);
    n
}
"#,
    );
    let options = || FcuBuildOptions {
        opt_level: OptimizationLevel::O0,
        lto_mode: LtoMode::None,
        jobs: 1,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    let ir = String::from_utf8(
        emit_artifact_path_fcu(
            &proj.entry_file(),
            &TempFcuProject::sysroot(),
            &proj.cache_dir,
            options(),
            SingleModuleArtifact::LlvmIr,
        )
        .expect("valid pool cleanup IR"),
    )
    .unwrap();
    let body = ir
        .split_once("sp_prev = call ptr @flurry_cont_swap_pool")
        .expect("install pool")
        .1
        .split_once("\n}")
        .unwrap()
        .0;
    let early = body
        .split_once("ret i32 7")
        .expect("early exit")
        .0
        .rsplit("\n\n")
        .next()
        .unwrap();
    let restore = early
        .find("call ptr @flurry_cont_swap_pool")
        .expect("restore on return");
    let drop = early
        .match_indices('@')
        .find_map(|(pos, _)| {
            let (sym, _) = early[pos + 1..].split_once('(')?;
            fcu_iir::fl3::decode(sym)
                .is_ok_and(|d| d.role == "drop")
                .then_some(pos)
        })
        .expect("drop pool");
    assert!(restore < drop, "{early}");
    assert_eq!(
        body.matches("call ptr @flurry_cont_swap_pool").count(),
        2,
        "{body}"
    );
    proj.build("pool_exit", options());
    assert_exit_code(&proj.run("pool_exit"), 7, "early return");
}

#[test]
fn pool_release_preserves_independent_slot_token() {
    let proj = TempFcuProject::new(
        "pool_token",
        r#"
use std.runtime.{BoundedStackPool, StackPool, StackPoolErr, StackSlot}

struct TaggedPool {
    inner: *BoundedStackPool<65536>,
    releases: usize,
    original_token: ?usize,
}

unsafe impl StackPool for TaggedPool {
    fn acquire_stack(*self, min_bytes: usize) -> &self !StackPoolErr StackSlot {
        return error StackPoolErr.PoolExhausted while self.original_token.*.is_some();
        let raw = self.inner.*.as(StackPool).acquire_stack(min_bytes)!;
        unsafe {
            let (base, top, bytes, owner, token) = raw.into_raw_parts();
            self.original_token.* = token;
            StackSlot.from_raw_parts(base, top, bytes, owner, 73usize)
        }
    }

    unsafe fn release_stack(*self, slot: StackSlot) {
        let (base, top, bytes, owner, token) = slot.into_raw_parts();
        if token == 73usize and owner == self.inner.*.as(StackPool).pool_id() {
            self.releases.* = self.releases.* + 1usize;
        }
        let original = self.original_token.*.unwrap();
        self.original_token.* = null;
        let inner = StackSlot.from_raw_parts(base, top, bytes, owner, original);
        self.inner.*.as(StackPool).release_stack(inner);
    }

    fn pool_id(*self) -> u64 {
        self.inner.*.as(StackPool).pool_id()
    }

    fn slot_capacity_bytes(*self) -> ?usize {
        65536usize
    }
}

effect pause(catch k: builtin.Continuation);
fn work() -> #pause u32 {
    pause()#;
    42u32
}

fn main() -> i32 {
    var backing = unsafe { BoundedStackPool<65536>.new(1) }! { _ => return 1i32 };
    var pool = TaggedPool { inner: backing.ref, releases: 0usize, original_token: null };
    let value = (work()# {
        pause(k) => { resume; },
    }).use(pool.ref);
    if value != 42u32 or pool.releases != 1usize or backing.ref.active_slots() != 0usize {
        return 2i32;
    }
    0i32
}
"#,
    );
    for (name, level) in [
        ("token_o0", OptimizationLevel::O0),
        ("token_o2", OptimizationLevel::O2),
    ] {
        proj.build(
            name,
            FcuBuildOptions {
                opt_level: level,
                lto_mode: LtoMode::None,
                jobs: 2,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
        );
        assert_exit_code(&proj.run(name), 0, name);
    }
}

#[test]
fn issue_0330_stack_pool_safety_and_guarded_pool_custom_alloc() {
    // 1. Safe BoundedStackPool<128usize>.new(1usize) MUST fail at compile time (requires unsafe).
    let reject_bounded_new = r#"
use std.runtime.BoundedStackPool;

pub fn main() -> i32 {
    let _pool = BoundedStackPool<128usize>.new(1usize)! {
        _ => return 1i32,
    };
    0i32
}
"#;
    let proj_bnew = TempFcuProject::new("issue_0330_bounded_new", reject_bounded_new);
    let err_bnew = build_path_fcu(
        &proj_bnew.entry_file(),
        &TempFcuProject::sysroot(),
        &proj_bnew.cache_dir,
        &proj_bnew.root.join("bnew"),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .expect_err("safe BoundedStackPool.new must be rejected");
    assert!(
        err_bnew.contains("unsafe"),
        "expected unsafe requirement diagnostic for BoundedStackPool.new, got:\n{err_bnew}"
    );

    // 2. Safe BoundedStackPool<1024usize>.new_default_slab() MUST fail at compile time.
    let reject_bounded_default = r#"
use std.runtime.BoundedStackPool;

pub fn main() -> i32 {
    let _pool = BoundedStackPool<1024usize>.new_default_slab()! {
        _ => return 1i32,
    };
    0i32
}
"#;
    let proj_bdef = TempFcuProject::new("issue_0330_bounded_def", reject_bounded_default);
    let err_bdef = build_path_fcu(
        &proj_bdef.entry_file(),
        &TempFcuProject::sysroot(),
        &proj_bdef.cache_dir,
        &proj_bdef.root.join("bdef"),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .expect_err("safe BoundedStackPool.new_default_slab must be rejected");
    assert!(
        err_bdef.contains("unsafe"),
        "expected unsafe requirement diagnostic for BoundedStackPool.new_default_slab, got:\n{err_bdef}"
    );

    // 3. Safe `impl StackPool` MUST fail at compile time (`StackPool` is an `unsafe trait`).
    let reject_safe_impl = r#"
use std.runtime.{StackPool, StackPoolErr, StackSlot};

struct BogusPool {}

impl StackPool for BogusPool {
    fn acquire_stack(*self, _min_bytes: usize) -> &self !StackPoolErr StackSlot {
        error StackPoolErr.PoolExhausted
    }
    unsafe fn release_stack(*self, _slot: StackSlot) {}
    fn pool_id(*self) -> u64 { 1u64 }
    fn slot_capacity_bytes(*self) -> ?usize { null }
}

pub fn main() -> i32 { 0i32 }
"#;
    let proj_impl = TempFcuProject::new("issue_0330_safe_impl", reject_safe_impl);
    let err_impl = build_path_fcu(
        &proj_impl.entry_file(),
        &TempFcuProject::sysroot(),
        &proj_impl.cache_dir,
        &proj_impl.root.join("safe_impl"),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .expect_err("safe impl StackPool must be rejected");
    assert!(
        err_impl.contains("unsafe"),
        "expected unsafe impl diagnostic for StackPool, got:\n{err_impl}"
    );

    // 4. GuardedStackPool uses the custom allocator for cache metadata.
    // Check an actual stack mapping on Linux, and reject silent fallback
    // to unprotected slots where the OS cannot install a guard page.
    let guarded_custom = r#"
use std.mem.ArenaAllocator;
use std.runtime.{GuardedStackPool, StackPool, StackPoolErr};

pub fn main() -> i32 {
    var arena = ArenaAllocator.with_chunk_size(65536usize)! {
        _ => return 10i32,
    };
    var pool = GuardedStackPool<.A = ArenaAllocator, .allocator = arena.ref>.new(16384usize)! {
        StackPoolErr.GuardPageSetupFailed(_) => return unsupported(),
        _ => return 12i32,
    };
    let slot = pool.ref.as(StackPool).acquire_stack(16384usize)! {
        StackPoolErr.GuardPageSetupFailed(_) => return unsupported(),
        _ => return 14i32,
    };
    let base = slot.base_addr();
    let guard = pool.ref.guard_size_bytes();
    let size = slot.size_bytes();
    let mapped = check_pages(base, guard);
    unsafe { pool.ref.as(StackPool).release_stack(slot); }
    if not mapped or guard == 0usize or size < 16384usize { return 20i32; }
    if pool.ref.active_slots() != 0usize or pool.ref.cached_slots() != 1usize { return 21i32; }
    0i32
}

fn unsupported() -> i32 {
    inline if build.target.is_unix() or build.target.is_windows() { 11i32 } else { 0i32 }
}

fn check_pages(base: usize, guard: usize) -> bool {
    if guard != std.hal.runtime_page_size() or base < guard { return false; }
    inline if build.target.is_linux() {
        let pages = std.fs.read_to_string("/proc/self/maps")! { _ => return false };
        let hidden = std.fmt.format("{format: .hex}-{format: .hex} ---", base - guard, base);
        let usable = std.fmt.format("{format: .hex}-", base);
        pages.contains(hidden.as_str()) and pages.contains(usable.as_str())
    } else {
        build.target.is_unix() or build.target.is_windows()
    }
}
"#;
    let proj_guard = TempFcuProject::new("issue_0330_guarded_custom", guarded_custom);
    for (name, level) in [
        ("guarded_custom_o0", OptimizationLevel::O0),
        ("guarded_custom_o2", OptimizationLevel::O2),
    ] {
        proj_guard.build(
            name,
            FcuBuildOptions {
                opt_level: level,
                lto_mode: LtoMode::None,
                jobs: 2,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
        );
        assert_exit_code(&proj_guard.run(name), 0, name);
    }
}
