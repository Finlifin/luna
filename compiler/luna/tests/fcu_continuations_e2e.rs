//! Stage 5C-1B End-to-End Native Execution Tests for FCU Pooled-Stack Delimited Continuations
//! (`EffectAbi::Capturing`, `Direct`, `DirectPassing`, `builtin.Continuation`, guard pages,
//! and cached `flurry_cont_rt.flobj` runtime CGU) — ZERO `nir::Package`, ZERO `iir::Package`,
//! ZERO textual `.ll`!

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
    let dir = std::env::temp_dir().join(format!("luna-fcu-rt-lowlevel-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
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
    let oom_out = build_and_run("oom_test", &|sink| {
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

        let task_init =
            sink.declare_external_fn("flurry_task_init", CallConv::C, &[ptr_ty, ptr_ty], void_ty);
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
        sink.build_ret(null_p);

        let dummy_rel = sink.define_fn(
            "dummy_release",
            CallConv::C,
            &[ptr_ty, ptr_ty, i64_ty],
            void_ty,
        );
        let dr_bb = sink.append_block(dummy_rel, "entry");
        sink.position_at_end(dr_bb);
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
        sink.build_store(null_p, f2);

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
        let code = sink.build_select(is_oom, z0, z1, "code");
        sink.build_ret(code);
    });
    assert_exit_code(&oom_out, 0, "custom pool OOM failure sentinel");

    let _ = fs::remove_dir_all(&dir);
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
    var pool = BoundedStackPool<65536usize>.new(4usize)! { _ => abort() };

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

#[allow(dead_code)]
fn _keep_path_import(_: &Path) {}
