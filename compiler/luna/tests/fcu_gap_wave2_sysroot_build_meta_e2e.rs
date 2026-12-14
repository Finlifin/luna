//! End-to-end tests for Wave 2C (`w2-sysroot-build-meta`):
//! - `GAP-08-01` / `DIV-08-01`: Strictly acyclic sysroot DAG (`attrs <- builtin <- meta <- build <- std <- verification`)
//! - `GAP-08-03` / `DIV-08-02`: Consolidated `.symbol'builtin` bindings in centralized binding layers
//! - `CMP-08-01` / `CMP-07-01`: `library/build/{package,targets,tasks,generated,util}` + `Target` helpers
//! - `SND-08-03`: Sealed unforgeable `meta.compilation.IIR.{Func, AccessToken}` (compile-fail negative tests)
//! - `CMP-08-02`: Completed `meta.definitions` builders (`UnionBuilder`, `TraitBuilder`, `FunctionBuilder`, `TypeAliasBuilder`, `ModuleBuilder`)
//! - `GAP-08-24` / `DIV-08-03`: Unified `u64` domain across `meta.ComptimeTextBytes`

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

fn shared_cache_dir() -> &'static PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!(
            "luna-fcu-gap-w2-sysroot-build-meta-cache-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    })
}

struct TempCaseDir {
    path: PathBuf,
}

impl TempCaseDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-fcu-gap-w2-sbm-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempCaseDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn check_case(dir: &Path, name: &str, src: &str) -> (usize, String) {
    let path = dir.join(format!("{name}.fl"));
    fs::write(&path, src).unwrap();
    match check_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), 2) {
        Ok(rep) => (rep.error_count, rep.diagnostics.join("\n")),
        Err(err) => (1, err),
    }
}

fn build_and_run_output(dir: &Path, name: &str, src: &str, opt_level: OptimizationLevel) -> Output {
    let path = dir.join(format!("{name}.fl"));
    let bin = dir.join(format!("{name}_bin"));
    fs::write(&path, src).unwrap();
    build_path_fcu(
        &path,
        &sysroot_dir(),
        shared_cache_dir(),
        &bin,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("expected `{name}` to build cleanly, got:\n{e}"));
    Command::new(&bin)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("failed to run `{name}`: {e}"))
}

fn assert_exit_zero(out: &Output, ctx: &str) {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{ctx}: expected exit code 0, got {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

fn collect_fl_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        if p.is_dir() {
            collect_fl_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "fl") {
            out.push(p);
        }
    }
}

#[test]
fn sysroot_dag_hygiene_and_consolidated_builtin_bindings_e2e() {
    let lib = sysroot_dir();

    // 1. Verify zero dispersed `'builtin` outside centralized `*bindings.fl` / `primitives.fl`.
    for pkg in ["builtin", "meta", "attrs", "build", "verification"] {
        let mut files = Vec::new();
        collect_fl_files(&lib.join(pkg), &mut files);
        for file in files {
            let fname = file.file_name().unwrap().to_string_lossy();
            if fname.ends_with("bindings.fl") || fname == "primitives.fl" {
                continue;
            }
            let text = fs::read_to_string(&file).unwrap();
            assert!(
                !text.contains("'builtin"),
                "dispersed `'builtin` found outside centralized binding layer in {}",
                file.display()
            );
        }
    }

    // 2. Verify `library/builtin/` has zero `use meta` / `meta.` imports, and `library/attrs/`
    //    has zero `use builtin` / `use meta` imports (strictly acyclic DAG).
    let mut builtin_files = Vec::new();
    collect_fl_files(&lib.join("builtin"), &mut builtin_files);
    for file in builtin_files {
        let text = fs::read_to_string(&file).unwrap();
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("--") {
                continue;
            }
            assert!(
                !trimmed.starts_with("use meta") && !trimmed.contains("meta."),
                "builtin file {}:{} must not reference `meta`: {trimmed}",
                file.display(),
                idx + 1
            );
        }
    }

    let mut attrs_files = Vec::new();
    collect_fl_files(&lib.join("attrs"), &mut attrs_files);
    for file in attrs_files {
        let text = fs::read_to_string(&file).unwrap();
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("--") {
                continue;
            }
            assert!(
                !trimmed.starts_with("use builtin")
                    && !trimmed.starts_with("pub use builtin")
                    && !trimmed.starts_with("use meta")
                    && !trimmed.starts_with("pub use meta"),
                "attrs file {}:{} must not import builtin or meta: {trimmed}",
                file.display(),
                idx + 1
            );
        }
    }

    // 3. End-to-end native execution verifying moved runtime derivers (`Eq`, `Ord`, `Clone`,
    //    `Default`, `Hash`, `Debug`), `Tuple`, `Array`, `MaybeUninit`, `ManuallyDrop`, `List`, `Object`.
    let tmp = TempCaseDir::new("sysroot_dag_e2e");
    let src = r#"
use builtin.mem.{ManuallyDrop, MaybeUninit};

^attrs.packed.byte
struct Point {
    x: u32,
    y: u32,
}

derive Eq, Ord, Clone, Copy, Default, Hash, Debug for Point;

comptime fn check_comptime_data() -> u32 {
    var xs: meta.List<u32> = [10u32, 20u32];
    xs.append(30u32);
    let obj: meta.Object = { a: 7u32, b: 9u32 };
    let a = obj.get(.a, u32) match {
        v? => v,
        null => 0u32,
    };
    let tup_arity: usize = Tuple<u32, bool, u8>.arity();
    if xs.len() == 3 and obj.length() == 2 and a == 7u32 and tup_arity == 3usize {
        1u32
    } else {
        0u32
    }
}

const CT_OK: u32 = check_comptime_data();

fn main() -> i32 {
    if CT_OK != 1u32 {
        return 10i32;
    }
    let p0 = Point.default();
    let p1 = Point { x: 3u32, y: 4u32 };
    let p2 = p1.clone();
    if not (p1 == p2) {
        return 11i32;
    }
    if not (p0 < p1) {
        return 12i32;
    }
    let arr: Array<u32, 3> = [1u32, 2u32, 3u32];
    let slot = MaybeUninit<u32>.new(arr[2].*);
    let unwrapped = unsafe { slot.assume_init() };
    let md = ManuallyDrop<u32>.new(unwrapped);
    let final_v = ManuallyDrop<u32>.into_inner(md);
    if final_v != 3u32 {
        return 13i32;
    }
    0i32
}
"#;
    let out = build_and_run_output(tmp.path(), "sysroot_dag_ok", src, OptimizationLevel::O0);
    assert_exit_zero(
        &out,
        "sysroot_dag_hygiene_and_consolidated_builtin_bindings_e2e",
    );
}

#[test]
fn library_build_dag_targets_generated_util_e2e() {
    let tmp = TempCaseDir::new("build_modules_e2e");
    let src = r#"
use build.generated.{GeneratedKind, GeneratedRegistry, emit_config_module};
use build.package.{DependencySpec, PackageErr, PackageGraph, PackageId, PackageKind, PackageManifest, PackageSource};
use build.targets.{ArtifactKind, LinkConfig, PipelineKind, TargetSpec, TargetTriple};
use build.tasks.{BuildDag, BuildTaskErr, CacheKey, InvalidationDep, TaskId, TaskKind, TaskResult, TaskSpec, TaskStatus};
use build.util.{BuildPath, ToolInvocation, ToolOutput, TrackedContext, validate_relative_path};

comptime fn verify_build_package_graph() -> i32 {
    let id_core = PackageId.new("core")! { _ => return 10i32, };
    let id_app = PackageId.new("app")! { _ => return 11i32, };

    let core_pkg = PackageManifest.new(
        id_core,
        .core,
        "0.1.0",
        PackageKind.library_pkg,
        PackageSource.workspace_member("crates/core"),
    );
    var app_pkg = PackageManifest.new(
        id_app,
        .app,
        "0.1.0",
        PackageKind.binary_app,
        PackageSource.workspace_member("crates/app"),
    );
    let dep = DependencySpec.new("core", id_core)! { _ => return 12i32, };
    app_pkg.add_dependency(dep)! { _ => return 13i32, }

    var g = PackageGraph.new(id_app);
    g.add_package(app_pkg)! { _ => return 14i32, }
    g.add_package(core_pkg)! { _ => return 15i32, }

    let order = g.topological_order()! { _ => return 16i32, };
    if order.len() != 2 {
        return 17i32;
    }
    if order[0] != id_core or order[1] != id_app {
        return 18i32;
    }

    -- Cycle detection: A -> B -> A must fail with CyclicPackageDependency.
    let id_a = PackageId.new("cyc_a")! { _ => return 19i32, };
    let id_b = PackageId.new("cyc_b")! { _ => return 20i32, };
    var pa = PackageManifest.new(id_a, .cyc_a, "0.1.0", PackageKind.library_pkg, PackageSource.local_path("a"));
    var pb = PackageManifest.new(id_b, .cyc_b, "0.1.0", PackageKind.library_pkg, PackageSource.local_path("b"));
    let dab = DependencySpec.new("b", id_b)! { _ => return 21i32, };
    let dba = DependencySpec.new("a", id_a)! { _ => return 22i32, };
    pa.add_dependency(dab)! { _ => return 23i32, }
    pb.add_dependency(dba)! { _ => return 24i32, }
    var cg = PackageGraph.new(id_a);
    cg.add_package(pa)! { _ => return 25i32, }
    cg.add_package(pb)! { _ => return 26i32, }
    let cycle_rejected = cg.topological_order() match {
        _! => false,
        error e => e matches PackageErr.CyclicPackageDependency,
    };
    if not cycle_rejected {
        return 27i32;
    }
    0i32
}

comptime fn verify_build_targets_and_tasks_dag() -> bool {
    let host_triple = TargetTriple.new(.x86_64, .unknown, .linux, .gnu, .pointer_bits = 64);
    if host_triple.canonical() != "x86_64-unknown-linux-gnu" or host_triple.pointer_bytes() != 8 {
        return false;
    }
    var host_spec = TargetSpec.from_triple(.host_bin, host_triple, ArtifactKind.executable, .is_default_host = true);
    host_spec.enable_feature(.avx2);
    host_spec.disable_feature(.avx512f);
    if not host_spec.has_feature(.avx2) or not host_spec.is_feature_disabled(.avx512f) or host_spec.is_device() {
        return false;
    }

    let dev_triple = TargetTriple.new(.nvptx64, .nvidia, .cuda, .none, .pointer_bits = 64);
    let dev_spec = TargetSpec.device_projection(.cuda_k, PipelineKind.cuda_device, dev_triple, ArtifactKind.ptx_kernel);
    if not dev_spec.is_device() or dev_triple.canonical() != "nvptx64-nvidia-cuda" {
        return false;
    }

    -- Build task DAG: prep_macro -> gen_src -> compile_app -> link_app, plus unrelated_doc.
    let owner = PackageId.new("app")! { _ => return false, };
    let t_macro = TaskId.new("prep_macro")! { _ => return false, };
    let t_gen = TaskId.new("gen_src")! { _ => return false, };
    let t_compile = TaskId.new("compile_app")! { _ => return false, };
    let t_link = TaskId.new("link_app")! { _ => return false, };
    let t_doc = TaskId.new("unrelated_doc")! { _ => return false, };

    var dag = BuildDag.empty();
    dag.add_task(TaskSpec.new(t_link, TaskKind.link_artifact, owner, host_spec))! { _ => return false, }
    dag.add_task(TaskSpec.new(t_compile, TaskKind.compile_package, owner, host_spec))! { _ => return false, }
    dag.add_task(TaskSpec.new(t_gen, TaskKind.generate_source, owner, host_spec))! { _ => return false, }
    dag.add_task(TaskSpec.new(t_macro, TaskKind.prepare_macro, owner, host_spec))! { _ => return false, }
    dag.add_task(TaskSpec.new(t_doc, TaskKind.custom_script(.doc), owner, host_spec))! { _ => return false, }

    dag.add_edge(t_gen, t_macro)! { _ => return false, }
    dag.add_edge(t_compile, t_gen)! { _ => return false, }
    dag.add_edge(t_link, t_compile)! { _ => return false, }

    let order = dag.topological_order()! { _ => return false, };
    if order.len() != 5 {
        return false;
    }
    -- Selective closure for `compile_app` excludes `link_app` and `unrelated_doc` and orders upstream first.
    let closure = dag.required_closure([t_compile])! { _ => return false, };
    if closure.len() != 3 or closure[0] != t_macro or closure[1] != t_gen or closure[2] != t_compile {
        return false;
    }

    -- Adding a back-edge `prep_macro -> compile_app` creates a cycle that must be rejected.
    dag.add_edge(t_macro, t_compile)! { _ => return false, }
    let cycle_ok = dag.topological_order() match {
        _! => false,
        error e => e matches BuildTaskErr.CyclicDependency,
    };
    if not cycle_ok {
        return false;
    }

    -- CacheKey and TaskResult smoke check.
    var key = CacheKey.new("deadbeef", "req-1");
    key.add_dep(InvalidationDep.package_mode_flag { package_id: owner, mode: .debug });
    let res = TaskResult.new(t_compile, TaskStatus.cache_hit, key);
    res.is_ok() and key.dep_count() == 1
}

comptime fn verify_generated_and_util_sandbox() -> bool {
    let owner = PackageId.new("app")! { _ => return false, };
    var reg = GeneratedRegistry.new(owner);
    let src_entry = reg.register_source(
        [.generated, .packet],
        "generated/packet.fl",
        "pub struct Packet {}",
    )! { _ => return false, };
    if src_entry.output_path() != "generated/packet.fl" {
        return false;
    }
    let cfg_entry = reg.emit_config(.build_cfg, "pub const ENABLED: bool = true;")! { _ => return false, };
    if cfg_entry.output_path() != "generated/build_cfg.fl" or reg.len() != 2 {
        return false;
    }

    -- Duplicate output path must be rejected.
    let dup_rejected = reg.register_source([.generated, .packet], "generated/packet.fl", "") match {
        _! => false,
        error e => e matches BuildTaskErr.DuplicateGeneratedPath,
    };
    if not dup_rejected {
        return false;
    }

    -- Path escape (`..`) and absolute path (`/etc/passwd`) must be rejected with SandboxViolation.
    let escape_rejected = validate_relative_path("../../outside.fl") match {
        _! => false,
        error e => e matches BuildTaskErr.SandboxViolation,
    };
    let abs_rejected = validate_relative_path("/etc/passwd") match {
        _! => false,
        error e => e matches BuildTaskErr.SandboxViolation,
    };
    if not escape_rejected or not abs_rejected {
        return false;
    }

    let base = BuildPath.relative("out/gen")! { _ => return false, };
    let joined = base.join("schema.fl")! { _ => return false, };
    let fname = joined.file_name() match {
        n? => n,
        null => "",
    };
    let ext = joined.extension() match {
        e? => e,
        null => "",
    };
    if joined.as_str() != "out/gen/schema.fl" or fname != "schema.fl" or ext != "fl" {
        return false;
    }

    var ctx = TrackedContext.new(base, base);
    ctx.record_file_dep("schema/spec.json", "abc123")! { _ => return false, }
    ctx.record_env_dep("CC", "clang");
    ctx.record_tool_dep("protoc", "3.21");
    let inv = ToolInvocation.new(.protoc, .declared_writes = [joined]);
    inv.validate()! { _ => return false, }
    let out = ToolOutput.new(0i32, "ok", "");
    out.is_success() and ctx.recorded_deps().len() == 3
}

const BUILD_PKG_CODE: i32 = verify_build_package_graph();
const BUILD_DAG_OK: bool = verify_build_targets_and_tasks_dag();
const BUILD_GEN_OK: bool = verify_generated_and_util_sandbox();

fn main() -> i32 {
    if BUILD_PKG_CODE != 0i32 {
        return BUILD_PKG_CODE;
    }
    if not BUILD_DAG_OK {
        return 2i32;
    }
    if not BUILD_GEN_OK {
        return 3i32;
    }
    0i32
}
"#;
    let out = build_and_run_output(tmp.path(), "build_modules_ok", src, OptimizationLevel::O0);
    assert_exit_zero(&out, "library_build_dag_targets_generated_util_e2e");
}

#[test]
fn iir_access_token_is_sealed_against_forgery_negative_e2e() {
    let tmp = TempCaseDir::new("iir_seal_e2e");

    // Negative 1: User cannot construct `AccessToken` via struct literal (missing private `seal`).
    let forge_token_lit = r#"
comptime fn forge() -> meta.compilation.IIR.AccessToken {
    meta.compilation.IIR.AccessToken {
        raw_func_id: 1usize,
        raw_func_name: "forged",
        raw_is_verified: true,
    }
}
fn main() -> i32 { 0i32 }
"#;
    let (errs, diag) = check_case(tmp.path(), "forge_token_lit", forge_token_lit);
    assert!(
        errs > 0,
        "direct struct literal construction of `IIR.AccessToken` MUST be rejected, got 0 errors"
    );
    let _ = diag;

    // Negative 2: User cannot name or construct the private `IIR.Seal` witness.
    let forge_seal = r#"
comptime fn forge() -> meta.compilation.IIR.AccessToken {
    meta.compilation.IIR.AccessToken {
        raw_func_id: 1usize,
        raw_func_name: "forged",
        raw_is_verified: true,
        seal: meta.compilation.IIR.Seal {},
    }
}
fn main() -> i32 { 0i32 }
"#;
    let (errs, _) = check_case(tmp.path(), "forge_seal", forge_seal);
    assert!(
        errs > 0,
        "referencing private `IIR.Seal` outside `IIR` MUST be rejected, got 0 errors"
    );

    // Negative 3: User cannot fabricate an `IIR.Func` via removed `Func.handle(...)` constructor.
    let forge_func_handle = r#"
comptime fn forge() -> !meta.compilation.CompileErr meta.compilation.IIR.AccessToken {
    let fake = meta.compilation.IIR.Func.handle(1usize, "forged", .is_frozen = true);
    meta.compilation.IIR.access(fake)
}
fn main() -> i32 { 0i32 }
"#;
    let (errs, _) = check_case(tmp.path(), "forge_func_handle", forge_func_handle);
    assert!(
        errs > 0,
        "calling removed `IIR.Func.handle` MUST be rejected, got 0 errors"
    );

    // Negative 4: User cannot construct `IIR.Func` via struct literal either.
    let forge_func_lit = r#"
comptime fn forge() -> meta.compilation.IIR.Func {
    meta.compilation.IIR.Func {
        raw_id: 1usize,
        raw_name: "forged",
        raw_param_count: 0usize,
        raw_is_frozen: true,
    }
}
fn main() -> i32 { 0i32 }
"#;
    let (errs, _) = check_case(tmp.path(), "forge_func_lit", forge_func_lit);
    assert!(
        errs > 0,
        "direct struct literal construction of `IIR.Func` MUST be rejected, got 0 errors"
    );

    // Positive: Valid pipeline callback accepting compiler-provided `IIR.Func` and requesting `IIR.access(ir)`.
    let valid_pipeline = r#"
^attrs.compilation.pipeline
pure comptime fn inspect_ir(ir: meta.compilation.IIR.Func) -> !meta.compilation.CompileErr usize {
    let tok = meta.compilation.IIR.access(ir)!;
    tok.func_id()
}
fn main() -> i32 { 0i32 }
"#;
    let (errs, diag) = check_case(tmp.path(), "valid_pipeline", valid_pipeline);
    assert_eq!(
        errs, 0,
        "valid pipeline callback using `IIR.Func` and `IIR.access` should pass check, got:\n{diag}"
    );
}

#[test]
fn meta_definitions_builders_and_comptime_text_bytes_e2e() {
    let tmp = TempCaseDir::new("meta_builders_text_e2e");
    let src = r#"
use meta.{
    AssocItemSpec,
    BuildErr,
    ComptimeTextBytes,
    FunctionBuilder,
    ItemHandle,
    ModuleBuilder,
    ParamSpec,
    TraitBuilder,
    TypeAliasBuilder,
    UnionBuilder,
    Visibility,
};

comptime fn verify_five_builders() -> bool {
    -- 1. UnionBuilder: validation, empty-union rejection, to_source, honest UnsupportedDeclaration on Build().
    var ub = UnionBuilder.new(.name = .ValueUnion, .is_c_abi = true);
    let empty_err = ub.validate() match {
        _! => false,
        error e => e matches BuildErr.EmptyUnion,
    };
    if not empty_err {
        return false;
    }
    ub.set_visibility(Visibility.public);
    ub.add_field(.as_u32, u32);
    ub.add_field(.as_f32, f32);
    let union_src = ub.to_source()! { _ => return false, };
    if ub.field_count() != 2 or not union_src.as(ComptimeTextBytes).contains("union ValueUnion") {
        return false;
    }
    let ub_unsup = ub.Build() match {
        _! => false,
        error e => e matches BuildErr.UnsupportedDeclaration,
    };
    if not ub_unsup {
        return false;
    }

    -- 2. FunctionBuilder: FnType() real compiler synthesis, to_source(), publish() -> UnsupportedDeclaration.
    var fb = FunctionBuilder.new(.add_pair, u32);
    fb.set_visibility(Visibility.public);
    fb.add_param(ParamSpec.new(.a, u32));
    fb.add_param(ParamSpec.new(.b, u32));
    fb.set_body_source("a + b");
    let fn_ty = fb.FnType()! { _ => return false, };
    let fn_src = fb.to_source()! { _ => return false, };
    if fn_ty == u32 or not fn_src.as(ComptimeTextBytes).contains("pub fn add_pair(") {
        return false;
    }
    let fb_unsup = fb.publish() match {
        _! => false,
        error e => e matches BuildErr.UnsupportedDeclaration,
    };
    if not fb_unsup {
        return false;
    }

    -- 3. TraitBuilder: assoc items + method sig + to_source() + Build() -> UnsupportedDeclaration.
    var tb = TraitBuilder.new(.Measurable, .is_pure_comptime = true);
    tb.set_visibility(Visibility.public);
    tb.add_assoc_item(AssocItemSpec.assoc_type(.Unit));
    var m = FunctionBuilder.new(.measure, u64);
    tb.add_method(m);
    let trait_src = tb.to_source()! { _ => return false, };
    if not trait_src.as(ComptimeTextBytes).contains("pure comptime trait Measurable") {
        return false;
    }
    let tb_unsup = tb.Build() match {
        _! => false,
        error e => e matches BuildErr.UnsupportedDeclaration,
    };
    if not tb_unsup {
        return false;
    }

    -- 4. TypeAliasBuilder: EvalType() returns real Type, to_source(), publish() -> UnsupportedDeclaration.
    var ab = TypeAliasBuilder.new(.Word);
    ab.set_visibility(Visibility.public);
    ab.set_target(u64);
    let resolved = ab.EvalType()! { _ => return false, };
    let alias_src = ab.to_source()! { _ => return false, };
    if resolved != u64 or not alias_src.as(ComptimeTextBytes).contains("pub typealias Word =") {
        return false;
    }
    let ab_unsup = ab.publish() match {
        _! => false,
        error e => e matches BuildErr.UnsupportedDeclaration,
    };
    if not ab_unsup {
        return false;
    }

    -- 5. ModuleBuilder: duplicate path rejection, to_source(), publish() -> UnsupportedDeclaration.
    var mb = ModuleBuilder.new(.generated_api);
    mb.set_visibility(Visibility.public);
    mb.add_submodule(ItemHandle.new([.generated_api, .wire], .visibility = Visibility.public));
    let mod_src = mb.to_source()! { _ => return false, };
    if mb.submodule_count() != 1 or not mod_src.as(ComptimeTextBytes).contains("pub mod wire;") {
        return false;
    }
    let mb_unsup = mb.publish() match {
        _! => false,
        error e => e matches BuildErr.UnsupportedDeclaration,
    };
    mb_unsup
}

comptime fn verify_comptime_text_bytes_u64() -> bool {
    let s = "ababa";
    let len_u64: u64 = s.as(ComptimeTextBytes).len();
    let blen_u64: u64 = s.as(ComptimeTextBytes).byte_length();
    if len_u64 != 5u64 or blen_u64 != len_u64 {
        return false;
    }
    let rep = "xy".as(ComptimeTextBytes).repeat(3u64);
    if rep != "xyxyxy" {
        return false;
    }
    let rep0 = "xy".as(ComptimeTextBytes).repeat(0u64);
    if rep0 != "" {
        return false;
    }
    let r2 = "a-a-a".as(ComptimeTextBytes).replacen("a", "Z", 2u64);
    if r2 != "Z-Z-a" {
        return false;
    }
    let r0 = "a-a".as(ComptimeTextBytes).replacen("a", "Z", 0u64);
    if r0 != "a-a" {
        return false;
    }
    let pos = s.as(ComptimeTextBytes).find("ba") match {
        p? => p,
        null => 99u64,
    };
    let sliced = s.as(ComptimeTextBytes).slice(1u64, 4u64) match {
        t? => t,
        null => "",
    };
    pos == 1u64 and sliced == "bab"
}

const BUILDERS_OK: bool = verify_five_builders();
const TEXT_U64_OK: bool = verify_comptime_text_bytes_u64();

fn main() -> i32 {
    if not BUILDERS_OK {
        return 1i32;
    }
    if not TEXT_U64_OK {
        return 2i32;
    }
    0i32
}
"#;
    let out = build_and_run_output(
        tmp.path(),
        "meta_builders_text_ok",
        src,
        OptimizationLevel::O0,
    );
    assert_exit_zero(
        &out,
        "meta_definitions_builders_and_comptime_text_bytes_e2e",
    );
}
