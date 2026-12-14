//! Regression tests for Wave 8 frontend soundness fixes in `fcu_tyres` and `fcu_elab`:
//! - Issue 0136: Unannotated `EffectHandle` with a `null` body (or `null` arm) and a concrete
//!   capturing handler arm (`*i32`, `Continuation`, struct `Hold`, etc.) unifies `null` + `T` ->
//!   `?T` across BOTH the `EffectHandle` result type AND the computation/arm `BodyIr` nodes
//!   (never leaving `Optional(ANY_TYPE)` on `res`, `OptionalAbsent`, or `OptionalPresent`).
//! - Issue 0138: Parameterized non-blanket trait specializations (`impl OutTy for Wrap<T>`
//!   overridden by `impl OutTy for Wrap<u64>`, including when declared after the generic fn or
//!   at equal uniform depth `Wrap<Pair<T, U>>` vs `Wrap<Pair<u64, U>>`) do NOT prematurely reduce
//!   `Self.Out` / `Wrap<T>.as(OutTy).Out` during generic checking, while concrete subjects
//!   (`Wrap<u64>`, `Wrap<i32>`) and unoverridden parameterized impls reduce immediately.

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
pub typealias Continuation = .Continuation'builtin;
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

fn elaborate_source(src: &str) -> (Fcu, Vec<(Option<u32>, String)>) {
    let full = format!("{PRELUDE}\n{src}");
    let arena = HirArena::new();
    let pkg = lower_source(&arena, &full);
    let mut fcu = Fcu::new(1);
    ingest_single_hir_package(&mut fcu, "app", "lib.fl", &pkg);
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    let report = elaborate_and_check_fcu(&fcu, &roots, false, 1);
    let errors: Vec<(Option<u32>, String)> = report
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == fcu::Severity::Error)
        .map(|d| (d.code, d.message))
        .collect();
    (fcu, errors)
}

fn find_decl(fcu: &Fcu, name: &str, kind: DeclKind) -> DeclId {
    for raw in 0..fcu.decls.decl_count() {
        let d = DeclId(raw);
        if let Some(m) = fcu.decls.meta(d)
            && m.kind == kind
            && fcu.pool.sym_str(m.name) == name
        {
            return d;
        }
    }
    panic!("declaration `{name}` ({kind:?}) not found");
}

// ============================================================================
// Issue 0136: Unannotated EffectHandle with null body unifies null + T -> ?T
// ============================================================================

fn assert_local_optional_and_no_any(
    fcu: &Fcu,
    fn_name: &str,
    check_inner: impl Fn(&Fcu, TermId) -> bool,
) {
    let fn_decl = find_decl(fcu, fn_name, DeclKind::Function);
    let body = fcu
        .body_store
        .get(fcu.decls.bodies.get(fn_decl.0))
        .expect("function body");
    let res_local = body
        .locals
        .iter()
        .find(|l| l.name.get().is_some_and(|s| fcu.pool.sym_str(s) == "res"))
        .unwrap_or_else(|| panic!("local `res` not found in `{fn_name}`"));
    match fcu.pool.view(res_local.ty.core) {
        TermData::Optional(inner) => {
            assert_ne!(
                inner,
                TermId::ANY_TYPE,
                "`res` in `{fn_name}` must not have unresolved Optional(ANY_TYPE)"
            );
            assert!(
                check_inner(fcu, inner),
                "unexpected optional inner type for `res` in `{fn_name}`: {:?}",
                fcu.pool.view(inner)
            );
        }
        other => panic!("expected Optional type for `res` in `{fn_name}`, got {other:?}"),
    }
    // Assert NO `OptionalAbsent`, `OptionalPresent`, or `EffectHandle` node retains `Optional(ANY_TYPE)`.
    for i in 0..body.ops.len() {
        let eid = body_ir::ExprId(i as u32);
        if matches!(
            body.expr_view(eid),
            ExprView::OptionalAbsent | ExprView::OptionalPresent(_) | ExprView::EffectHandle { .. }
        ) {
            let ty = body.ty(eid).core;
            assert!(
                !matches!(fcu.pool.view(ty), TermData::Optional(inner) if inner == TermId::ANY_TYPE),
                "`{fn_name}` retained unresolved Optional(ANY_TYPE) on node {i} ({:?})",
                body.expr_view(eid)
            );
        }
    }
}

#[test]
fn issue_0136_unannotated_effect_handle_null_body_infers_concrete_optional() {
    let src = r#"
effect ping(catch k: Continuation) -> i32;

pub struct Hold {
    pub v: i32,
}

pub fn handle_param_ptr(p: *i32) -> &p ?*i32 {
    let res = do {
        let _ = ping()#;
        null
    }# {
        ping(k) => {
            let _ = k;
            p
        },
    };
    res
}

pub fn handle_hold_struct() -> ?Hold {
    let res = do {
        let _ = ping()#;
        null
    }# {
        ping(k) => {
            let _ = k;
            Hold { v: 42i32 }
        },
    };
    res
}

pub fn handle_value_body_null_arm() -> ?i32 {
    let res = do {
        let x = ping()#;
        x + 1i32
    }# {
        ping(k) => {
            let _ = k;
            null
        },
    };
    res
}
"#;
    let (fcu, errors) = elaborate_source(src);
    assert!(
        errors.is_empty(),
        "non-escaping unannotated EffectHandle with null + T must elaborate cleanly, got: {errors:#?}"
    );

    assert_local_optional_and_no_any(
        &fcu,
        "handle_param_ptr",
        |fcu, inner| matches!(fcu.pool.view(inner), TermData::Pointer(t) if t == TermId::I32),
    );
    assert_local_optional_and_no_any(&fcu, "handle_hold_struct", |fcu, inner| {
        let hold = find_decl(fcu, "Hold", DeclKind::Struct);
        matches!(fcu.pool.view(inner), TermData::Nominal { decl, .. } if decl == hold)
    });
    assert_local_optional_and_no_any(&fcu, "handle_value_body_null_arm", |_fcu, inner| {
        inner == TermId::I32
    });
}

#[test]
fn issue_0136_unannotated_effect_handle_null_body_triggers_e7306_on_escapes() {
    let dangling_ptr_src = r#"
effect ping(catch k: Continuation) -> i32;

pub fn dangling_opt() -> ?*i32 {
    var local: i32 = 42i32;
    let res = do {
        let _ = ping()#;
        null
    }# {
        ping(k) => {
            let _ = k;
            local.ref
        },
    };
    res
}
"#;
    let (fcu_ptr, errs_ptr) = elaborate_source(dangling_ptr_src);
    assert!(
        errs_ptr.iter().any(|(code, _)| *code == Some(7306)),
        "escaping local.ref from unannotated null-body EffectHandle must trigger E7306, got: {errs_ptr:#?}"
    );
    assert_local_optional_and_no_any(
        &fcu_ptr,
        "dangling_opt",
        |fcu, inner| matches!(fcu.pool.view(inner), TermData::Pointer(t) if t == TermId::I32),
    );

    let escaping_cont_src = r#"
effect ping(catch k: Continuation) -> i32;
effect get_local() -> i32;

pub fn steal_ret_res() -> ?Continuation {
    var local: i32 = 42i32;
    let res = do {
        do {
            let _ = ping()# + get_local()#;
            null
        }# {
            ping(k) => k,
        }
    }# {
        get_local() => local,
    };
    res
}
"#;
    let (fcu_cont, errs_cont) = elaborate_source(escaping_cont_src);
    assert!(
        errs_cont.iter().any(|(code, _)| *code == Some(7306)),
        "escaping Continuation from unannotated null-body EffectHandle must trigger E7306, got: {errs_cont:#?}"
    );
    assert_local_optional_and_no_any(&fcu_cont, "steal_ret_res", |_fcu, inner| {
        inner == TermId::CONTINUATION
    });
}

// ============================================================================
// Issue 0138: Parameterized non-blanket specialization overridability
// ============================================================================

#[test]
fn issue_0138_parameterized_specialization_blocks_premature_assoc_reduction() {
    // 1. Direct repro from Issue 0138: `Wrap<T>` overridden by `Wrap<u64>`.
    let bad_src = r#"
pub struct Wrap where T { pub x: T }

pub trait OutTy {
    assoc Out: Type;
    fn make(*self) -> Self.Out;
}

impl OutTy for Wrap<T> where T {
    assoc Out: Type = i32;
    fn make(*self) -> i32 { 10i32 }
}

impl OutTy for Wrap<u64> {
    assoc Out: Type = u64;
    fn make(*self) -> u64 { 42u64 }
}

pub fn bad(w: Wrap<T>) -> i32 where T {
    var ww = w;
    let v: i32 = ww.as(OutTy).make();
    v
}
"#;
    let (_fcu, errors) = elaborate_source(bad_src);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2202)),
        "overridable Wrap<T>.Out must reject `let v: i32 = ww.as(OutTy).make()` with E2202, got: {errors:#?}"
    );

    // 2. Declaration-order independence: `impl OutTy for Wrap<u64>` declared AFTER `bad`.
    let bad_after_src = r#"
pub struct Wrap where T { pub x: T }

pub trait OutTy {
    assoc Out: Type;
    fn make(*self) -> Self.Out;
}

impl OutTy for Wrap<T> where T {
    assoc Out: Type = i32;
    fn make(*self) -> i32 { 10i32 }
}

pub fn bad_before_override(w: Wrap<T>) -> i32 where T {
    var ww = w;
    let v: i32 = ww.as(OutTy).make();
    v
}

impl OutTy for Wrap<u64> {
    assoc Out: Type = u64;
    fn make(*self) -> u64 { 42u64 }
}
"#;
    let (_fcu, errors) = elaborate_source(bad_after_src);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2202)),
        "override declared after generic fn must still reject with E2202, got: {errors:#?}"
    );

    // 3. Equal-uniform-depth specialization: `Wrap<Pair<T, U>>` vs `Wrap<Pair<u64, U>>`.
    let bad_same_depth_src = r#"
pub struct Pair where A, B { pub a: A, pub b: B }
pub struct Wrap where T { pub x: T }

pub trait OutTy {
    assoc Out: Type;
    fn make(*self) -> Self.Out;
}

impl OutTy for Wrap<Pair<T, U>> where T, U {
    assoc Out: Type = i32;
    fn make(*self) -> i32 { 10i32 }
}

impl OutTy for Wrap<Pair<u64, U>> where U {
    assoc Out: Type = u64;
    fn make(*self) -> u64 { 42u64 }
}

pub fn bad_same_depth(w: Wrap<Pair<T, U>>) -> i32 where T, U {
    var ww = w;
    let v: i32 = ww.as(OutTy).make();
    v
}
"#;
    let (_fcu, errors) = elaborate_source(bad_same_depth_src);
    assert!(
        errors.iter().any(|(c, _)| *c == Some(2202)),
        "equal-depth specialization Wrap<Pair<u64, U>> must block premature Wrap<Pair<T, U>> reduction (E2202), got: {errors:#?}"
    );
}

#[test]
fn issue_0138_concrete_and_unoverridden_parameterized_assoc_still_reduce() {
    let ok_src = r#"
pub struct Wrap where T { pub x: T }
pub struct OnlyWrap where T { pub x: T }

pub trait OutTy {
    assoc Out: Type;
    fn make(*self) -> Self.Out;
}

impl OutTy for Wrap<T> where T {
    assoc Out: Type = i32;
    fn make(*self) -> i32 { 10i32 }
}

impl OutTy for Wrap<u64> {
    assoc Out: Type = u64;
    fn make(*self) -> u64 { 42u64 }
}

impl OutTy for OnlyWrap<T> where T {
    assoc Out: Type = i32;
    fn make(*self) -> i32 { 7i32 }
}

pub fn ok_concrete_u64() -> u64 {
    var w = Wrap<u64> { x: 1u64 };
    let v: u64 = w.as(OutTy).make();
    v
}

pub fn ok_concrete_i32() -> i32 {
    var w = Wrap<i32> { x: 1i32 };
    let v: i32 = w.as(OutTy).make();
    v
}

pub fn ok_unoverridden_generic(w: OnlyWrap<T>) -> i32 where T {
    var ww = w;
    let v: i32 = ww.as(OutTy).make();
    v
}

pub fn ok_parametric_return(w: Wrap<T>) -> Wrap<T>.as(OutTy).Out where T {
    var ww = w;
    ww.as(OutTy).make()
}
"#;
    let (_fcu, errors) = elaborate_source(ok_src);
    assert!(
        errors.is_empty(),
        "concrete Wrap<u64>/Wrap<i32>, unoverridden OnlyWrap<T>, and parametric Wrap<T>.as(OutTy).Out must succeed, got: {errors:#?}"
    );
}

#[test]
fn specialize_body_preserves_outcomes_ensures_decreases_and_reachability() {
    let src = r#"
spec fn write(p: Any) -> bool;
spec fn kill(p: Any) -> bool;
spec fn connect(a: Any, b: Any) -> bool;

pub fn overwrite_and_return(p: *T, v: T) -> &p *T
where
    T,
    outcomes write(p.*) and kill(p.*) and connect(v, p),
{
    p.* = v;
    p
}
"#;
    let (fcu, errors) = elaborate_source(src);
    assert!(
        errors.is_empty(),
        "generic fn with explicit outcomes and &p return reachability must elaborate cleanly, got: {errors:#?}"
    );
    let fn_decl = find_decl(&fcu, "overwrite_and_return", DeclKind::Function);
    let exec = fcu_elab::FcuElabExecutor::new(false);
    let mut pt = fcu.per_thread(semantic_pool::ThreadId(0));
    let spec_body = exec
        .elaborate_specialized_fn_body(&mut pt, fn_decl, &[TermId::I32], false)
        .expect("elaborate_specialized_fn_body succeeded")
        .expect("specialized body produced");
    assert!(
        spec_body.contracts.outcomes.is_some(),
        "elaborate_specialized_fn_body must preserve `outcomes` contract on specialized BodyIr"
    );
    assert!(
        !spec_body.contracts.result_reachability.is_empty(),
        "elaborate_specialized_fn_body must preserve `&p` result_reachability on specialized BodyIr"
    );
    let _summary = exec.verify_specialized_body(&mut pt, fn_decl, &spec_body);
    let spec_errors: Vec<_> = fcu
        .diags
        .sorted_diagnostics()
        .into_iter()
        .filter(|d| d.severity == fcu::Severity::Error)
        .collect();
    assert!(
        spec_errors.is_empty(),
        "verify_specialized_body must accept specialized generic fn with explicit `outcomes write(p.*) and kill(p.*)` without false E7301/E7304, got: {spec_errors:#?}"
    );
}
