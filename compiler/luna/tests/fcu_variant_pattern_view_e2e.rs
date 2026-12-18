//! End-to-end tests for `builtin.VariantPatternView` and `builtin.StableVariantPatternView`:
//! - Data-oriented `NodeIndex<quote ir: *IR>` destructured with `.function { name, return_type: ..., ... }`,
//!   `.eff_decl { name, ... }`, `.add(lhs, rhs)`, `.lit(v)`, and bare `.nop` in a single exhaustive
//!   `if node is do { ... }` without `_` fallback.
//! - Verifies LLVM `-O0` IR emits a genuine `switch` + `dag_arm` Decision DAG (no `arm_test` fallback),
//!   single-observation tag caching, and lazy SoA field extraction (omitted `...` fields never read).
//! - Verifies open `Tag = Symbol` views, comptime phase (`comptime impl VariantPatternView`),
//!   impure fallback, and compile-time rejections (non-symbol heads, missing variants, unknown tags,
//!   arity mismatches, non-implementing types).

mod common;

use common::{TempDir, shared_cache_dir};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu, emit_artifact_path_fcu};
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

fn temp_case_dir(name: &str) -> TempDir {
    TempDir::new(name)
}

fn emit_llvm_ir_o0(label: &str, src: &str) -> String {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    fs::write(&path, src).expect("write flurry case");
    let opts = FcuBuildOptions {
        opt_level: OptimizationLevel::O0,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    let bytes = emit_artifact_path_fcu(
        &path,
        &sysroot_dir(),
        shared_cache_dir(),
        opts,
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|e| panic!("emit LLVM IR failed for {label}: {e}"));
    String::from_utf8(bytes).expect("valid UTF-8 LLVM IR")
}

fn build_and_run_exit_code(label: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    let bin = dir.join("case_bin");
    fs::write(&path, src).expect("write flurry case");
    let opts = FcuBuildOptions {
        opt_level,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    build_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), &bin, opts)
        .unwrap_or_else(|e| panic!("build failed for {label} ({opt_level:?}): {e}"));
    let out = Command::new(&bin)
        .output()
        .unwrap_or_else(|e| panic!("run failed for {label}: {e}"));
    out.status.code().unwrap_or(-1)
}

fn check_must_fail(label: &str, src: &str, expected_substr: &str) {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    fs::write(&path, src).expect("write flurry case");
    match check_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), 2) {
        Ok(report) => {
            assert!(
                report.has_errors(),
                "expected compile failure for {label}, but check succeeded with 0 errors"
            );
            let msg = report.diagnostics.join("\n");
            assert!(
                msg.contains(expected_substr),
                "expected error for {label} to contain {expected_substr:?}, got:\n{msg}"
            );
        }
        Err(msg) => {
            assert!(
                msg.contains(expected_substr),
                "expected error for {label} to contain {expected_substr:?}, got:\n{msg}"
            );
        }
    }
}

fn extract_fn_ir<'a>(full_ir: &'a str, fn_needle: &str) -> &'a str {
    let mut offset = 0;
    while let Some(rel) = full_ir[offset..].find("define ") {
        let start = offset + rel;
        let line_end = full_ir[start..]
            .find('\n')
            .map(|i| start + i)
            .unwrap_or(full_ir.len());
        let header = &full_ir[start..line_end];
        if header.contains(fn_needle) {
            if let Some(body_end_rel) = full_ir[start..].find("\n}\n") {
                return &full_ir[start..start + body_end_rel + 3];
            }
            return &full_ir[start..];
        }
        offset = line_end;
    }
    panic!("function `{fn_needle}` not found in LLVM IR");
}

#[test]
fn variant_pattern_view_dod_ir_runtime_dependent_and_dag_e2e() {
    let src = r#"
enum NodeTag {
    function,
    eff_decl,
    add,
    lit,
    nop,
}

impl Clone for NodeTag {
    fn clone(*self) -> NodeTag {
        self.* match {
            .function => NodeTag.function,
            .eff_decl => NodeTag.eff_decl,
            .add => NodeTag.add,
            .lit => NodeTag.lit,
            .nop => NodeTag.nop,
        }
    }
}
impl Copy for NodeTag {}

struct IR {
    tags: Array<NodeTag, 6>,
    col_a: Array<u32, 6>,
    col_b: Array<u32, 6>,
    col_c: Array<u32, 6>,
    void_ty: u32,
    tag_calls: *u32,
    payload_calls: *u32,
    body_reads: *u32,
}

struct NodeIndex where quote ir: lift *IR {
    raw: usize,
}

impl Clone for NodeIndex<ir> where quote ir: lift *IR {
    fn clone(*self) -> NodeIndex<ir> { NodeIndex<ir> { raw: self.raw.* } }
}
impl Copy for NodeIndex<ir> where quote ir: lift *IR {}

struct FunctionView where quote ir: lift *IR {
    raw: usize,
}

impl Clone for FunctionView<ir> where quote ir: lift *IR {
    fn clone(*self) -> FunctionView<ir> { FunctionView<ir> { raw: self.raw.* } }
}
impl Copy for FunctionView<ir> where quote ir: lift *IR {}

pure comptime fn fn_view_field_type(field: Symbol) -> Type {
    field match {
        .name => u32,
        .return_type => u32,
        .body => u32,
        _ => NoReturn,
    }
}

impl StructPatternView for FunctionView<ir> where quote ir: lift *IR {
    assoc FieldType: pure comptime fn(Symbol) -> Type = fn_view_field_type;

    fn struct_pattern_view_get(*self, comptime field: Symbol) -> FieldType(field) {
        let idx = self.raw.*;
        inline if field is do {
            .name => ir.col_a[idx].*,
            .return_type => ir.col_b[idx].*,
            _ => {
                ir.body_reads.*.* = ir.body_reads.*.* + 1u32;
                ir.col_c[idx].*
            }
        }
    }
}

unsafe impl StableStructPatternView for FunctionView<ir> where quote ir: lift *IR {}

struct EffectView where quote ir: lift *IR {
    raw: usize,
}

impl Clone for EffectView<ir> where quote ir: lift *IR {
    fn clone(*self) -> EffectView<ir> { EffectView<ir> { raw: self.raw.* } }
}
impl Copy for EffectView<ir> where quote ir: lift *IR {}

pure comptime fn eff_view_field_type(field: Symbol) -> Type {
    field match {
        .name => u32,
        .arity => u32,
        _ => NoReturn,
    }
}

impl StructPatternView for EffectView<ir> where quote ir: lift *IR {
    assoc FieldType: pure comptime fn(Symbol) -> Type = eff_view_field_type;

    fn struct_pattern_view_get(*self, comptime field: Symbol) -> FieldType(field) {
        let idx = self.raw.*;
        inline if field is do {
            .name => ir.col_a[idx].*,
            _ => ir.col_b[idx].*,
        }
    }
}

unsafe impl StableStructPatternView for EffectView<ir> where quote ir: lift *IR {}

pure comptime fn node_view_type(tag: Symbol) -> Type where quote ir: lift *IR {
    tag match {
        .function => FunctionView<ir>,
        .eff_decl => EffectView<ir>,
        .add => Tuple<u32, u32>,
        .lit => u32,
        .nop => void,
        _ => NoReturn,
    }
}

impl VariantPatternView for NodeIndex<ir> where quote ir: lift *IR {
    assoc Tag: Type = NodeTag;
    assoc View: pure comptime fn(Symbol) -> Type = node_view_type<ir>;

    fn variant_pattern_view_tag(*self) -> NodeTag {
        ir.tag_calls.*.* = ir.tag_calls.*.* + 1u32;
        ir.tags[self.raw.*].*
    }

    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) {
        ir.payload_calls.*.* = ir.payload_calls.*.* + 1u32;
        let idx = self.raw.*;
        inline if tag is do {
            .function => FunctionView<ir> { raw: idx },
            .eff_decl => EffectView<ir> { raw: idx },
            .add => (ir.col_a[idx].*, ir.col_b[idx].*),
            .lit => ir.col_a[idx].*,
            _ => (),
        }
    }
}

unsafe impl StableVariantPatternView for NodeIndex<ir> where quote ir: lift *IR {}

-- Exhaustive closed-Tag match with NO `_` wildcard arm!
-- Covers extended application (`.function { ... }`, `.eff_decl { ... }`),
-- multi-arg application (`.add(lhs, rhs)`), single-arg application (`.lit(v)`),
-- and bare unit tag (`.nop`).
fn inspect_dod_node(node: NodeIndex<ir>) -> u32 where quote ir: lift *IR {
    if node is do {
        .function { name, return_type: 0u32, ... } => name + 100u32,
        .function { name, return_type, ... } => name + return_type,
        .eff_decl { name, ... } => name + 200u32,
        .add(lhs, rhs) => lhs + rhs,
        .lit(v) => v * 10u32,
        .nop => 999u32,
    }
}

-- Bare `.function` acts as payload-skipping wildcard for remaining `.function` values.
fn inspect_bare_fallback(node: NodeIndex<ir>) -> u32 where quote ir: lift *IR {
    if node is do {
        .function { name, return_type: 0u32, ... } => name,
        .function => 77u32,
        .eff_decl => 88u32,
        .add => 66u32,
        .lit => 55u32,
        .nop => 44u32,
    }
}

fn main() -> i32 {
    var tag_calls = 0u32;
    var payload_calls = 0u32;
    var body_reads = 0u32;
    let ir = IR {
        tags: [NodeTag.function, NodeTag.function, NodeTag.eff_decl, NodeTag.add, NodeTag.lit, NodeTag.nop],
        col_a: [7u32, 12u32, 9u32, 20u32, 6u32, 0u32],
        col_b: [0u32, 30u32, 3u32, 22u32, 0u32, 0u32],
        col_c: [555u32, 666u32, 0u32, 0u32, 0u32, 0u32],
        void_ty: 0u32,
        tag_calls: tag_calls.ref,
        payload_calls: payload_calls.ref,
        body_reads: body_reads.ref,
    };
    let n0 = NodeIndex<ir.ref> { raw: 0usize };
    let n1 = NodeIndex<ir.ref> { raw: 1usize };
    let n2 = NodeIndex<ir.ref> { raw: 2usize };
    let n3 = NodeIndex<ir.ref> { raw: 3usize };
    let n4 = NodeIndex<ir.ref> { raw: 4usize };
    let n5 = NodeIndex<ir.ref> { raw: 5usize };

    if inspect_dod_node<ir.ref>(n0) != 107u32 { return 1i32; }
    -- Arm 1 fails on return_type (30 != 0) and falls through to Arm 2:
    -- tag & payload must each be evaluated only ONCE, and omitted `.body` NEVER read!
    tag_calls = 0u32;
    payload_calls = 0u32;
    body_reads = 0u32;
    if inspect_dod_node<ir.ref>(n1) != 42u32 { return 2i32; }
    if tag_calls != 1u32 { return 20i32; }
    if payload_calls != 1u32 { return 21i32; }
    if body_reads != 0u32 { return 22i32; }

    if inspect_dod_node<ir.ref>(n2) != 209u32 { return 3i32; }
    if inspect_dod_node<ir.ref>(n3) != 42u32 { return 4i32; }
    if inspect_dod_node<ir.ref>(n4) != 60u32 { return 5i32; }

    -- Unit `.nop` must read tag once and skip payload completely!
    tag_calls = 0u32;
    payload_calls = 0u32;
    if inspect_dod_node<ir.ref>(n5) != 999u32 { return 6i32; }
    if tag_calls != 1u32 { return 23i32; }
    if payload_calls != 0u32 { return 24i32; }

    if inspect_bare_fallback<ir.ref>(n0) != 7u32 { return 7i32; }
    if inspect_bare_fallback<ir.ref>(n1) != 77u32 { return 8i32; }
    if inspect_bare_fallback<ir.ref>(n2) != 88u32 { return 9i32; }
    if inspect_bare_fallback<ir.ref>(n3) != 66u32 { return 10i32; }
    if inspect_bare_fallback<ir.ref>(n4) != 55u32 { return 11i32; }
    if inspect_bare_fallback<ir.ref>(n5) != 44u32 { return 12i32; }

    0i32
}
"#;

    let ir_o0 = emit_llvm_ir_o0("dod_ir_dag", src);
    let inspect_ir = extract_fn_ir(&ir_o0, "inspect_dod_node");
    assert!(
        inspect_ir.contains("switch "),
        "expected genuine LLVM `switch` in `inspect_dod_node` at -O0, got:\n{inspect_ir}"
    );
    assert!(
        inspect_ir.contains("dag_arm"),
        "expected Decision DAG `dag_arm` blocks in `inspect_dod_node` at -O0, got:\n{inspect_ir}"
    );
    assert!(
        !inspect_ir.contains("arm_test"),
        "expected no sequential `arm_test` fallback in `inspect_dod_node` at -O0, got:\n{inspect_ir}"
    );

    assert_eq!(
        build_and_run_exit_code("dod_ir_o0", src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_exit_code("dod_ir_o2", src, OptimizationLevel::O2),
        0
    );
}

#[test]
fn variant_pattern_view_symbol_tag_comptime_and_impure_e2e() {
    let src = r#"
struct HeaderData {
    id: i32,
    flag: bool,
}

impl Clone for HeaderData {
    fn clone(*self) -> HeaderData { HeaderData { id: self.id.*, flag: self.flag.* } }
}
impl Copy for HeaderData {}

struct DynEvent {
    kind: Symbol,
    a: i32,
    b: i32,
}

impl Clone for DynEvent {
    fn clone(*self) -> DynEvent { DynEvent { kind: self.kind.*, a: self.a.*, b: self.b.* } }
}
impl Copy for DynEvent {}

pure comptime fn dyn_event_view(tag: Symbol) -> Type {
    tag match {
        .header => HeaderData,
        .pair => Tuple<i32, i32>,
        .num => i32,
        .ping => void,
        _ => NoReturn,
    }
}

impl VariantPatternView for DynEvent {
    assoc Tag: Type = Symbol;
    assoc View: pure comptime fn(Symbol) -> Type = dyn_event_view;

    fn variant_pattern_view_tag(*self) -> Symbol {
        self.kind.*
    }

    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) {
        inline if tag is do {
            .header => HeaderData { id: self.a.*, flag: self.b.* != 0i32 },
            .pair => (self.a.*, self.b.*),
            .num => self.a.*,
            _ => (),
        }
    }
}

unsafe impl StableVariantPatternView for DynEvent {}

comptime impl VariantPatternView for DynEvent {
    assoc TagComptime: Type = Symbol;
    assoc ViewComptime: pure comptime fn(Symbol) -> Type = dyn_event_view;

    comptime fn variant_pattern_view_tag_comptime(self) -> Symbol {
        self.kind
    }

    comptime fn variant_pattern_view_payload_comptime(self, tag: Symbol) -> ViewComptime(tag) {
        tag match {
            .header => HeaderData { id: self.a, flag: self.b != 0i32 },
            .pair => (self.a, self.b),
            .num => self.a,
            _ => (),
        }
    }
}

fn dispatch_dyn_event(ev: DynEvent) -> i32 {
    if ev is do {
        .header { id, flag: true } => id + 10i32,
        .header { id, ... } => id,
        .pair(x, y) => x * y,
        .num(n) => n + 1i32,
        .ping => 42i32,
        _ => -1i32,
    }
}

comptime fn eval_comptime_event(ev: DynEvent) -> i32 {
    if ev is do {
        .header { id, flag: true } => id + 100i32,
        .pair(x, y) => x + y,
        .num(n) => n * 2i32,
        .ping => 7i32,
        _ => -99i32,
    }
}

-- Impure (non-Stable, non-P3) VariantPatternView verifying sequential fallback + `_`.
enum SmallTag { one, two }
impl Clone for SmallTag {
    fn clone(*self) -> SmallTag {
        self.* match {
            .one => SmallTag.one,
            .two => SmallTag.two,
        }
    }
}
impl Copy for SmallTag {}

struct CountingTagged {
    tag: SmallTag,
    val: i32,
    reads: *i32,
}

pure comptime fn counting_view(tag: Symbol) -> Type {
    tag match {
        .one => i32,
        .two => Tuple<i32, i32>,
        _ => NoReturn,
    }
}

impl VariantPatternView for CountingTagged {
    assoc Tag: Type = SmallTag;
    assoc View: pure comptime fn(Symbol) -> Type = counting_view;

    fn variant_pattern_view_tag(*self) -> SmallTag {
        let cur = self.reads.*.*;
        self.reads.*.* = cur + 1i32;
        self.tag.*
    }

    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) {
        inline if tag is do {
            .one => self.val.*,
            _ => (self.val.*, self.val.* + 1i32),
        }
    }
}

fn dispatch_impure(c: CountingTagged) -> i32 {
    if c is do {
        .one(10i32) => 1i32,
        .one(x) => x,
        .two(a, b) => a + b,
        _ => -1i32,
    }
}

fn main() -> i32 {
    let e1 = DynEvent { kind: .header, a: 5i32, b: 1i32 };
    let e2 = DynEvent { kind: .header, a: 5i32, b: 0i32 };
    let e3 = DynEvent { kind: .pair, a: 6i32, b: 7i32 };
    let e4 = DynEvent { kind: .num, a: 9i32, b: 0i32 };
    let e5 = DynEvent { kind: .ping, a: 0i32, b: 0i32 };
    let e6 = DynEvent { kind: .other, a: 0i32, b: 0i32 };

    if dispatch_dyn_event(e1) != 15i32 { return 1i32; }
    if dispatch_dyn_event(e2) != 5i32 { return 2i32; }
    if dispatch_dyn_event(e3) != 42i32 { return 3i32; }
    if dispatch_dyn_event(e4) != 10i32 { return 4i32; }
    if dispatch_dyn_event(e5) != 42i32 { return 5i32; }
    if dispatch_dyn_event(e6) != -1i32 { return 6i32; }

    let ct1 = comptime { eval_comptime_event(DynEvent { kind: .header, a: 5i32, b: 1i32 }) };
    let ct2 = comptime { eval_comptime_event(DynEvent { kind: .pair, a: 11i32, b: 22i32 }) };
    let ct3 = comptime { eval_comptime_event(DynEvent { kind: .num, a: 8i32, b: 0i32 }) };
    let ct4 = comptime { eval_comptime_event(DynEvent { kind: .ping, a: 0i32, b: 0i32 }) };
    if ct1 != 105i32 { return 7i32; }
    if ct2 != 33i32 { return 8i32; }
    if ct3 != 16i32 { return 9i32; }
    if ct4 != 7i32 { return 10i32; }

    var reads = 0i32;
    let c = CountingTagged { tag: SmallTag.two, val: 20i32, reads: reads.ref };
    if dispatch_impure(c) != 41i32 { return 11i32; }
    -- Impure view must re-observe per arm (3 arms tried before `.two` matches).
    if reads != 3i32 { return 12i32; }

    0i32
}
"#;

    let ir_o0 = emit_llvm_ir_o0("symbol_tag_dag", src);
    let dyn_ir = extract_fn_ir(&ir_o0, "dispatch_dyn_event");
    assert!(
        dyn_ir.contains("switch "),
        "expected LLVM `switch` on `Symbol` tag in `dispatch_dyn_event` at -O0, got:\n{dyn_ir}"
    );
    assert!(
        dyn_ir.contains("dag_arm"),
        "expected Decision DAG `dag_arm` blocks in `dispatch_dyn_event` at -O0, got:\n{dyn_ir}"
    );

    assert_eq!(
        build_and_run_exit_code("sym_ct_impure_o0", src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_exit_code("sym_ct_impure_o2", src, OptimizationLevel::O2),
        0
    );
}

#[test]
fn variant_pattern_view_compile_time_rejections() {
    let base_defs = r#"
enum NodeTag {
    function,
    eff_decl,
    add,
    nop,
}
impl Clone for NodeTag {
    fn clone(*self) -> NodeTag {
        self.* match {
            .function => NodeTag.function,
            .eff_decl => NodeTag.eff_decl,
            .add => NodeTag.add,
            .nop => NodeTag.nop,
        }
    }
}
impl Copy for NodeTag {}

struct FnData { name: i32, ret: i32 }
impl Clone for FnData {
    fn clone(*self) -> FnData { FnData { name: self.name.*, ret: self.ret.* } }
}
impl Copy for FnData {}

struct Node { tag: NodeTag, a: i32, b: i32 }
impl Clone for Node {
    fn clone(*self) -> Node { Node { tag: self.tag.*, a: self.a.*, b: self.b.* } }
}
impl Copy for Node {}

pure comptime fn node_view(tag: Symbol) -> Type {
    tag match {
        .function => FnData,
        .eff_decl => FnData,
        .add => Tuple<i32, i32>,
        .nop => void,
        _ => NoReturn,
    }
}

impl VariantPatternView for Node {
    assoc Tag: Type = NodeTag;
    assoc View: pure comptime fn(Symbol) -> Type = node_view;

    fn variant_pattern_view_tag(*self) -> NodeTag { self.tag.* }
    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) {
        inline if tag is do {
            .function => FnData { name: self.a.*, ret: self.b.* },
            .eff_decl => FnData { name: self.a.*, ret: self.b.* },
            .add => (self.a.*, self.b.*),
            _ => (),
        }
    }
}
unsafe impl StableVariantPatternView for Node {}
"#;

    // 1. Non-exhaustive closed-Tag match (missing `.nop`).
    let missing_variant = format!(
        "{base_defs}\nfn f(n: Node) -> i32 {{ if n is do {{ .function {{ name, ... }} => name, .eff_decl {{ name, ... }} => name, .add(x, y) => x + y }} }}\nfn main() -> i32 {{ 0i32 }}\n"
    );
    check_must_fail("missing_variant", &missing_variant, "nop");

    // 2. Unknown tag `.typo { ... }` rejected by Tag enum check.
    let unknown_tag = format!(
        "{base_defs}\nfn f(n: Node) -> i32 {{ if n is do {{ .typo {{ name, ... }} => name, _ => 0i32 }} }}\nfn main() -> i32 {{ 0i32 }}\n"
    );
    check_must_fail("unknown_tag", &unknown_tag, "has no variant `typo`");

    // 3. Non-symbol head on extended application pattern (`FnData { ... }` instead of `.function { ... }`).
    let non_sym_ext_app = format!(
        "{base_defs}\nfn f(n: Node) -> i32 {{ if n is do {{ FnData {{ name, ... }} => name, _ => 0i32 }} }}\nfn main() -> i32 {{ 0i32 }}\n"
    );
    check_must_fail(
        "non_sym_ext_app",
        &non_sym_ext_app,
        "requires a `.symbol` head",
    );

    // 4. Non-symbol head on application pattern (`FnData(x, y)` instead of `.add(x, y)`).
    let non_sym_app = format!(
        "{base_defs}\nfn f(n: Node) -> i32 {{ if n is do {{ FnData(x, y) => x + y, _ => 0i32 }} }}\nfn main() -> i32 {{ 0i32 }}\n"
    );
    check_must_fail("non_sym_app", &non_sym_app, "requires a `.symbol` head");

    // 5. `.tag { ... }` on non-enum struct that does NOT implement `VariantPatternView`.
    let no_impl = r#"
struct Plain { x: i32 }
fn f(p: Plain) -> i32 {
    if p is do {
        .foo { x } => x,
        _ => 0i32,
    }
}
fn main() -> i32 { 0i32 }
"#;
    check_must_fail(
        "no_impl",
        no_impl,
        "does not implement `VariantPatternView`",
    );

    // 6. Arity mismatch on `.add(x)` (expects 2, found 1).
    let arity_mismatch = format!(
        "{base_defs}\nfn f(n: Node) -> i32 {{ if n is do {{ .add(x) => x, _ => 0i32 }} }}\nfn main() -> i32 {{ 0i32 }}\n"
    );
    check_must_fail(
        "arity_mismatch",
        &arity_mismatch,
        "expects 2 field(s), found 1",
    );

    // 7. Payload on unit tag `.nop(x)`.
    let unit_tuple = format!(
        "{base_defs}\nfn f(n: Node) -> i32 {{ if n is do {{ .nop(x) => x, _ => 0i32 }} }}\nfn main() -> i32 {{ 0i32 }}\n"
    );
    check_must_fail(
        "unit_tuple",
        &unit_tuple,
        "unit variant `.nop` cannot be matched with a tuple payload pattern",
    );

    // 8. Fields on unit tag `.nop { x }`.
    let unit_struct = format!(
        "{base_defs}\nfn f(n: Node) -> i32 {{ if n is do {{ .nop {{ x }} => x, _ => 0i32 }} }}\nfn main() -> i32 {{ 0i32 }}\n"
    );
    check_must_fail(
        "unit_struct",
        &unit_struct,
        "unit variant `.nop` has no fields",
    );

    // 9. Missing `_` on open `Tag = Symbol` view.
    let open_missing_wild = r#"
struct OpenBox { tag: Symbol, v: i32 }
impl Clone for OpenBox {
    fn clone(*self) -> OpenBox { OpenBox { tag: self.tag.*, v: self.v.* } }
}
impl Copy for OpenBox {}
pure comptime fn open_view(t: Symbol) -> Type {
    t match {
        .a => i32,
        _ => NoReturn,
    }
}
impl VariantPatternView for OpenBox {
    assoc Tag: Type = Symbol;
    assoc View: pure comptime fn(Symbol) -> Type = open_view;
    fn variant_pattern_view_tag(*self) -> Symbol { self.tag.* }
    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) { self.v.* }
}
unsafe impl StableVariantPatternView for OpenBox {}
fn f(b: OpenBox) -> i32 {
    if b is do {
        .a(x) => x,
    }
}
fn main() -> i32 { 0i32 }
"#;
    check_must_fail("open_missing_wild", open_missing_wild, "non-exhaustive");
}

#[test]
fn issue_0381_variant_pattern_view_cross_module_enum_insertion_invalidates_cgu_cache() {
    let dir = temp_case_dir("issue_0381_variant_view_cache");
    let pkg_dir = dir.join("pkg");
    let src_dir = pkg_dir.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    fs::write(
        pkg_dir.join("package.fl"),
        r#"pub const PACKAGE = { namespace: "case", name: "incremental", version: "0.1.0", entry: "src/main.fl" }"#,
    )
    .expect("write package.fl");

    fs::write(
        src_dir.join("main.fl"),
        r#"use tokens.Token;

pub fn main() -> i32 {
    let item = Token { value: 42i32 }
    item match {
        .value(v) => v,
        _ => 7i32,
    }
}
"#,
    )
    .expect("write main.fl");

    let tokens_before = r#"pub enum TokenTag {
    empty,
    value,
    other,
}

pub struct Token {
    pub value: i32,
}

pub pure comptime fn Payload(tag: Symbol) -> Type {
    if tag == .value { i32 } else { void }
}

impl VariantPatternView for Token {
    assoc Tag: Type = TokenTag;
    assoc View: pure comptime fn(Symbol) -> Type = Payload;

    fn variant_pattern_view_tag(*self) -> TokenTag {
        if self.value.* > 0i32 { .value } else { .empty }
    }

    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) {
        inline if tag == .value { self.value.* } else { () }
    }
}

unsafe impl StableVariantPatternView for Token {}
"#;
    let tokens_after = tokens_before.replace("    empty,\n", "    empty,\n    marker,\n");
    let tokens_path = src_dir.join("tokens.fl");
    fs::write(&tokens_path, tokens_before).expect("write initial tokens.fl");

    let shared_cache = dir.join("shared_cache");
    let fresh_cache = dir.join("fresh_cache");
    let bin = dir.join("app");
    let opts = FcuBuildOptions {
        opt_level: OptimizationLevel::O0,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };

    let run_build = |cache: &std::path::Path| -> i32 {
        build_path_fcu(&pkg_dir, &sysroot_dir(), cache, &bin, opts.clone())
            .unwrap_or_else(|e| panic!("build failed with cache {}: {e}", cache.display()));
        let out = Command::new(&bin).output().expect("run built binary");
        out.status.code().unwrap_or(-1)
    };

    assert_eq!(run_build(&shared_cache), 42, "initial build exit code");

    fs::write(&tokens_path, tokens_after).expect("write edited tokens.fl");
    assert_eq!(
        run_build(&shared_cache),
        42,
        "incremental build after enum variant insertion must not reuse stale .flobj"
    );
    assert_eq!(run_build(&fresh_cache), 42, "fresh build exit code");
}
