//! Exercise the runtime CGU independently of IIR Drop lowering. pthread supplies
//! the actual stack interval for S0. A fastcc glue passes the address of its
//! own alloca to the native observer while all pooled frames are still live.

#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

#[path = "common/scratch.rs"]
mod scratch;

use fcu_iir::{
    CallConv, CguArtifactKind, CguDiskCache, LlvmBuilderSink, LlvmTypeDesc, LtoMode,
    OptimizationLevel,
};
use luna::host::fcu_codegen::{FcuCodegenConfig, LinkOutputKind, link_cgu_artifacts};
use luna::host::fcu_continuations::compile_continuation_runtime_cgu;
use luna::host::llvm_capi_builder::{LlvmBuilderEngine, LlvmBuilderOptions, LlvmCapiBuilderSink};
use scratch::TempDir;
use std::{fs, process::Command};

const DRIVER: &str = r#"
#define _GNU_SOURCE
#include <assert.h>
#include <pthread.h>
#include <stdint.h>
#include <stddef.h>

typedef struct {
    void *root, *active, *ev, *pool, *free_stacks;
    uint64_t free_count, c_depth;
    uint8_t abort_pending, direct_abort;
    uint32_t flags;
    void *drop_head;
    void *ancestor_ev;
} Context;

typedef void *(*Body)(void *, void *, Context *);
typedef void *(*Handler)(void *, void *, void *, void *, void *, uint8_t *, Context *);
extern void flurry_ctx_init(Context *, void *);
extern void flurry_ctx_destroy(Context *);
extern void flurry_cont_drop_on_root(Context *, void *, void *);
extern void *flurry_cap_run_with_handlers(Body, void *, void *, uint64_t, void *, uint64_t, Context *);
extern uint8_t flurry_cont_suspend(Context *, Handler, void *, void *, void *, uint64_t);
extern void *glue_address(void);

static Context root;
static uintptr_t low, high;
static int drops, suspends;
static int on_root(void *p) {
    return (uintptr_t)p >= low && (uintptr_t)p < high;
}

void observe_drop(int *slot, void *glue_frame) {
    assert(on_root(glue_frame));
    assert(!root.active);
    assert(*slot == drops);
    assert(on_root(slot) == (drops == 0 || drops >= 8));
    *slot = -1;
    ++drops;
}

static void drop(Context *ctx, int slot) {
    void *active = root.active, *head = root.drop_head, *ev = root.ev;
    uint64_t cached = root.free_count;
    flurry_cont_drop_on_root(ctx, glue_address(), &slot);
    assert(slot == -1);
    assert(root.active == active && root.drop_head == head && root.ev == ev);
    assert(root.free_count == cached);
}

// One real user suspension in the deepest frame. Its handler runs on the
// parent pooled stack and can request a synchronous destructor itself.
static void *handle(void *env, void *args, void *k, void *y, void *out,
                    uint8_t *resumed, Context *ctx) {
    assert(ctx == &root && k && ++suspends == 1);
    assert(env == &root && *(int *)args == 37);
    drop(ctx, 4);
    *(int *)y = 42;
    *resumed = 1;
    return NULL;
}

static void *body(void *env, void *out, Context *ctx) {
    int depth = *(int *)env;
    assert(!on_root(&depth) && ctx->root == &root && root.active);
    drop(ctx, depth);
    if (depth == 3) {
        int args = 37, result = 0;
        assert(!flurry_cont_suspend(ctx, handle, &root, &args, &result, sizeof(result)));
        assert(result == 42);
    } else {
        int next = depth + 1, child = 0;
        assert(!flurry_cap_run_with_handlers(body, &next, &child, sizeof(child), NULL, 0, ctx));
        assert(child == next);
    }
    drop(ctx, 8 - depth);
    *(int *)out = depth;
    return NULL;
}

int main(void) {
    pthread_attr_t attr;
    void *base;
    size_t size;
    assert(!pthread_getattr_np(pthread_self(), &attr));
    assert(!pthread_attr_getstack(&attr, &base, &size));
    assert(!pthread_attr_destroy(&attr));
    low = (uintptr_t)base;
    high = low + size;
    assert(on_root(&attr));

    flurry_ctx_init(&root, NULL);
    drop(&root, 0);
    int depth = 1, answer = 0;
    assert(!flurry_cap_run_with_handlers(body, &depth, &answer, sizeof(answer), NULL, 0, &root));
    assert(!root.active && !root.drop_head && answer == 1);
    drop(&root, 8);
    drop(NULL, 9);
    assert(suspends == 1 && drops == 10);
    flurry_ctx_destroy(&root);
    return 0;
}
"#;

#[test]
fn synchronous_drops_reach_the_driver_stack_and_return_to_the_exact_frame() {
    let dir = TempDir::new("sync-drop");
    let cache = dir.join("cache");
    let disk = CguDiskCache::new(&cache);
    let cfg = FcuCodegenConfig::fast_debug(1);
    let engine = LlvmBuilderEngine::load_for_toolchain(&cfg.toolchain).unwrap();
    let target = engine
        .probe_layout(&engine.default_target_triple().unwrap())
        .unwrap();

    let c = dir.join("driver.c");
    let driver = dir.join("driver.o");
    fs::write(&c, DRIVER).unwrap();
    let out = Command::new(&cfg.toolchain.linker)
        .args(["-std=c11", "-pthread", "-c"])
        .arg(&c)
        .arg("-o")
        .arg(&driver)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    for level in [OptimizationLevel::O0, OptimizationLevel::O3] {
        let rt = compile_continuation_runtime_cgu(
            engine,
            &target,
            None,
            None,
            level,
            true,
            &disk,
            fcu::CguId(0),
        )
        .unwrap();
        let opts = LlvmBuilderOptions::new(target.clone(), level, LtoMode::None);
        let mut sink = LlvmCapiBuilderSink::new(engine, opts);
        sink.begin_module("sync_drop_glue", &target.triple);
        let void = sink.define_type(LlvmTypeDesc::Void);
        let ptr = sink.define_type(LlvmTypeDesc::Ptr);
        let byte = sink.define_type(LlvmTypeDesc::Int(8));
        let observer = sink.declare_external_fn("observe_drop", CallConv::C, &[ptr, ptr], void);
        let glue = sink.define_fn("probe_drop", CallConv::FlurryFast, &[ptr], void);
        let bb = sink.append_block(glue, "entry");
        sink.position_at_end(bb);
        let slot = sink.fn_param(glue, 0);
        let local = sink.build_alloca(byte, "glue_frame");
        sink.build_call(observer, &[slot, local], void, "");
        sink.build_ret_void();

        let addr = sink.define_fn("glue_address", CallConv::C, &[], ptr);
        let bb = sink.append_block(addr, "entry");
        sink.position_at_end(bb);
        let glue_ptr = sink.fn_ptr_val(glue);
        sink.build_ret(glue_ptr);
        sink.end_module();
        let obj = dir.join("probe.flobj");
        fs::write(&obj, sink.emit_artifact(CguArtifactKind::Flobj).unwrap()).unwrap();
        let exe = dir.join(format!("probe-{level:?}"));
        link_cgu_artifacts(
            &[driver.clone(), obj, rt.path],
            &exe,
            LinkOutputKind::Executable,
            &cfg,
            &cache,
        )
        .unwrap();
        let out = Command::new(&exe).output().unwrap();
        assert!(
            out.status.success(),
            "{level:?}: {}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn debug_codegen_elides_unused_stack_slots_in_outlined_functions() {
    let cfg = FcuCodegenConfig::fast_debug(1);
    let engine = LlvmBuilderEngine::load_for_toolchain(&cfg.toolchain).unwrap();
    let target = engine
        .probe_layout(&engine.default_target_triple().unwrap())
        .unwrap();
    let opts = LlvmBuilderOptions::new(target.clone(), OptimizationLevel::O0, LtoMode::None);
    let mut sink = LlvmCapiBuilderSink::new(engine, opts);
    sink.begin_module("stack_slots", &target.triple);
    let void = sink.define_type(LlvmTypeDesc::Void);
    let ptr = sink.define_type(LlvmTypeDesc::Ptr);
    let byte = sink.define_type(LlvmTypeDesc::Int(8));
    let large = sink.define_type(LlvmTypeDesc::Array {
        elem: byte,
        len: 32768,
    });
    let observe = sink.declare_external_fn("observe", CallConv::C, &[ptr], void);
    let closure = sink.define_fn("outlined", CallConv::FlurryFast, &[], void);
    let entry = sink.append_block(closure, "entry");
    sink.position_at_end(entry);
    sink.build_alloca(large, "unused_outer");
    let live = sink.build_alloca(byte, "live");
    sink.build_call(observe, &[live], void, "");
    sink.build_ret_void();
    sink.end_module();
    assert!(
        sink.print_module_ir_for_inspection()
            .unwrap()
            .contains("32768 x i8")
    );
    sink.emit_artifact(CguArtifactKind::Flobj).unwrap();
    let ir = sink.print_module_ir_for_inspection().unwrap();
    assert!(!ir.contains("32768 x i8"), "{ir}");
    assert!(ir.contains("alloca i8"), "{ir}");
}
