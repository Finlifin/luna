//! Wave 3B (`w3-pipeline-proj-vm`) End-to-End Integration Suite (`GAP-00-09`, `CMP-04-02`, `CMP-08-02`):
//! 1. `^attrs.compilation.target_feature(...)` emits LLVM `"target-features"` function attributes.
//! 2. `^attrs.compilation.pipeline` + `__flurry_pipeline_projection` compiler-side dispatch with
//!    genuine compiler-minted sealed `IIR.Func` / `IIR.AccessToken`, read-only IIR inspection
//!    (`symbol`, `param_names`, `param_types`, `return_type`, `op_count`, `block_count`, `body_sexpr`),
//!    custom external artifact emission, and anti-forgery / failure-isolation invariants — with
//!    ZERO GPU/CUDA/WGSL/SPIR-V hardcoding in Tier-1 `compiler/luna`.
//! 3. `meta.runtime.invoke` & `meta.runtime.invoke_pipeline_tool` deterministic sandbox policy
//!    (Tier-1 runtime backend invocation via `IIR.AccessToken`, default-deny policy, host
//!    `HostSandboxConfig` allowlist / deny-all, and Tier-1 -> Tier-2 escape blocking).
//! 4. `meta.definitions` 5 VM builder intrinsics (`build_union`, `build_trait`, `build_function`,
//!    `build_type_alias`, `build_module`) with layout verification and duplicate rejection.

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use comptime_vm::HostSandboxConfig;
use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{
    FcuBuildOptions, build_path_fcu, check_path_fcu, dispatch_pipeline_projections_fcu,
    dispatch_pipeline_projections_fcu_with_sandbox, emit_artifact_path_fcu,
};
use luna::host::fcu_codegen::SingleModuleArtifact;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("compiler dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

/// Self-cleaning RAII temp directory (placed under repo `tmp/` so `/tmp` tmpfs stays lean).
struct TempCaseDir {
    root: PathBuf,
}

impl TempCaseDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = repo_root().join("tmp").join(format!(
            "luna_fcu_gap_w3_pipeline_proj_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp case dir");
        Self { root }
    }

    fn cache_dir(&self) -> PathBuf {
        common::shared_cache_dir().clone()
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.root.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&p, content).expect("write test file");
        p
    }
}

impl Drop for TempCaseDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn emit_llvm_ir(tag: &str, src: &str) -> String {
    let case = TempCaseDir::new(tag);
    let entry = case.write("main.fl", src);
    let cache = case.cache_dir();
    let bytes = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        &cache,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|e| panic!("[{tag}] emit LLVM IR failed:\n{e}"));
    String::from_utf8(bytes).expect("valid UTF-8 LLVM IR")
}

fn build_and_run_exit_code(tag: &str, src: &str) -> i32 {
    let case = TempCaseDir::new(tag);
    let entry = case.write("main.fl", src);
    let exe = case.root.join("prog");
    let cache = case.cache_dir();
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        &cache,
        &exe,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("[{tag}] build failed:\n{e}"));
    let out = Command::new(&exe)
        .output()
        .unwrap_or_else(|e| panic!("[{tag}] execute failed: {e}"));
    assert!(
        out.status.code().is_some(),
        "[{tag}] terminated by signal: {:?}",
        out.status
    );
    out.status.code().unwrap_or(-1)
}

#[test]
fn target_feature_attribute_emits_llvm_target_features_e2e() {
    let src = r#"
^attrs.compilation.target_feature("+avx2,+fma")
^attrs.abi(.c)
pub fn hot_vector_step(a: f32, b: f32, c: f32) -> f32 {
    a * b + c
}

^attrs.compilation.target_feature("sse4.2")
^attrs.abi(.c)
pub fn crc_step(x: u32) -> u32 {
    x + 1u32
}

^attrs.abi(.c)
pub fn plain_scalar(x: i32) -> i32 {
    x + 2i32
}

pub fn main() -> i32 {
    let r = unsafe { hot_vector_step(2.0f32, 3.0f32, 4.0f32) };
    let c = unsafe { crc_step(1u32) };
    let p = plain_scalar(3i32);
    if r > 9.5f32 and c == 2u32 and p == 5i32 {
        0i32
    } else {
        1i32
    }
}
"#;
    let ir = emit_llvm_ir("target_feature", src);
    assert!(
        ir.contains("+avx2,+fma"),
        "expected LLVM IR to contain `+avx2,+fma` target-features attribute, got:\n{ir}"
    );
    assert!(
        ir.contains("+sse4.2"),
        "expected LLVM IR to normalize bare `sse4.2` to `+sse4.2` in LLVM IR, got:\n{ir}"
    );
    assert!(
        ir.contains("\"target-features\"="),
        "expected LLVM IR to contain `\"target-features\"=` attribute group, got:\n{ir}"
    );

    // Also verify the binary actually links and executes cleanly on host.
    let code = build_and_run_exit_code("target_feature_run", src);
    assert_eq!(code, 0);
}

#[test]
fn pipeline_projection_read_only_iir_access_and_artifact_emission_e2e() {
    let case = TempCaseDir::new("pipeline_proj");

    // 1. Positive end-to-end custom projection pipeline (ZERO GPU/CUDA/WGSL/SPIR-V hardcoding):
    //    - Domain attribute evaluates to `{ __flurry_pipeline_projection: emit_custom_ir }`.
    //    - `^attrs.compilation.pipeline` callback receives a genuine compiler-minted `IIR.Func`.
    //    - `IIR.access(ir)` returns a verified `AccessToken` exposing read-only IIR metadata.
    //    - `meta.runtime.invoke(compile_custom_backend, tok)` runs a runtime Flurry backend
    //      function in Tier-1 sandbox receiving `IIR.FuncSnapshot`, then emits a custom artifact.
    let positive_src = r#"
use meta.ComptimeTextBytes;
use meta.compilation.{CompileErr, IIR};
use meta.runtime;

-- Ordinary runtime Flurry backend function invoked across `meta.runtime.invoke` Tier-1 sandbox.
struct BackendIrPacket {
    name: str,
    symbol: str,
    param_count: usize,
    return_type: str,
    op_count: usize,
    block_count: usize,
    body_sexpr: str,
}

fn compile_custom_backend(snap: BackendIrPacket) -> str {
    snap.body_sexpr
}

^attrs.compilation.pipeline
pub comptime fn emit_custom_ir(ir: IIR.Func) -> !CompileErr void {
    let tok = IIR.access(ir)!;
    let sym = tok.symbol()!;
    let pnames = tok.param_names()!;
    let ptypes = tok.param_types()!;
    let ret_ty = tok.return_type()!;
    let ops = tok.op_count()!;
    let blocks = tok.block_count()!;
    let sexpr = tok.body_sexpr()!;

    if tok.func_name() != "vector_step" or pnames.len() != 2 or ptypes.len() != 2 {
        meta.compilation.err("unexpected projected function signature");
    }
    if ops == 0usize or blocks == 0usize {
        meta.compilation.err("projected IIR unit must contain blocks and operations");
    }
    if not sexpr.as(ComptimeTextBytes).contains("vector_step") {
        meta.compilation.err("IIR body S-expr missing projected symbol");
    }
    if sym == "" or ret_ty == "" {
        meta.compilation.err("empty symbol or return type");
    }

    let backend_out = runtime.invoke(compile_custom_backend, tok)! {
        _ => return error CompileErr.Failed,
    };
    tok.emit_artifact("custom-ir", "vector_step.cir", backend_out.stdout())!;
}

const custom_target = { __flurry_pipeline_projection: emit_custom_ir };

^custom_target
fn vector_step(lhs: f32, rhs: f32) -> f32 {
    lhs + rhs
}

pub fn main() -> i32 {
    let v = vector_step(1.5f32, 2.5f32);
    if v > 3.5f32 { 0i32 } else { 1i32 }
}
"#;
    let entry = case.write("positive.fl", positive_src);
    let report = dispatch_pipeline_projections_fcu(&entry, &sysroot_dir(), &case.cache_dir(), 1)
        .unwrap_or_else(|e| panic!("pipeline projection dispatch failed:\n{e}"));
    assert_eq!(report.invoked_callbacks, 1);
    assert_eq!(report.projected_functions, vec!["vector_step".to_owned()]);
    assert_eq!(report.artifacts.len(), 1);
    let art = &report.artifacts[0];
    assert_eq!(art.func_name, "vector_step");
    assert_eq!(art.kind, "custom-ir");
    assert_eq!(art.name, "vector_step.cir");
    assert!(
        art.content.contains("vector_step"),
        "expected emitted artifact to contain lowered IIR S-expr, got:\n{}",
        art.content
    );

    // Also verify `build_path_fcu` runs pipeline projection dispatch and populates `pipeline_report`.
    let exe = case.root.join("positive_bin");
    let build_rep = build_path_fcu(
        &entry,
        &sysroot_dir(),
        &case.cache_dir(),
        &exe,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 1,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("build_path_fcu with pipeline projection failed:\n{e}"));
    assert_eq!(build_rep.pipeline_report.invoked_callbacks, 1);
    assert_eq!(build_rep.pipeline_report.artifacts.len(), 1);

    // 2. Negative: user code still CANNOT forge `IIR.Func` or `IIR.AccessToken`.
    let forge_src = r#"
comptime fn forge_handle() -> meta.compilation.IIR.Func {
    meta.compilation.IIR.Func {
        raw_id: 1usize,
        raw_name: "forged",
        raw_param_count: 0usize,
        raw_is_frozen: true,
    }
}
pub fn main() -> i32 { 0i32 }
"#;
    let forge_entry = case.write("forge.fl", forge_src);
    let forge_check = check_path_fcu(&forge_entry, &sysroot_dir(), &case.cache_dir(), 1)
        .expect("check_path_fcu runs");
    assert!(
        forge_check.error_count > 0,
        "forging sealed `IIR.Func` must still be rejected"
    );

    // 3. Negative: projecting onto a `comptime fn` WITHOUT `^attrs.compilation.pipeline` must fail.
    let unannotated_cb_src = r#"
use meta.compilation.IIR;

comptime fn not_a_pipeline(ir: IIR.Func) -> void {
    let _ = ir.name();
}

^{ __flurry_pipeline_projection: not_a_pipeline }
fn bad_target(x: i32) -> i32 { x + 1i32 }

pub fn main() -> i32 { bad_target(1i32) }
"#;
    let bad_cb_entry = case.write("bad_cb.fl", unannotated_cb_src);
    let bad_cb_res =
        dispatch_pipeline_projections_fcu(&bad_cb_entry, &sysroot_dir(), &case.cache_dir(), 1);
    assert!(
        bad_cb_res.is_err(),
        "callback missing `^attrs.compilation.pipeline` must be rejected"
    );

    // 4. Negative: a failing pipeline callback must fail the task and publish ZERO partial artifacts.
    let failing_cb_src = r#"
use meta.compilation.{CompileErr, IIR};

^attrs.compilation.pipeline
pub comptime fn failing_pipeline(ir: IIR.Func) -> !CompileErr void {
    let tok = IIR.access(ir)!;
    tok.emit_artifact("custom-ir", "partial.cir", "must-be-discarded")!;
    error CompileErr.Failed
}

^{ __flurry_pipeline_projection: failing_pipeline }
fn target_fn(x: i32) -> i32 { x }

pub fn main() -> i32 { target_fn(0i32) }
"#;
    let fail_entry = case.write("fail_cb.fl", failing_cb_src);
    let fail_res =
        dispatch_pipeline_projections_fcu(&fail_entry, &sysroot_dir(), &case.cache_dir(), 1);
    assert!(
        fail_res.is_err(),
        "failing pipeline callback must return error and discard partial artifacts"
    );
}

#[test]
fn meta_runtime_invoke_sandbox_policy_and_pipeline_tool_e2e() {
    let case = TempCaseDir::new("invoke_sandbox");

    let tool_src = r#"
use meta.compilation.{CompileErr, IIR};
use meta.runtime.{HostCapability, HostInvokeErr, HostInvocationPolicy, invoke_pipeline_tool};

^attrs.compilation.pipeline
pub comptime fn tool_pipeline(ir: IIR.Func) -> !CompileErr void {
    let tok = IIR.access(ir)!;

    -- 1. Default-deny policy must fail with CapabilityDenied.
    let deny = HostInvocationPolicy.deny_all();
    let denied = invoke_pipeline_tool(tok, "cat", [], deny) match {
        _! => false,
        error HostInvokeErr.CapabilityDenied => true,
        error _ => false,
    };
    if not denied {
        meta.compilation.err("default-deny policy failed to block pipeline tool");
    }

    -- 2. Explicit Process policy invokes `cat` receiving frozen IIR S-expr on stdin.
    let allow = HostInvocationPolicy.deny_all().allow(HostCapability.process);
    let out = invoke_pipeline_tool(tok, "cat", [], allow)! {
        HostInvokeErr.CapabilityDenied => return error CompileErr.PipelineUnavailable,
        _ => return error CompileErr.Failed,
    };
    tok.emit_artifact("tool-out", "piped.sexpr", out.stdout())!;
}

^{ __flurry_pipeline_projection: tool_pipeline }
fn sample_kernel(x: i32) -> i32 { x * 2i32 }

pub fn main() -> i32 { sample_kernel(21i32) - 42i32 }
"#;
    let entry = case.write("tool.fl", tool_src);

    // A. Compiler-enforced `HostSandboxConfig::deny_all()` blocks even when Flurry grants `process`.
    let denied_res = dispatch_pipeline_projections_fcu_with_sandbox(
        &entry,
        &sysroot_dir(),
        &case.cache_dir(),
        1,
        HostSandboxConfig::deny_all(),
    );
    assert!(
        denied_res.is_err(),
        "HostSandboxConfig::deny_all() must block Tier-2 tool invocation"
    );

    // B. Allowlist excluding `cat` also blocks cleanly.
    let wrong_allow_res = dispatch_pipeline_projections_fcu_with_sandbox(
        &entry,
        &sysroot_dir(),
        &case.cache_dir(),
        1,
        HostSandboxConfig::allow_only(vec!["echo".into()]),
    );
    assert!(
        wrong_allow_res.is_err(),
        "HostSandboxConfig::allow_only([echo]) must block `cat`"
    );

    // C. Allowlist permitting `cat` delivers the frozen IIR S-expr on stdin and captures output!
    let ok_rep = dispatch_pipeline_projections_fcu_with_sandbox(
        &entry,
        &sysroot_dir(),
        &case.cache_dir(),
        1,
        HostSandboxConfig::allow_only(vec!["cat".into()]),
    )
    .unwrap_or_else(|e| panic!("allowlisted pipeline tool failed:\n{e}"));
    assert_eq!(ok_rep.artifacts.len(), 1);
    assert_eq!(ok_rep.artifacts[0].kind, "tool-out");
    assert!(
        ok_rep.artifacts[0].content.contains("sample_kernel"),
        "expected stdin IIR S-expr echoed by `cat`, got:\n{}",
        ok_rep.artifacts[0].content
    );
}

#[test]
fn meta_definitions_five_builders_vm_intrinsics_e2e() {
    let src = r#"
use meta.{
    AssocItemSpec,
    BuildErr,
    FunctionBuilder,
    ItemHandle,
    ModuleBuilder,
    ParamSpec,
    TraitBuilder,
    TypeAliasBuilder,
    UnionBuilder,
    Visibility,
};

comptime fn test_all_five_builders() -> i32 {
    -- 1. UnionBuilder.Build(): real union layout (max size rounded to max align)
    var u1 = UnionBuilder.new(.name = .ScalarOrWide, .is_c_abi = true);
    u1.add_field(.tag, u8);
    u1.add_field(.wide, f64);
    let WideUnion = u1.Build()! { _ => return 1i32, };
    if Type.size_of(WideUnion) != 8usize or Type.align_of(WideUnion) != 8usize {
        return 2i32;
    }

    var u2 = UnionBuilder.new(.name = .OddUnion, .is_c_abi = true);
    u2.add_field(.half, u16);
    u2.add_field(.tri, Array<u8, 3>);
    let OddUnion = u2.Build()! { _ => return 3i32, };
    if Type.size_of(OddUnion) != 4usize or Type.align_of(OddUnion) != 2usize {
        return 4i32;
    }

    -- 2. TraitBuilder.Build(): real trait type synthesis with assoc items & methods
    var tb = TraitBuilder.new(.CustomCodec, .is_pure_comptime = false);
    tb.set_visibility(Visibility.public);
    tb.add_assoc_item(AssocItemSpec.assoc_type(.Output));
    var encode_m = FunctionBuilder.new(.encode, usize);
    tb.add_method(encode_m);
    let BuiltTrait = tb.Build()! { _ => return 5i32, };
    if BuiltTrait == usize {
        return 6i32;
    }

    -- 3. FunctionBuilder.publish(): publishes handle & rejects duplicate name
    var fb = FunctionBuilder.new(.synth_helper, i32);
    fb.set_visibility(Visibility.public);
    fb.add_param(ParamSpec.new(.x, i32));
    fb.set_body_source("x + 1i32");
    let h_fn = fb.publish()! { _ => return 7i32, };
    if h_fn.full_path().len() != 1 {
        return 8i32;
    }
    let fn_dup = fb.publish() match {
        _! => false,
        error BuildErr.AlreadyPublished => true,
        error _ => false,
    };
    if not fn_dup {
        return 9i32;
    }

    -- 4. TypeAliasBuilder.publish(): publishes handle & rejects duplicate name
    var ab = TypeAliasBuilder.new(.SynthWord);
    ab.set_visibility(Visibility.public);
    ab.set_target(u64);
    let h_alias = ab.publish()! { _ => return 10i32, };
    if h_alias.full_path().len() != 1 {
        return 11i32;
    }
    let alias_dup = ab.publish() match {
        _! => false,
        error BuildErr.AlreadyPublished => true,
        error _ => false,
    };
    if not alias_dup {
        return 12i32;
    }

    -- 5. ModuleBuilder.publish(): publishes handle & rejects duplicate name
    var mb = ModuleBuilder.new(.synth_mod);
    mb.set_visibility(Visibility.public);
    mb.add_item(h_fn);
    mb.add_submodule(ItemHandle.new([.synth_mod, .inner], .visibility = Visibility.public));
    let h_mod = mb.publish()! { _ => return 13i32, };
    if h_mod.full_path().len() != 1 {
        return 14i32;
    }
    let mod_dup = mb.publish() match {
        _! => false,
        error BuildErr.AlreadyPublished => true,
        error _ => false,
    };
    if not mod_dup {
        return 15i32;
    }

    0i32
}

const RESULT_CODE: i32 = test_all_five_builders();

pub fn main() -> i32 {
    RESULT_CODE
}
"#;
    let code = build_and_run_exit_code("meta_five_builders", src);
    assert_eq!(code, 0);
}
