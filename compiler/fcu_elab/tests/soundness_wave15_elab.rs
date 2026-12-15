//! Regression tests for Wave 15 (`Issue 0172`) in `fcu_elab` + `comptime_vm`:
//! - Official spec counterexample `BrokenStorageType(.real)` (`solver-protocol.md:74-84`) is
//!   rejected when `ensures result == u32 or result == f32` fails, while `(.integer)` succeeds.
//! - `LiePos(1)` (`ensures result > 0 { x - 100 }`) is rejected, while `LiePos(200)` succeeds.
//! - `bad_req(0)` (`requires (10 / d) == 5`) propagates division-by-zero instead of swallowing it,
//!   while `bad_req(2)` succeeds.
//! - Multiple `ensures` clauses on the same `comptime fn` share `BodyHeader::result_local` and
//!   reject when any clause fails.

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
pub typealias u32 = .u32'builtin;
pub typealias f32 = .f32'builtin;
pub typealias usize = .usize'builtin;
pub typealias Integer = .Integer'builtin;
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
fn issue_0172_comptime_ensures_violations_and_requires_div_zero_rejected() {
    let bad_cases: &[(&str, &str)] = &[
        (
            "broken_storage_type_real",
            r#"
enum StorageKind { integer, real }

pure comptime fn BrokenStorageType(kind: StorageKind) -> result: Type
where ensures result == u32 or result == f32
{
    kind match {
        .integer => u32,
        .real => bool,
    }
}

pub const BAD_TY: Type = BrokenStorageType(.real);
"#,
        ),
        (
            "lie_pos_int_ensures",
            r#"
pure comptime fn LiePos(x: Integer) -> result: Integer
where ensures result > 0
{
    x - 100
}

pub const BAD_VAL: Integer = LiePos(1);
"#,
        ),
        (
            "multi_ensures_second_fails",
            r#"
pure comptime fn Bounded(x: i32) -> result: i32
where
    ensures result > 0i32,
    ensures result < 10i32,
{
    x
}

pub const BAD_BOUND: i32 = Bounded(50i32);
"#,
        ),
        (
            "requires_div_by_zero_not_swallowed",
            r#"
pure comptime fn bad_req(d: i32) -> i32
where requires (10i32 / d) == 5i32
{
    42i32
}

pub const BAD_REQ: i32 = bad_req(0i32);
"#,
        ),
    ];

    for &(label, src) in bad_cases {
        let errors = elaborate_source(src);
        assert!(
            !errors.is_empty(),
            "case `{label}` must be rejected at comptime, got 0 errors"
        );
    }
}

#[test]
fn issue_0172_valid_comptime_ensures_and_requires_succeed() {
    let ok_src = r#"
enum StorageKind { integer, real }

pure comptime fn BrokenStorageType(kind: StorageKind) -> result: Type
where ensures result == u32 or result == f32
{
    kind match {
        .integer => u32,
        .real => bool,
    }
}

pure comptime fn LiePos(x: Integer) -> result: Integer
where ensures result > 0
{
    x - 100
}

pure comptime fn Bounded(x: i32) -> result: i32
where
    ensures result > 0i32,
    ensures result < 10i32,
{
    x
}

pure comptime fn bad_req(d: i32) -> i32
where requires (10i32 / d) == 5i32
{
    42i32
}

pub const OK_TY: Type = BrokenStorageType(.integer);
pub const OK_POS: Integer = LiePos(200);
pub const OK_BOUND: i32 = Bounded(5i32);
pub const OK_REQ: i32 = bad_req(2i32);
"#;
    let errors = elaborate_source(ok_src);
    assert!(
        errors.is_empty(),
        "valid comptime `ensures` and `requires` calls must succeed, got: {errors:#?}"
    );
}
