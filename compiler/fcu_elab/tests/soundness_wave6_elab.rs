//! Regression tests for Wave 6 frontend soundness fixes in `fcu_tyres` and `fcu_elab`:
//! - Issue 0110: Direct struct literal with capturing contextual closure (`Holder { f: |x| x + base }`)
//!   infers `c: Type.vars.Closure` to `ClosureContextValue([i32])`.
//! - Issue 0112: Closures mutating outer `var` locals (`n = 42`, `n = n + 32`, `n += 32`, `p.a = 42`)
//!   capture the outer local by pointer (`*T`) and emit `WritePtr` / `ReadPtr` (never raw `Assign`
//!   against an uncaptured shadow local).
//! - Issue 0115: `.as(dyn Trait)` routes through `ExprView::DynCast` (never raw `PrimitiveConvert`),
//!   and erasing a `Linear` value into non-`Linear` `dyn Trait` is rejected with `E7409`.
//! - Issue 0116: Coercing a `verified fn` / `fn` with runtime `requires` preconditions to a plain
//!   function pointer `fn(...) -> ...` is rejected (`E2268`).
//! - Issue 0118: Effect handler arm parameter arity mismatch (`ask(extra)` on 0-arg `ask()`, or
//!   missing params) is rejected (`E2248`).
//! - Issue 0119: Float range patterns emit ordered comparisons (never `PatView::Wild`), missing `NaN`
//!   in `..0.0` + `0.0..` is rejected (`E2301`), `not 1` alone is rejected (`E2301`), and
//!   `0.0..1.0` + `not (0.0..1.0)` is accepted as complementary.
//! - Issue 0120: `T.as(Id).Out` is NOT prematurely reduced against an overridable blanket impl
//!   (rejecting `fn generic_cast(x: T) -> T.as(Id).Out { x }`), and `x.as(Pick).val()` on `x: *T`
//!   does NOT let blanket `impl Pick for U` steal `*T` before auto-deref.

use ast_lowering::lower_to_hir;
use body_ir::ExprView;
use fcu::{DeclKind, Fcu, PackageId};
use fcu_elab::{collect_package_check_roots, elaborate_and_check_fcu, ingest_single_hir_package};
use hir::{HirArena, Package};
use resolve::{Resolver, build_module_tree};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};
use semantic_pool::{DeclId, TermData, TermId};

const PRELUDE: &str = r#"
pub typealias Any = .Any'builtin;
pub typealias Type = .Type'builtin;
pub typealias void = .void'builtin;
pub typealias bool = .bool'builtin;
pub typealias i32 = .i32'builtin;
pub typealias u32 = .u32'builtin;
pub typealias u64 = .u64'builtin;
pub typealias usize = .usize'builtin;
pub typealias f32 = .f32'builtin;
pub typealias f64 = .f64'builtin;
pub typealias str = .str'builtin;
pub typealias Symbol = .Symbol'builtin;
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

fn elaborate_fcu(src: &str, register_protocols: bool) -> (Fcu, fcu_elab::ElabReport) {
    let full = format!("{PRELUDE}\n{src}");
    let arena = HirArena::new();
    let pkg = lower_source(&arena, &full);
    let mut fcu = Fcu::new(1);
    ingest_single_hir_package(&mut fcu, "app", "lib.fl", &pkg);
    if register_protocols {
        for raw in 0..fcu.decls.decl_count() {
            let d = DeclId(raw);
            if let Some(m) = fcu.decls.meta(d)
                && m.kind == DeclKind::Trait
            {
                match fcu.pool.sym_str(m.name) {
                    "Copy" => fcu.protocols.copy_trait = Some(d),
                    "Linear" => fcu.protocols.linear_trait = Some(d),
                    "Drop" => fcu.protocols.drop_trait = Some(d),
                    _ => {}
                }
            }
        }
    }
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    let report = elaborate_and_check_fcu(&fcu, &roots, false, 1);
    (fcu, report)
}

fn find_decl(fcu: &Fcu, kind: DeclKind, name: &str) -> DeclId {
    (0..fcu.decls.decl_count())
        .map(DeclId)
        .find(|&d| {
            fcu.decls
                .meta(d)
                .is_some_and(|m| m.kind == kind && fcu.pool.sym_str(m.name) == name)
        })
        .unwrap_or_else(|| panic!("missing {kind:?} `{name}`"))
}

fn assert_rejected(src: &str, expected_code: Option<u32>, expected_substr: &str, protocols: bool) {
    let (_, report) = elaborate_fcu(src, protocols);
    assert!(
        report.has_errors(),
        "expected elaboration error ({expected_code:?}, `{expected_substr}`), but succeeded"
    );
    let matched = report.diagnostics.iter().any(|d| {
        expected_code.is_none_or(|c| d.code == Some(c)) && d.message.contains(expected_substr)
    });
    assert!(
        matched,
        "expected diagnostic with code={expected_code:?} containing `{expected_substr}`, got: {:?}",
        report
            .diagnostics
            .iter()
            .map(|d| (d.code, d.message.as_str()))
            .collect::<Vec<_>>()
    );
}

fn assert_accepted(src: &str, protocols: bool) -> Fcu {
    let (fcu, report) = elaborate_fcu(src, protocols);
    assert!(
        !report.has_errors(),
        "expected elaboration success, got errors: {:?}",
        report
            .diagnostics
            .iter()
            .map(|d| (d.code, d.message.as_str()))
            .collect::<Vec<_>>()
    );
    fcu
}

// ============================================================================
// Issue 0110: Direct struct literal contextual closure infers `c`
// ============================================================================

#[test]
fn issue_0110_direct_struct_literal_infers_closure_context() {
    let fcu = assert_accepted(
        r#"
struct Holder where c: Type.vars.Closure {
    f: %c fn(i32) -> i32,
}

pub fn make() -> i32 {
    let base: i32 = 10;
    let h = Holder { f: |x: i32| -> i32 { x + base } };
    (h.f)(32)
}
"#,
        false,
    );

    let fn_decl = find_decl(&fcu, DeclKind::Function, "make");
    let body = fcu
        .body_store
        .get(fcu.decls.bodies.get(fn_decl.0))
        .expect("make BodyIr");
    let holder_decl = find_decl(&fcu, DeclKind::Struct, "Holder");
    let has_inferred_holder = body.locals.iter().any(|loc| {
        if let TermData::Nominal { decl, args } = fcu.pool.view(loc.ty.core) {
            decl == holder_decl
                && args.len() == 1
                && matches!(
                    fcu.pool.view(args[0]),
                    TermData::ClosureContextValue(ref env) if env.as_slice() == [TermId::I32]
                )
        } else {
            false
        }
    });
    assert!(
        has_inferred_holder,
        "expected `let h` to have `Holder<ClosureContextValue([i32])>` type, locals={:?}",
        body.locals
            .iter()
            .map(|l| fcu.pool.view(l.ty.core))
            .collect::<Vec<_>>()
    );
}

// ============================================================================
// Issue 0112: Closures mutating outer `var` capture by pointer (`*T`)
// ============================================================================

#[test]
fn issue_0112_closure_outer_var_mutation_captures_by_pointer() {
    let fcu = assert_accepted(
        r#"
struct Pair {
    a: i32,
    b: i32,
}

pub fn test_mutations() -> i32 {
    var n: i32 = 10;
    let set_n = || { n = 42; };
    set_n();
    let inc_n = || { n = n + 1; };
    inc_n();
    let add_n = || { n += 2; };
    add_n();
    var p = Pair { a: 1, b: 2 };
    let mut_p = || { p.a = 99; };
    mut_p();
    n + p.a
}
"#,
        false,
    );

    let fn_decl = find_decl(&fcu, DeclKind::Function, "test_mutations");
    let body = fcu
        .body_store
        .get(fcu.decls.bodies.get(fn_decl.0))
        .expect("test_mutations BodyIr");
    let mut closure_count = 0usize;
    let mut ptr_capture_count = 0usize;
    let mut write_ptr_count = 0usize;
    for idx in 0..body.ops.len() {
        match body.expr_view(body_ir::ExprId(idx as u32)) {
            ExprView::Closure { captures, .. } => {
                closure_count += 1;
                for cap in captures.iter() {
                    if matches!(fcu.pool.view(cap.ty.core), TermData::Pointer(_)) {
                        ptr_capture_count += 1;
                    }
                }
            }
            ExprView::WritePtr { .. } => {
                write_ptr_count += 1;
            }
            _ => {}
        }
    }
    assert_eq!(closure_count, 4, "expected 4 mutating closures");
    assert_eq!(
        ptr_capture_count, 4,
        "every mutating closure must capture its mutated outer `var` by pointer (`*T`)"
    );
    assert!(
        write_ptr_count >= 4,
        "mutating closures must write through `WritePtr` (got {write_ptr_count})"
    );

    // Assigning to an immutable outer `let` local inside a closure MUST still be rejected.
    assert_rejected(
        r#"
pub fn bad_immut() -> i32 {
    let x: i32 = 10;
    let f = || { x = 42; };
    f();
    x
}
"#,
        None,
        "immutable",
        false,
    );
}

// ============================================================================
// Issue 0115: `.as(dyn Trait)` emits `DynCast` & rejects `Linear` erasure
// ============================================================================

#[test]
fn issue_0115_as_dyn_trait_emits_dyn_cast_and_rejects_linear() {
    let fcu = assert_accepted(
        r#"
trait Speak {
    fn val(*self) -> i32;
}

struct Loud {
    n: i32,
}

impl Speak for Loud {
    fn val(*self) -> i32 {
        self.n.*
    }
}

pub fn run() -> i32 {
    let d = Loud { n: 10 }.as(dyn Speak);
    d.val()
}
"#,
        true,
    );
    let fn_decl = find_decl(&fcu, DeclKind::Function, "run");
    let body = fcu
        .body_store
        .get(fcu.decls.bodies.get(fn_decl.0))
        .expect("run BodyIr");
    let has_dyn_cast = (0..body.ops.len()).any(|i| {
        matches!(
            body.expr_view(body_ir::ExprId(i as u32)),
            ExprView::DynCast { .. }
        )
    });
    assert!(
        has_dyn_cast,
        "`.as(dyn Speak)` MUST emit `ExprView::DynCast`, not `PrimitiveConvert`"
    );

    // Erasing a `Linear` concrete type into non-`Linear` `dyn Speak` MUST fail with E7409.
    assert_rejected(
        r#"
pub trait Linear {}

trait Speak {
    fn val(*self) -> i32;
}

struct MustClose {
    n: i32,
}

impl Linear for MustClose {}

impl Speak for MustClose {
    fn val(*self) -> i32 {
        self.n.*
    }
}

pub fn bad_erase() -> i32 {
    let d = MustClose { n: 42 }.as(dyn Speak);
    d.val()
}
"#,
        Some(7409),
        "cannot erase `Linear` type",
        true,
    );
}

// ============================================================================
// Issue 0116: Reject coercing `verified fn` / `requires` fn to plain fn ptr
// ============================================================================

#[test]
fn issue_0116_rejects_coercing_precondition_fn_to_fn_ptr() {
    assert_rejected(
        r#"
verified fn safe_div(a: u32, b: u32) -> u32
where requires b != 0u32
{
    a / b
}

pub fn bad_let() -> u32 {
    let f: fn(u32, u32) -> u32 = safe_div;
    f(42u32, 0u32)
}
"#,
        Some(2268),
        "requires",
        false,
    );

    assert_rejected(
        r#"
verified fn only_pos(x: u32) -> u32
where requires x > 0u32
{
    100u32 / x
}

fn apply(f: fn(u32) -> u32, v: u32) -> u32 {
    f(v)
}

pub fn bad_arg() -> u32 {
    apply(only_pos, 0u32)
}
"#,
        Some(2268),
        "requires",
        false,
    );

    // Positive: `verified fn` WITHOUT runtime `requires` preconditions (or direct call) works.
    let _ = assert_accepted(
        r#"
verified fn add_one(x: u32) -> u32 {
    x + 1u32
}

verified fn safe_div(a: u32, b: u32) -> u32
where requires b != 0u32
{
    a / b
}

pub fn ok_direct_and_unconstrained() -> u32 {
    let f: fn(u32) -> u32 = add_one;
    f(1u32) + safe_div(10u32, 2u32)
}
"#,
        false,
    );
}

// ============================================================================
// Issue 0118: Effect handler arm parameter arity mismatch rejected
// ============================================================================

#[test]
fn issue_0118_rejects_effect_handler_arm_arity_mismatch() {
    // Excess parameter on 0-arg effect `ask()`
    assert_rejected(
        r#"
effect ask() -> i32;

pub fn bad_excess() -> i32 {
    do {
        ask()#
    }# {
        ask(extra) => {
            let _ = extra;
            42
        },
    }
}
"#,
        Some(2248),
        "expects 0 parameter(s), found 1",
        false,
    );

    // Missing parameter on 2-arg effect `pair(a, b)`
    assert_rejected(
        r#"
effect pair(a: i32, b: i32) -> i32;

pub fn bad_missing() -> i32 {
    do {
        pair(1, 2)#
    }# {
        pair(a) => a,
    }
}
"#,
        Some(2248),
        "expects 2 parameter(s), found 1",
        false,
    );

    // Positive: exact arity succeeds.
    let _ = assert_accepted(
        r#"
effect ask() -> i32;
effect pair(a: i32, b: i32) -> i32;

pub fn ok_arms() -> i32 {
    let x = do { ask()# }# { ask() => 10 };
    let y = do { pair(1, 2)# }# { pair(a, b) => a + b };
    x + y
}
"#,
        false,
    );
}

// ============================================================================
// Issue 0119: Float range patterns & `not` pattern exhaustiveness
// ============================================================================

#[test]
fn issue_0119_float_ranges_and_not_pattern_exhaustiveness() {
    // 1. Float range `..0.0` + `0.0..` misses `NaN` -> E2301 (f64 and f32)
    assert_rejected(
        r#"
fn check_f64(x: f64) -> i32 {
    x match {
        ..0.0 => 10,
        0.0.. => 20,
    }
}
"#,
        Some(2301),
        "NaN",
        false,
    );
    assert_rejected(
        r#"
fn check_f32(x: f32) -> i32 {
    x match {
        ..0.0 => 10,
        0.0.. => 20,
    }
}
"#,
        Some(2301),
        "NaN",
        false,
    );

    // 2. `not 1` alone is non-exhaustive (missing `1`) -> E2301
    assert_rejected(
        r#"
fn bad_not(x: i32) -> i32 {
    x match {
        not 1 => 10,
    }
}
"#,
        Some(2301),
        "non-exhaustive",
        false,
    );

    // 3. Positive: float range + wildcard, `not (0.0..1.0)` + wildcard, complementary
    //    `0.0..1.0` + `not (0.0..1.0)`, and `1` + `not 1` all succeed, AND the float range
    //    pattern emits a guarded ordered comparison (NOT bare `PatView::Wild`).
    let fcu = assert_accepted(
        r#"
fn check_range(x: f64) -> i32 {
    x match {
        0.0..=1.0 => 10,
        _ => 99,
    }
}

fn check_comp_float(x: f64) -> i32 {
    x match {
        0.0..1.0 => 10,
        not (0.0..1.0) => 42,
    }
}

fn check_comp_int(x: i32) -> i32 {
    x match {
        1 => 10,
        not 1 => 20,
    }
}

pure comptime fn pick_sym(tag: Symbol) -> Type {
    tag match {
        .a => i32,
        .b => u64,
        _ => bool,
    }
}

const SYM_A_TY: Type = pick_sym(.a);

fn use_sym_ty(x: SYM_A_TY) -> i32 {
    x + 1
}
"#,
        false,
    );
    let fn_decl = find_decl(&fcu, DeclKind::Function, "check_range");
    let body = fcu
        .body_store
        .get(fcu.decls.bodies.get(fn_decl.0))
        .expect("check_range BodyIr");
    let has_cmp = (0..body.ops.len()).any(|i| {
        matches!(
            body.expr_view(body_ir::ExprId(i as u32)),
            ExprView::IntBinary {
                op: body_ir::IntegerOp::GreaterEqual | body_ir::IntegerOp::LessEqual,
                ..
            }
        )
    });
    assert!(
        has_cmp,
        "float range `0.0..=1.0` must emit ordered comparison ops, not `PatView::Wild`"
    );
}

// ============================================================================
// Issue 0120: Overridable blanket assoc-type & pointer-receiver dispatch
// ============================================================================

#[test]
fn issue_0120_rejects_premature_blanket_assoc_and_pointer_steal() {
    // 1. Defect C: `T.as(Id).Out` MUST NOT prematurely reduce to `T` under overridable blanket impl.
    assert_rejected(
        r#"
trait Id {
    assoc Out: Type;
    fn into_out(self) -> Self.as(Id).Out;
}

impl Id for T where T {
    assoc Out: Type = T;
    fn into_out(self) -> T { self }
}

impl Id for usize {
    assoc Out: Type = bool;
    fn into_out(self) -> bool {
        true
    }
}

fn generic_cast(x: T) -> T.as(Id).Out where T {
    x
}
"#,
        None,
        "type mismatch",
        false,
    );

    // 2. Defect B & A: `x.as(Pick).val()` on `x: *T` and `T.as(Act).run()` must emit
    //    `ExprView::TraitMethod` (deferred to monomorphization), NOT hard-wire blanket `impl`!
    let fcu = assert_accepted(
        r#"
trait Pick {
    fn val(*self) -> i32;
}

impl Pick for T where T {
    fn val(*self) -> i32 { 10 }
}

impl Pick for i32 {
    fn val(*self) -> i32 { 20 }
}

pub fn call_gen(x: *T) -> i32 where T {
    x.as(Pick).val()
}
"#,
        false,
    );
    let fn_decl = find_decl(&fcu, DeclKind::Function, "call_gen");
    let body = fcu
        .body_store
        .get(fcu.decls.bodies.get(fn_decl.0))
        .expect("call_gen BodyIr");
    let has_trait_method_call = (0..body.ops.len()).any(|i| {
        matches!(
            body.expr_view(body_ir::ExprId(i as u32)),
            ExprView::TraitMethod { .. }
        )
    });
    assert!(
        has_trait_method_call,
        "`x.as(Pick).val()` on generic `x: *T` must emit `ExprView::TraitMethod` (not hard-wire blanket `impl Pick for *T`)"
    );
}
