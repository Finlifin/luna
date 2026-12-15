//! Regression tests for Wave 16 (`Issue 0176`) in `fcu_elab`:
//! - Rejects parametric error-row forgery across all 4 `w47_4m` vectors:
//!   `![AErr] -> ![E]`, `![A] -> ![B]`, `![E] -> ![BErr]`, and `if` branch join.
//! - Rejects `w47_4l` comptime `ct_transmute_err` at definition site (never evaluating
//!   an ill-typed `AErr`-as-`BErr` payload in the VM).
//! - Rejects sibling bypass paths (`error e`, `e!`, `e! {}`, `if` same-branch/diverging-branch,
//!   `when`, and nested `?![E] i32` wrapper coercion).
//! - Accepts legitimate parametric widening (`![A] -> ![A, B]`, `![AErr] -> ![AErr, E]`),
//!   PTC-proven equalities (`requires A == B`), and handled/propagated generic errors.

use ast_lowering::lower_to_hir;
use fcu::{Fcu, PackageId};
use fcu_elab::{collect_package_check_roots, elaborate_and_check_fcu, ingest_single_hir_package};
use hir::{HirArena, Package};
use resolve::{Resolver, build_module_tree};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};

const PRELUDE: &str = r#"
pub typealias Any = .Any'builtin;
pub typealias Type = .Type'builtin;
pub typealias void = .void'builtin;
pub typealias bool = .bool'builtin;
pub typealias i32 = .i32'builtin;
pub typealias u64 = .u64'builtin;
pub typealias str = .str'builtin;
"#;

fn lower_source<'hir>(arena: &'hir HirArena, src: &str) -> Package<'hir> {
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
        arena,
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
    package
}

fn elaborate_source(src: &str) -> Vec<(Option<u32>, String)> {
    let full = format!("{PRELUDE}\n{src}");
    let arena = HirArena::new();
    let pkg = lower_source(&arena, &full);
    let mut fcu = Fcu::new(1);
    ingest_single_hir_package(&mut fcu, "app", "lib.fl", &pkg);
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    let report = elaborate_and_check_fcu(&fcu, &roots, false, 1);
    report
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == fcu::Severity::Error)
        .map(|d| (d.code, d.message))
        .collect()
}

#[test]
fn issue_0176_rejects_all_w47_4m_and_sibling_error_row_forgery_vectors() {
    let common = r#"
struct AErr { raw: u64 }
struct BErr { ptr: *i32 }

fn make_a(v: u64) -> ![AErr] i32 { error AErr { raw: v } }
fn id_rt(x: ![E] i32) -> &x ![E] i32 where E, { x }
"#;

    let bad_cases: &[(&str, &str)] = &[
        (
            "w47_4m_v1_concrete_to_generic",
            r#"
pub fn v1_concrete_to_generic(v: u64) -> ![E] i32 where E, {
    make_a(v)
}
"#,
        ),
        (
            "w47_4m_v2_generic_to_generic",
            r#"
pub fn v2_generic_to_generic(x: ![A] i32) -> &x ![B] i32 where A, B, {
    id_rt(x)
}
"#,
        ),
        (
            "w47_4m_v3_generic_to_concrete",
            r#"
pub fn v3_generic_to_concrete(x: ![E] i32) -> &x ![BErr] i32 where E, {
    id_rt(x)
}
"#,
        ),
        (
            "w47_4m_v4_if_join",
            r#"
pub fn v4_if_join(c: bool, v: u64) -> ![E] i32 where E, {
    if c { make_a(v) } else { 0i32 }
}
"#,
        ),
        (
            "if_both_branches_same_wrong_error",
            r#"
pub fn if_both_wrong(c: bool, v: u64) -> ![E] i32 where E, {
    if c { make_a(v) } else { make_a(v) }
}
"#,
        ),
        (
            "if_diverging_branch_wrong_else_error",
            r#"
pub fn if_div_wrong(c: bool, v: u64) -> ![E] i32 where E, {
    if c { return 0i32; } else { make_a(v) }
}
"#,
        ),
        (
            "when_wrong_error_branch",
            r#"
pub fn when_wrong(c: bool, v: u64) -> ![E] i32 where E, {
    when {
        c => make_a(v),
        else => 0i32,
    }
}
"#,
        ),
        (
            "nested_optional_error_wrapper",
            r#"
pub fn opt_err_wrong(v: u64) -> ?![E] i32 where E, {
    make_a(v)
}
"#,
        ),
        (
            "error_new_concrete_into_generic",
            r#"
pub fn err_new_c2g(a: AErr) -> ![E] i32 where E, {
    error a
}
"#,
        ),
        (
            "error_new_generic_into_concrete",
            r#"
pub fn err_new_g2c(e: E) -> &e ![BErr] i32 where E, {
    error e
}
"#,
        ),
        (
            "error_new_generic_into_other_generic",
            r#"
pub fn err_new_g2g(a: A) -> &a ![B] i32 where A, B, {
    error a
}
"#,
        ),
        (
            "error_new_into_plain_rigid",
            r#"
pub fn err_new_plain_rigid(a: AErr) -> R where R, {
    error a
}
"#,
        ),
        (
            "error_propagate_concrete_into_generic",
            r#"
pub fn prop_c2g(v: u64) -> ![E] i32 where E, {
    let x = make_a(v)!;
    x
}
"#,
        ),
        (
            "error_propagate_generic_into_other_generic",
            r#"
pub fn prop_g2g(x: ![A] i32) -> ![B] i32 where A, B, {
    let y = x!;
    y
}
"#,
        ),
        (
            "error_propagate_generic_into_non_error",
            r#"
pub fn prop_g2plain(x: ![E] i32) -> i32 where E, {
    let y = x!;
    y
}
"#,
        ),
        (
            "error_handle_partial_unhandled_concrete_into_generic",
            r#"
pub fn handle_c2g(v: u64) -> ![E] i32 where E, {
    make_a(v)! {}
}
"#,
        ),
        (
            "error_handle_partial_unhandled_generic_into_other_generic",
            r#"
pub fn handle_g2g(x: ![A] i32) -> ![B] i32 where A, B, {
    x! {}
}
"#,
        ),
        (
            "error_handle_partial_unhandled_generic_into_non_error",
            r#"
pub fn handle_g2plain(x: ![E] i32) -> i32 where E, {
    x! {}
}
"#,
        ),
    ];

    for &(label, body) in bad_cases {
        let src = format!("{common}\n{body}");
        let errors = elaborate_source(&src);
        assert!(
            !errors.is_empty(),
            "case `{label}` must be rejected at definition site, got 0 errors"
        );
    }
}

#[test]
fn issue_0176_rejects_w47_4l_comptime_transmute_at_definition_site() {
    let src = r#"
struct AErr { raw: u64 }
struct BErr { msg: str }

comptime fn id_err(x: ![E] i32) -> ![E] i32 where E, { x }
comptime fn ct_transmute_err(x: ![A] i32) -> ![B] i32 where A, B, { id_err(x) }

comptime fn run_transmute() -> str {
    let ea: ![AErr] i32 = error AErr { raw: 0x12345678u64 };
    let eb: ![BErr] i32 = ct_transmute_err<.A = AErr, .B = BErr>(ea);
    eb match {
        _! => "ok",
        error b => b.msg,
    }
}

pub const BAD: str = run_transmute();
"#;
    let errors = elaborate_source(src);
    assert!(
        errors.iter().any(|(code, _)| *code == Some(2202)),
        "expected definition-site E2202 on `ct_transmute_err`, got: {errors:#?}"
    );
    assert!(
        !errors
            .iter()
            .any(|(_, msg)| msg.contains("field owner mismatch")),
        "comptime VM must never execute the forged AErr->BErr coercion, got: {errors:#?}"
    );
}

#[test]
fn issue_0176_positive_parametric_and_ptc_proven_error_rows_succeed() {
    let ok_src = r#"
struct AErr { raw: u64 }

fn make_a(v: u64) -> ![AErr] i32 { error AErr { raw: v } }

pub fn widen_generic(x: ![A] i32) -> &x ![A, B] i32 where A, B, {
    x
}

pub fn widen_concrete_plus_generic(v: u64) -> ![AErr, E] i32 where E, {
    make_a(v)
}

pub fn if_join_valid(c: bool, v: u64) -> ![AErr, E] i32 where E, {
    if c { make_a(v) } else { 0i32 }
}

pub fn ptc_eq_coerce(x: ![A] i32) -> &x ![B] i32
where
    A,
    B,
    requires A == B,
{
    x
}

pub fn ptc_eq_widen(x: ![A] i32) -> &x ![B, C] i32
where
    A,
    B,
    C,
    requires A == B,
{
    x
}

pub fn ptc_eq_error_new(a: A) -> &a ![B] i32
where
    A,
    B,
    requires A == B,
{
    error a
}

pub fn ptc_eq_propagate(x: ![A] i32) -> &x ![B] i32
where
    A,
    B,
    requires A == B,
{
    let y = x!;
    y
}

pub fn generic_error_new_same(e: E) -> &e ![E] i32 where E, {
    error e
}

pub fn generic_propagate_subset(x: ![E] i32) -> &x ![E, AErr] i32 where E, {
    let y = x!;
    y
}

pub fn generic_handle_wildcard(x: ![E] i32) -> i32 where E, {
    x! {
        _ => 0i32,
    }
}
"#;
    let errors = elaborate_source(ok_src);
    assert!(
        errors.is_empty(),
        "valid parametric & PTC-proven error-row conversions must succeed, got: {errors:#?}"
    );
}
