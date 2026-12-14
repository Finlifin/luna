//! End-to-end parsed-Flurry regression tests for Issue 0064:
//! Multi-parameter trait coherence & specialization precision over full head
//! `(subject, trait_args...)` (`docs/traits/coherence.md#L50`,
//! `docs/traits/implementation-resolution.md#L63`).

use ast_lowering::lower_to_hir;
use fcu::{Fcu, PackageId};
use fcu_elab::{collect_package_check_roots, elaborate_and_check_fcu, ingest_single_hir_package};
use hir::{HirArena, Package};
use resolve::{Resolver, build_module_tree};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};

const PRELUDE: &str = r#"
pub typealias Type = .Type'builtin;
pub typealias i32 = .i32'builtin;
pub typealias u64 = .u64'builtin;
"#;

fn elaborate_source(src: &str) -> fcu_elab::ElabReport {
    let arena = HirArena::new();
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut vfs = vfs::Vfs::new("app", "/app".into());
    let sf = map.new_source_file(FileName::Custom("app/lib.fl".into()), src.into());
    let id = vfs.add_file("lib.fl".into(), sf);
    vfs.selected_root = Some(id);

    let module_tree = build_module_tree(&map, &diagnostics, &mut vfs);
    assert!(
        !diagnostics.has_errors(),
        "parse errors: {:?}",
        diagnostics.diagnostics()
    );
    assert!(
        module_tree.errors.is_empty(),
        "resolve errors: {:?}",
        module_tree.errors
    );

    let mut package = Package::new();
    let mut resolver = Resolver::new(&module_tree);
    let ast = vfs.get_ast(id).expect("parsed AST");
    let file_scope = module_tree.file_scopes[&id];
    lower_to_hir(
        ast,
        id,
        &arena,
        &map,
        &diagnostics,
        &mut package,
        &mut resolver,
        file_scope,
    );
    assert!(
        !diagnostics.has_errors(),
        "lowering errors: {:?}",
        diagnostics.diagnostics()
    );

    let mut fcu = Fcu::new(1);
    let _ingest = ingest_single_hir_package(&mut fcu, "app", "lib.fl", &package);
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    elaborate_and_check_fcu(&fcu, &roots, false, 1)
}

#[test]
fn multiparam_specialization_convert_i32_for_i32_over_convert_t_for_i32_accepted() {
    let src = format!(
        r#"{PRELUDE}
pub trait Convert where To: Type {{
    fn conv(*self) -> i32;
}}

impl Convert<T> for i32 where T: Type {{
    fn conv(*self) -> i32 = 1i32;
}}

impl Convert<i32> for i32 {{
    fn conv(*self) -> i32 = 2i32;
}}

pub fn main() -> i32 {{
    let x: i32 = 10i32;
    x.ref.as(Convert<i32>).conv() + x.ref.as(Convert<u64>).conv()
}}
"#
    );

    let report = elaborate_source(&src);
    assert!(
        !report.has_errors(),
        "valid multi-parameter specialization must be accepted without E2601, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn multiparam_equal_precision_overlap_convert_i32_for_t_and_convert_u_for_i32_rejected() {
    let src = format!(
        r#"{PRELUDE}
pub trait Convert where To: Type {{
    fn conv(*self) -> i32;
}}

impl Convert<i32> for T where T: Type {{
    fn conv(*self) -> i32 = 1i32;
}}

impl Convert<U> for i32 where U: Type {{
    fn conv(*self) -> i32 = 2i32;
}}

fn run_conv(x: *A) -> i32
where A: Type, requires A :- Convert<i32>
{{
    x.conv()
}}

pub fn main() -> i32 {{
    let x: i32 = 10i32;
    run_conv(x.ref)
}}
"#
    );

    let report = elaborate_source(&src);
    assert!(
        report.has_errors(),
        "equal-precision overlapping multi-parameter impls must be rejected with E2601"
    );
    let has_e2601 = report
        .diagnostics
        .iter()
        .any(|d| d.code == Some(2601) && d.message.contains("COHERENCE_OVERLAP"));
    assert!(
        has_e2601,
        "expected E2601 COHERENCE_OVERLAP diagnostic, got: {:?}",
        report.diagnostics
    );
}
