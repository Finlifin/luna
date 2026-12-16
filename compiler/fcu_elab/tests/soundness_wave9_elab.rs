//! Regression tests for Wave 9 frontend soundness fixes in `fcu_elab`:
//! - Issue 0149: `null` (`Optional(ANY_TYPE)`) is rejected with `E2202` for ALL non-optional call
//!   parameters (`Linear`, `*i32`, `*T`, `i32`, `NoReturn`, tuples `(null, 1)`), `if`/`match`
//!   branches, and generic struct fields, while valid `?T` / `?i32` / `!E ?i32` still elaborate.
//! - Issue 0154: Occurrence typing (`apply_occurrence_refinement`) invalidates LHS refinements
//!   across mutating / aliasing / calling RHS of `and` (`truth == true`) and `or` (`truth == false`),
//!   rejecting all 5 safe `SIGSEGV` patterns with `E2224` while preserving pure `and`/`or` narrowing.
//! - Issue 0144: Multi-allocator `Tuple`, `Record`, and `Closure` aggregates alpha-shift per-element
//!   `Sort::Runtime` `Hole` indices and merge `RuntimeEnvId` atoms (deduplicating equal atoms),
//!   and tuple/record destructuring compacts each projected element back to 0-based holes with its
//!   own sliced `RuntimeEnvId`.
//! - Issue 0150/0151 support: `collect_sig_outcome_guarantees` preserves `SignatureGuarantee::Connect`
//!   even when `outcomes` also contains `.heap` / `.global` / `system()`.

use ast_lowering::lower_to_hir;
use fcu::{DeclKind, Fcu, PackageId, decl_table::SignatureGuarantee};
use fcu_elab::{collect_package_check_roots, elaborate_and_check_fcu, ingest_single_hir_package};
use hir::{HirArena, Package};
use resolve::{Resolver, build_module_tree};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};
use semantic_pool::{DeclId, Sort, TermData, TermId};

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
pub typealias NoReturn = .NoReturn'builtin;
pub trait Linear {}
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
// Issue 0149: `null` rejected for ALL non-optional call params & composites
// ============================================================================

#[test]
fn issue_0149_null_rejected_for_non_optional_call_params_and_composites() {
    let bad_cases: &[(&str, &str)] = &[
        (
            "linear_struct_forgery",
            r#"
struct SecretToken { flag: bool, id: i64 }
impl Linear for SecretToken {}
fn redeem(t: SecretToken) -> i32 {
    let SecretToken { flag, id } = t;
    if not flag and id == 0i64 { 99i32 } else { 1i32 }
}
pub fn bad() -> i32 { redeem(null) }
"#,
        ),
        (
            "non_opt_ptr_call",
            r#"
fn take_ptr(p: *i32) -> i32 { p.* }
pub fn bad() -> i32 { take_ptr(null) }
"#,
        ),
        (
            "generic_ptr_explicit_call",
            r#"
fn take_gen_ptr(p: *T) -> i32 where T { let _ = p; 1i32 }
pub fn bad() -> i32 { take_gen_ptr<i32>(null) }
"#,
        ),
        (
            "generic_ptr_inferred_call",
            r#"
fn take_gen_ptr(p: *T) -> i32 where T { let _ = p; 1i32 }
pub fn bad() -> i32 { take_gen_ptr(null) }
"#,
        ),
        (
            "primitive_i32_call",
            r#"
fn take_i32(x: i32) -> i32 { x }
pub fn bad() -> i32 { take_i32(null) }
"#,
        ),
        (
            "noreturn_call",
            r#"
fn take_nr(x: NoReturn) -> i32 { let _ = x; 99i32 }
pub fn bad() -> i32 { take_nr(null) }
"#,
        ),
        (
            "tuple_elem_null_call",
            r#"
fn take_pair(p: (i32, i32)) -> i32 { let (a, b) = p; a + b }
pub fn bad() -> i32 { take_pair((null, 1i32)) }
"#,
        ),
        (
            "if_branch_null_in_non_opt_expected",
            r#"
pub fn bad(c: bool) -> i32 {
    let x: i32 = if c { null } else { 1i32 };
    x
}
"#,
        ),
        (
            "match_arm_null_in_non_opt_expected",
            r#"
pub fn bad(c: bool) -> i32 {
    let x: i32 = c match {
        true => null,
        false => 1i32,
    };
    x
}
"#,
        ),
        (
            "generic_struct_ptr_field_null",
            r#"
struct Wrap where T { p: *T }
pub fn bad() -> Wrap<i32> { Wrap { p: null } }
"#,
        ),
    ];

    for &(label, src) in bad_cases {
        let (_fcu, errors) = elaborate_source(src);
        assert!(
            errors.iter().any(|(code, _)| *code == Some(2202)),
            "case `{label}` must reject `null` with E2202, got: {errors:#?}"
        );
    }
}

#[test]
fn issue_0149_valid_optional_and_error_optional_null_calls_still_succeed() {
    let ok_src = r#"
enum MyErr { Fail }

fn take_opt(x: ?i32) -> i32 {
    if x != null { x } else { 0i32 }
}

fn take_gen_opt(x: ?T) -> bool where T {
    x != null
}

fn take_err_opt(x: !MyErr ?i32) -> i32 {
    let v! = x else { return 1i32; };
    if v != null { v } else { 42i32 }
}

pub fn ok(c: bool) -> i32 {
    let a = take_opt(null);
    let b = take_gen_opt<i32>(null);
    let d = take_err_opt(null);
    let opt = if c { null } else { 7i32 };
    let e = take_opt(opt);
    if b { a } else { d + e }
}
"#;
    let (_fcu, errors) = elaborate_source(ok_src);
    assert!(
        errors.is_empty(),
        "valid optional / generic-optional / error-optional null calls must succeed, got: {errors:#?}"
    );
}

// ============================================================================
// Issue 0154: Occurrence typing invalidated across mutating `and`/`or` RHS
// ============================================================================

#[test]
fn issue_0154_mutating_and_or_rhs_invalidates_occurrence_refinement() {
    let bad_cases: &[(&str, &str)] = &[
        (
            "o9_and_rhs_direct_assign",
            r#"
pub fn bad() -> i32 {
    var a: i32 = 42i32;
    var x: ?*i32 = a.ref;
    if x != null and do { x = null; true } {
        x.*
    } else {
        1i32
    }
}
"#,
        ),
        (
            "o8_and_rhs_helper_call_ref",
            r#"
fn set_null(p: *?*i32) -> bool { p.* = null; true }
pub fn bad() -> i32 {
    var a: i32 = 42i32;
    var x: ?*i32 = a.ref;
    if x != null and set_null(x.ref) {
        x.*
    } else {
        1i32
    }
}
"#,
        ),
        (
            "o10_and_rhs_pre_taken_alias",
            r#"
fn set_null(p: *?*i32) -> bool { p.* = null; true }
pub fn bad() -> i32 {
    var a: i32 = 42i32;
    var x: ?*i32 = a.ref;
    let p = x.ref;
    if x != null and set_null(p) {
        x.*
    } else {
        1i32
    }
}
"#,
        ),
        (
            "o11_negated_or_rhs_mutates",
            r#"
fn set_null_false(p: *?*i32) -> bool { p.* = null; false }
pub fn bad() -> i32 {
    var a: i32 = 42i32;
    var x: ?*i32 = a.ref;
    if not (x == null or set_null_false(x.ref)) {
        x.*
    } else {
        1i32
    }
}
"#,
        ),
        (
            "o13_else_of_or_rhs_mutates",
            r#"
fn set_null_false(p: *?*i32) -> bool { p.* = null; false }
pub fn bad() -> i32 {
    var a: i32 = 42i32;
    var x: ?*i32 = a.ref;
    if x == null or set_null_false(x.ref) {
        1i32
    } else {
        x.*
    }
}
"#,
        ),
        (
            "and_rhs_direct_ptr_write",
            r#"
pub fn bad() -> i32 {
    var a: i32 = 42i32;
    var x: ?*i32 = a.ref;
    let p = x.ref;
    if x != null and do { p.* = null; true } {
        x.*
    } else {
        1i32
    }
}
"#,
        ),
    ];

    for &(label, src) in bad_cases {
        let (_fcu, errors) = elaborate_source(src);
        assert!(
            errors.iter().any(|(code, _)| *code == Some(2224)),
            "case `{label}` must invalidate stale refinement and emit E2224, got: {errors:#?}"
        );
    }
}

#[test]
fn issue_0154_pure_and_or_rhs_still_preserves_occurrence_refinement() {
    let ok_src = r#"
pub fn ok(y: i32) -> i32 {
    var a: i32 = 42i32;
    var x: ?*i32 = a.ref;
    let r1 = if x != null and y > 0i32 { x.* } else { 1i32 };
    let r2 = if not (x == null or y == 0i32) { x.* } else { 2i32 };
    let r3 = if x == null or y == 0i32 { 3i32 } else { x.* };
    r1 + r2 + r3
}
"#;
    let (_fcu, errors) = elaborate_source(ok_src);
    assert!(
        errors.is_empty(),
        "pure and/or RHS must preserve occurrence refinement, got: {errors:#?}"
    );
}

// ============================================================================
// Issue 0144: Multi-allocator Tuple & Closure hole shifting + projection compact
// ============================================================================

fn first_runtime_hole_index(pool: &semantic_pool::SemanticPool, term: TermId) -> Option<u16> {
    let mut found = None;
    let _ = semantic_pool::subst_holes(pool, semantic_pool::ThreadId(0), term, &mut |idx, sort| {
        if sort == Sort::Runtime && found.is_none() {
            found = Some(idx);
        }
        None
    });
    found
}

#[test]
fn issue_0144_multi_allocator_tuple_and_closure_shift_holes_and_compact_projections() {
    let src = r#"
struct TagAlloc { id: i32 }

struct BoxLike where quote alloc: lift *TagAlloc {
    val: i32,
}

impl BoxLike<alloc> where quote alloc: lift *TagAlloc {
    pub fn make(v: i32) -> BoxLike<alloc> {
        BoxLike<alloc> { val: v }
    }
}

pub fn work(a1: *TagAlloc, a2: *TagAlloc) -> i32 {
    let b1 = BoxLike<a1>.make(10i32);
    let b2 = BoxLike<a2>.make(20i32);
    let b1b = BoxLike<a1>.make(30i32);
    let pair = (b1, b2);
    let (x1, x2) = pair;
    let same = (b1b, BoxLike<a1>.make(40i32));
    let f = || -> i32 { x1.val + x2.val };
    let _ = same;
    f()
}
"#;
    let (fcu, errors) = elaborate_source(src);
    assert!(
        errors.is_empty(),
        "multi-allocator tuple/closure test must elaborate cleanly, got: {errors:#?}"
    );
    let fn_decl = find_decl(&fcu, "work", DeclKind::Function);
    let body = fcu
        .body_store
        .get(fcu.decls.bodies.get(fn_decl.0))
        .expect("work body");
    let find_local = |name: &str| {
        body.locals
            .iter()
            .find(|l| l.name.get().is_some_and(|s| fcu.pool.sym_str(s) == name))
            .unwrap_or_else(|| panic!("local `{name}` not found"))
    };

    // 1. `pair` must have distinct holes `Hole(0)` and `Hole(1)` with a 2-atom `RuntimeEnvId`.
    let pair_ty = find_local("pair").ty;
    let pair_atoms: Vec<_> = fcu.pool.env_atoms(pair_ty.env).into_iter().collect();
    assert_eq!(
        pair_atoms.len(),
        2,
        "multi-allocator tuple `pair` must carry 2 distinct RuntimeEnv atoms, got {pair_atoms:?}"
    );
    assert_ne!(pair_atoms[0], pair_atoms[1]);
    let TermData::Tuple(pair_elems) = fcu.pool.view(pair_ty.core) else {
        panic!("expected Tuple type for `pair`");
    };
    let elems: Vec<TermId> = pair_elems.into_iter().collect();
    assert_eq!(elems.len(), 2);
    assert_eq!(first_runtime_hole_index(&fcu.pool, elems[0]), Some(0));
    assert_eq!(first_runtime_hole_index(&fcu.pool, elems[1]), Some(1));

    // 2. Destructured `(x1, x2)` must compact back to `Hole(0)` with their own distinct 1-atom envs.
    let x1_ty = find_local("x1").ty;
    let x2_ty = find_local("x2").ty;
    assert_eq!(first_runtime_hole_index(&fcu.pool, x1_ty.core), Some(0));
    assert_eq!(first_runtime_hole_index(&fcu.pool, x2_ty.core), Some(0));
    let x1_atoms: Vec<_> = fcu.pool.env_atoms(x1_ty.env).into_iter().collect();
    let x2_atoms: Vec<_> = fcu.pool.env_atoms(x2_ty.env).into_iter().collect();
    assert_eq!(x1_atoms, vec![pair_atoms[0]]);
    assert_eq!(x2_atoms, vec![pair_atoms[1]]);

    // 3. Same-allocator tuple `same` deduplicates identical atoms into a 1-atom env (`Hole(0)` + `Hole(0)`).
    let same_ty = find_local("same").ty;
    let same_atoms: Vec<_> = fcu.pool.env_atoms(same_ty.env).into_iter().collect();
    assert_eq!(same_atoms, vec![pair_atoms[0]]);
    let TermData::Tuple(same_elems) = fcu.pool.view(same_ty.core) else {
        panic!("expected Tuple type for `same`");
    };
    let same_vec: Vec<TermId> = same_elems.into_iter().collect();
    assert_eq!(first_runtime_hole_index(&fcu.pool, same_vec[0]), Some(0));
    assert_eq!(first_runtime_hole_index(&fcu.pool, same_vec[1]), Some(0));

    // 4. Multi-allocator closure `f` must also have `Hole(0)` & `Hole(1)` with 2 distinct atoms.
    let f_ty = find_local("f").ty;
    let f_atoms: Vec<_> = fcu.pool.env_atoms(f_ty.env).into_iter().collect();
    assert_eq!(
        f_atoms.len(),
        2,
        "multi-allocator closure `f` must carry 2 distinct RuntimeEnv atoms, got {f_atoms:?}"
    );
    let TermData::Closure { environment, .. } = fcu.pool.view(f_ty.core) else {
        panic!("expected Closure type for `f`");
    };
    let cap_vec: Vec<TermId> = environment.into_iter().collect();
    assert_eq!(cap_vec.len(), 2);
    assert_eq!(first_runtime_hole_index(&fcu.pool, cap_vec[0]), Some(0));
    assert_eq!(first_runtime_hole_index(&fcu.pool, cap_vec[1]), Some(1));
}

// ============================================================================
// Issue 0150/0151 support: `SignatureGuarantee::Connect` survives `.heap`/`system()`
// ============================================================================

#[test]
fn issue_0150_0151_sig_outcome_guarantees_preserve_connect_with_heap_and_system() {
    let src = r#"
spec fn read(p: Any) -> bool;
spec fn modify(p: Any) -> bool;
spec fn connect(a: Any, b: Any) -> bool;
spec fn system() -> bool;

struct Chan { v: i32 }

pub fn send_external(value: *i32)
where
    outcomes read(.heap) and connect(value, .external) and system(),
{
    let _ = value;
}

impl Chan {
    pub fn attach_self(*self, value: *i32)
    where
        outcomes modify(self) and read(.heap) and connect(value, self),
    {
        let _ = self;
        let _ = value;
    }
}
"#;
    let (fcu, _errors) = elaborate_source(src);
    let send_decl = find_decl(&fcu, "send_external", DeclKind::Function);
    let send_sig = fcu.decls.sigs.get(send_decl.0).expect("send_external sig");
    let send_guarantees: Vec<SignatureGuarantee> =
        SignatureGuarantee::decode(fcu.pool.extra_slice(send_sig.result_guarantees)).collect();
    assert!(
        send_guarantees.contains(&SignatureGuarantee::Connect(0, u32::MAX)),
        "send_external must publish Connect(0, u32::MAX) alongside read(.heap)/system(), got: {send_guarantees:?}"
    );

    let attach_decl = find_decl(&fcu, "attach_self", DeclKind::Method);
    let attach_sig = fcu.decls.sigs.get(attach_decl.0).expect("attach_self sig");
    let attach_guarantees: Vec<SignatureGuarantee> =
        SignatureGuarantee::decode(fcu.pool.extra_slice(attach_sig.result_guarantees)).collect();
    assert!(attach_guarantees.contains(&SignatureGuarantee::ReadRegion(
        body_ir::MemoryRootKind::Heap as u32
    )));
    assert!(attach_guarantees.contains(&SignatureGuarantee::Read(0, &[])));
    assert!(attach_guarantees.contains(&SignatureGuarantee::Write(0, &[])));
    assert!(!attach_guarantees.contains(&SignatureGuarantee::Write(1, &[])));
    assert!(
        attach_guarantees.contains(&SignatureGuarantee::Connect(1, 0)),
        "attach_self must publish Connect(1, 0) alongside modify(self)/read(.heap), got: {attach_guarantees:?}"
    );
}
