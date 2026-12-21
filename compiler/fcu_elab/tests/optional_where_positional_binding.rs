//! Regression tests for `bind_type_inputs` positional binding over leading
//! optional defaulted `where` parameters (Stage-0 / Stage-1 parity with
//! `compiler-neo/elab/src/infra_binders.fl:394-413`).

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
pub typealias u32 = .u32'builtin;
pub typealias i32 = .i32'builtin;

pub trait Alloc {}
pub struct DefaultAlloc {
    const GLOBAL: DefaultAlloc = DefaultAlloc {}
    pub const default: *DefaultAlloc = GLOBAL.ref;
}
impl Alloc for DefaultAlloc {}

pub struct ArenaAlloc { tag: u32 }
impl Alloc for ArenaAlloc {}

pub struct Map where
    .A: Type = DefaultAlloc,
    requires A :- Alloc,
    quote .allocator: lift *A = DefaultAlloc.default,
{
    count: u32,
}

pub struct Span where
    .A: Type = DefaultAlloc,
    requires A :- Alloc,
    quote .allocator: lift *A = DefaultAlloc.default,
    quote map: *Map<.A = A, .allocator = allocator>,
    quote file: u32,
{
    start: u32,
}

pub typealias AliasBox<.A: Type = DefaultAlloc, T: Type> = T;
"#;

fn check_program(body: &str) -> Vec<(Option<u32>, String)> {
    let src = format!("{PRELUDE}\n{body}\n");
    let arena = HirArena::new();
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut vfs = vfs::Vfs::new("app", "/app".into());
    let sf = map.new_source_file(FileName::Custom("app/lib.fl".into()), src);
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
        "HIR lowering errors: {:?}",
        diagnostics.diagnostics()
    );

    let mut fcu = Fcu::new(1);
    let _ingest = ingest_single_hir_package(&mut fcu, "app", "lib.fl", &package);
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
fn positional_args_skip_leading_optional_default_where_params() {
    let errs = check_program(
        r#"
pub fn use_default(file: u32) -> u32 {
    let map = Map { count: 1u32 };
    let sp: Span<map.ref, file> = Span<map.ref, file> { start: 7u32 };
    let v: AliasBox<u32> = sp.start;
    v
}

pub fn use_arena_trailing_named(file: u32) -> u32 {
    let arena = ArenaAlloc { tag: 1u32 };
    let map = Map<.A = ArenaAlloc, .allocator = arena.ref> { count: 2u32 };
    let sp: Span<map.ref, file, .A = ArenaAlloc, .allocator = arena.ref> =
        Span<map.ref, file, .A = ArenaAlloc, .allocator = arena.ref> { start: 9u32 };
    let v: AliasBox<u32, .A = ArenaAlloc> = sp.start;
    v
}

pub fn use_arena_leading_named(file: u32) -> u32 {
    let arena = ArenaAlloc { tag: 2u32 };
    let map = Map<.A = ArenaAlloc, .allocator = arena.ref> { count: 3u32 };
    let sp: Span<.A = ArenaAlloc, .allocator = arena.ref, map.ref, file> =
        Span<.A = ArenaAlloc, .allocator = arena.ref, map.ref, file> { start: 11u32 };
    sp.start
}
"#,
    );
    assert!(
        errs.is_empty(),
        "expected positional args to skip leading optional defaulted params cleanly, got: {errs:?}"
    );
}

#[test]
fn positional_arg_cannot_fill_optional_default_param() {
    let errs = check_program(
        r#"
pub fn bad_positional_optional(file: u32) -> u32 {
    let map = Map { count: 1u32 };
    let sp = Span<DefaultAlloc, map.ref, file> { start: 1u32 };
    sp.start
}
"#,
    );
    assert!(
        errs.iter().any(|(code, _)| *code == Some(2267)),
        "expected E2267 too many positional arguments when filling optional defaulted param positionally, got: {errs:?}"
    );
}

#[test]
fn duplicate_named_optional_param_still_rejected() {
    let errs = check_program(
        r#"
pub fn bad_duplicate_named(file: u32) -> u32 {
    let arena = ArenaAlloc { tag: 1u32 };
    let map = Map<.A = ArenaAlloc, .allocator = arena.ref> { count: 1u32 };
    let sp = Span<map.ref, file, .A = ArenaAlloc, .A = DefaultAlloc, .allocator = arena.ref> {
        start: 1u32,
    };
    sp.start
}
"#,
    );
    assert!(
        errs.iter().any(|(code, _)| *code == Some(2266)),
        "expected E2266 duplicate argument, got: {errs:?}"
    );
}
