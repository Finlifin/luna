//! Regression tests for Wave 12 frontend soundness fixes in `fcu_elab`:
//! - Issue 0161 (Liskov dual of `0158`): Trait `impl` postcondition (`ensures`) behavioral
//!   subtyping (`impl_ensures => trait_ensures`):
//!   - Rejects trait `impl` methods that omit or weaken `ensures` postconditions declared on
//!     the trait method (`E2202`).
//!   - Allows repeating identical `ensures` (including renamed return bindings and flipped
//!     inequalities), strengthening `ensures`, adding `ensures` when the trait has none, and
//!     proving `trait_ensures` from `impl_ensures` combined with `trait_requires`.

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
pub typealias i64 = .i64'builtin;
pub typealias u32 = .u32'builtin;
pub typealias u64 = .u64'builtin;
pub typealias usize = .usize'builtin;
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
fn issue_0161_impl_omitting_or_weakening_ensures_rejected_e2202() {
    let bad_cases: &[(&str, &str)] = &[
        (
            "so0158b_verified_impl_omits_ensures",
            r#"
trait PosOut {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0i32;
}
struct Bad {}
impl PosOut for Bad {
    verified fn get_pos(*self) -> result: i32 { -5i32 }
}
"#,
        ),
        (
            "so0158d_verified_impl_weakens_gt0_to_ge0",
            r#"
trait PosOut {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0i32;
}
struct Bad {}
impl PosOut for Bad {
    verified fn get_pos(*self) -> result: i32 where ensures result >= 0i32 { 0i32 }
}
"#,
        ),
        (
            "safe_impl_omits_ensures",
            r#"
trait NonZeroOut {
    fn get_nz(*self) -> result: i32 where ensures result != 0i32;
}
struct Bad {}
impl NonZeroOut for Bad {
    fn get_nz(*self) -> result: i32 { 0i32 }
}
"#,
        ),
        (
            "impl_drops_second_conjunct_of_trait_ensures",
            r#"
trait BoundedOut {
    verified fn get_b(*self) -> result: i32 where ensures result > 0i32 and result < 100i32;
}
struct Bad {}
impl BoundedOut for Bad {
    verified fn get_b(*self) -> result: i32 where ensures result > 0i32 { 500i32 }
}
"#,
        ),
        (
            "impl_weakens_upper_bound_lt10_to_lt20",
            r#"
trait SmallOut {
    verified fn get_small(*self) -> result: i32 where ensures result < 10i32;
}
struct Bad {}
impl SmallOut for Bad {
    verified fn get_small(*self) -> result: i32 where ensures result < 20i32 { 15i32 }
}
"#,
        ),
    ];

    for &(label, src) in bad_cases {
        let errors = elaborate_source(src);
        assert!(
            errors.iter().any(|(code, _)| *code == Some(2202)),
            "case `{label}` must reject omitted/weakened impl `ensures` with E2202, got: {errors:#?}"
        );
    }
}

#[test]
fn issue_0161_matching_renamed_and_strengthened_impl_ensures_accepted() {
    let ok_src = r#"
trait PosOut {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0i32;
}

-- 1. Exact matching `ensures`.
struct Exact {}
impl PosOut for Exact {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0i32 { 42i32 }
}

-- 2. Renamed return binding + flipped inequality (`0 < out` == `out > 0`).
struct RenamedFlipped {}
impl PosOut for RenamedFlipped {
    verified fn get_pos(*self) -> out: i32 where ensures 0i32 < out { 42i32 }
}

-- 3. Strengthened bound (`out > 5` implies `result > 0`).
struct Stronger {}
impl PosOut for Stronger {
    verified fn get_pos(*self) -> out: i32 where ensures out > 5i32 { 42i32 }
}

-- 4. Extra conjunct (`result > 0 and result < 100` implies `result > 0`).
struct ExtraConjunct {}
impl PosOut for ExtraConjunct {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0i32 and result < 100i32 { 42i32 }
}

-- 5. Relational implication using trait `requires` (`d > 0` + `result >= d` => `result > 0`).
trait PosFromArg {
    verified fn bump(*self, d: i32) -> result: i32 where requires d > 0i32, ensures result > 0i32;
}
struct IdPos {}
impl PosFromArg for IdPos {
    verified fn bump(*self, d: i32) -> out: i32 where requires d > 0i32, ensures out >= d { d }
}

-- 6. Impl adding `ensures` when trait declares none.
trait AnyOut {
    verified fn get_any(*self) -> result: i32;
}
struct StrictImpl {}
impl AnyOut for StrictImpl {
    verified fn get_any(*self) -> result: i32 where ensures result > 0i32 { 42i32 }
}

pub verified fn main_ok() -> i32 {
    var a = Exact {};
    var b = RenamedFlipped {};
    var c = Stronger {};
    var d = ExtraConjunct {};
    var e = IdPos {};
    var f = StrictImpl {};
    a.as(PosOut).get_pos()
        + b.as(PosOut).get_pos()
        + c.as(PosOut).get_pos()
        + d.as(PosOut).get_pos()
        + e.as(PosFromArg).bump(5i32)
        + f.as(AnyOut).get_any()
}
"#;
    let errors = elaborate_source(ok_src);
    assert!(
        errors.is_empty(),
        "matching, renamed, and strengthened trait impl `ensures` must succeed, got: {errors:#?}"
    );
}
