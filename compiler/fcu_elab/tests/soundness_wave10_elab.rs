//! Regression tests for Wave 10 frontend soundness fixes in `fcu_elab`:
//! - Issue 0158: Trait `impl` behavioral subtyping (Liskov Substitution Principle):
//!   - Rejects trait `impl` methods that add or strengthen runtime `requires` preconditions beyond
//!     what the trait method declares (`E2202`).
//!   - Rejects non-`verified` `impl` methods implementing a `verified fn` trait method (`E2202`).
//!   - Allows repeating identical `requires` (including renamed parameters / flipped inequalities)
//!     or weakening `requires` (e.g. trait `d > 10` -> impl `d > 0`, `d != 0`, or omitted).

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

fn elaborate_source_with_fcu(src: &str) -> (Fcu, Vec<(Option<u32>, String)>) {
    let full = format!("{PRELUDE}\n{src}");
    let arena = HirArena::new();
    let pkg = lower_source(&arena, &full);
    let mut fcu = Fcu::new(1);
    ingest_single_hir_package(&mut fcu, "app", "lib.fl", &pkg);
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    let report = elaborate_and_check_fcu(&fcu, &roots, false, 1);
    let errors = report
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == fcu::Severity::Error)
        .map(|d| (d.code, d.message))
        .collect();
    (fcu, errors)
}

fn elaborate_source(src: &str) -> Vec<(Option<u32>, String)> {
    elaborate_source_with_fcu(src).1
}

#[test]
fn issue_0158_impl_strengthening_requires_or_dropping_verified_rejected_e2202() {
    let bad_cases: &[(&str, &str)] = &[
        (
            "verified_impl_adds_requires_beyond_unconstrained_trait",
            r#"
trait DivOp {
    verified fn div_it(*self, d: i32) -> i32;
}
struct Impl {}
impl DivOp for Impl {
    verified fn div_it(*self, d: i32) -> i32 where requires d > 0i32 {
        100i32 / d
    }
}
"#,
        ),
        (
            "safe_impl_adds_requires_beyond_unconstrained_trait",
            r#"
trait Op {
    fn compute(*self, x: i32) -> i32;
}
struct Impl {}
impl Op for Impl {
    fn compute(*self, x: i32) -> i32 where requires x != 0i32 {
        x
    }
}
"#,
        ),
        (
            "impl_tightens_lower_bound_from_gt0_to_gt10",
            r#"
trait PosOp {
    verified fn work(*self, d: i32) -> i32 where requires d > 0i32;
}
struct Impl {}
impl PosOp for Impl {
    verified fn work(*self, d: i32) -> i32 where requires d > 10i32 {
        100i32 / d
    }
}
"#,
        ),
        (
            "impl_adds_extra_conjunct_to_trait_requires",
            r#"
trait RangeOp {
    verified fn work(*self, a: i32, b: i32) -> i32 where requires a > 0i32;
}
struct Impl {}
impl RangeOp for Impl {
    verified fn work(*self, a: i32, b: i32) -> i32 where requires a > 0i32 and b > 0i32 {
        a + b
    }
}
"#,
        ),
        (
            "impl_drops_verified_modifier_required_by_trait",
            r#"
trait VerifiedOp {
    verified fn check(*self, x: i32) -> i32;
}
struct Impl {}
impl VerifiedOp for Impl {
    fn check(*self, x: i32) -> i32 {
        x
    }
}
"#,
        ),
    ];

    for &(label, src) in bad_cases {
        let errors = elaborate_source(src);
        assert!(
            errors.iter().any(|(code, _)| *code == Some(2202)),
            "case `{label}` must reject stricter impl contract with E2202, got: {errors:#?}"
        );
    }
}

#[test]
fn issue_0158_matching_renamed_and_weakened_impl_requires_accepted() {
    let ok_src = r#"
trait DivOp {
    verified fn div_it(*self, d: i32) -> i32 where requires d > 10i32;
}

-- 1. Exact match with renamed parameter and flipped inequality (`10 < x` == `x > 10`).
struct ExactRenamed {}
impl DivOp for ExactRenamed {
    verified fn div_it(*self, x: i32) -> i32 where requires 10i32 < x {
        100i32 / x
    }
}

-- 2. Weakened bound (`d > 0` implied by `d > 10`).
struct WeakenedPos {}
impl DivOp for WeakenedPos {
    verified fn div_it(*self, d: i32) -> i32 where requires d > 0i32 {
        100i32 / d
    }
}

-- 3. Weakened to `d != 0` (implied by `d > 10`).
struct WeakenedNonZero {}
impl DivOp for WeakenedNonZero {
    verified fn div_it(*self, d: i32) -> i32 where requires d != 0i32 {
        if d == -1i32 { 0i32 } else { 100i32 / d }
    }
}

-- 4. Weakened completely (omitted `requires`).
struct Unconstrained {}
impl DivOp for Unconstrained {
    verified fn div_it(*self, _d: i32) -> i32 {
        42i32
    }
}

-- 5. Generic verified caller discharging trait `requires d > 10`.
pub verified fn call_gen(op: *T, d: i32) -> i32
where
    T :- DivOp,
    requires d > 10i32,
{
    op.as(DivOp).div_it(d)
}

pub verified fn main_ok() -> i32 {
    var a = ExactRenamed {};
    var b = WeakenedPos {};
    var c = WeakenedNonZero {};
    var u = Unconstrained {};
    call_gen<ExactRenamed>(a.ref, 20i32)
        + call_gen<WeakenedPos>(b.ref, 20i32)
        + call_gen<WeakenedNonZero>(c.ref, 20i32)
        + call_gen<Unconstrained>(u.ref, 20i32)
}
"#;
    let errors = elaborate_source(ok_src);
    assert!(
        errors.is_empty(),
        "matching, renamed, and weakened trait impl `requires` must succeed, got: {errors:#?}"
    );
}

#[test]
fn issue_0156_bodyless_trait_method_with_requires_publishes_contract_only_body_ir() {
    let src = r#"
pub trait PosOp {
    verified fn op(*self, x: i32) -> i32 where requires x > 0i32;
}
"#;
    let (fcu, errors) = elaborate_source_with_fcu(src);
    assert!(
        errors.is_empty(),
        "bodyless trait method with `requires` must elaborate cleanly, got: {errors:#?}"
    );
    let mut op_decl = None;
    for raw in 0..fcu.decls.decl_count() {
        let d = semantic_pool::DeclId(raw);
        if let Some(m) = fcu.decls.meta(d)
            && m.kind == fcu::DeclKind::Method
            && fcu.pool.sym_str(m.name) == "op"
        {
            op_decl = Some(d);
            break;
        }
    }
    let op_decl = op_decl.expect("trait method `op` decl");
    let body = fcu
        .body_store
        .get(fcu.decls.bodies.get(op_decl.0))
        .expect("contract-only BodyIr must be published for bodyless trait method with `requires`");
    assert!(
        !body.root.is_some(),
        "contract-only BodyIr must have root == ExprId::NONE"
    );
    assert_eq!(
        body.header.param_count, 2,
        "contract-only BodyIr must preserve self + explicit params"
    );
    assert!(
        !body.contracts.preconditions.is_empty(),
        "contract-only BodyIr must contain elaborated `requires` preconditions"
    );
}

#[test]
fn trait_view_preconditions_compare_projected_formals() {
    let sample = r#"
pub typealias MemoryView = .MemoryView'builtin;
spec fn separate(a: MemoryView, b: MemoryView) -> bool { true }
trait Sink {
    fn write(*self, src: *u32, dst: *u32) where requires separate(src'reach, dst'reach);
}
struct Buffer {}
impl Sink for Buffer {
    fn write(*self, a: *u32, b: *u32) where requires separate(a'reach, b'reach) {}
}
"#;
    let errors = elaborate_source(sample);
    assert!(errors.is_empty(), "renamed projection: {errors:#?}");
    for projection in ["a'reach", "b'cell"] {
        let errors = elaborate_source(&sample.replace("b'reach", projection));
        assert!(
            errors
                .iter()
                .any(|(code, msg)| *code == Some(2202) && msg.contains("stricter")),
            "changed projection {projection}: {errors:#?}"
        );
    }
}
