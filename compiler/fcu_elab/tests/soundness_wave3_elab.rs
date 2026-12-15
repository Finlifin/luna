//! Regression tests for Wave 3+4 frontend soundness fixes in `fcu_elab`:
//! - Issue 0066: Occurrence-typing invalidation across direct assignment, pointer write,
//!   call on address-taken local, effect handler mutation, loop back-edges, nested branch
//!   mutation, and `*Any` pointer forgery.
//! - Issue 0075: `undefined` definite-initialization tracking across short-circuit `and`/`or`,
//!   uncalled closures, error-catch arms (`! { ... }`), effect-handler arms (`# { ... }`),
//!   `let ... else { ... }`, zero-trip `for`, and `when`.
//! - Issue 0080: Bodyless external FFI declarations (`^attrs.abi(...) fn ...;` or plain bodyless
//!   non-trait `fn ...;`) unconditionally require `unsafe` and cannot be declared `pure`/`verified`.
//! - Issue 0083: Safe by-value reads of non-`Copy` `static` items (and non-`Copy` static fields)
//!   are rejected with `E2225`, while `.ref`, `*self` method calls, `Copy` statics, `Copy`
//!   fields of non-`Copy` statics, and `unsafe` reads continue to succeed.

use ast_lowering::lower_to_hir;
use fcu::{DeclKind, Fcu, PackageId};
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

fn check_source(src: &str, register_copy_trait: bool) -> fcu_elab::ElabReport {
    let full = format!("{PRELUDE}\n{src}");
    let arena = HirArena::new();
    let pkg = lower_source(&arena, &full);
    let mut fcu = Fcu::new(1);
    ingest_single_hir_package(&mut fcu, "app", "lib.fl", &pkg);
    if register_copy_trait {
        let copy_decl = (0..fcu.decls.decl_count())
            .map(semantic_pool::DeclId)
            .find(|&d| {
                fcu.decls.meta(d).is_some_and(|m| {
                    m.kind == DeclKind::Trait && fcu.pool.sym_str(m.name) == "Copy"
                })
            })
            .expect("test source must declare `trait Copy {}`");
        fcu.protocols.copy_trait = Some(copy_decl);
    }
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    elaborate_and_check_fcu(&fcu, &roots, false, 1)
}

fn assert_rejected(src: &str, expected_code: Option<u32>, expected_substr: &str, copy: bool) {
    let report = check_source(src, copy);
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

fn assert_accepted(src: &str, copy: bool) {
    let report = check_source(src, copy);
    assert!(
        !report.has_errors(),
        "expected elaboration success, got errors: {:?}",
        report
            .diagnostics
            .iter()
            .map(|d| (d.code, d.message.as_str()))
            .collect::<Vec<_>>()
    );
}

// ============================================================================
// Issue 0066: Occurrence-typing invalidation & `*Any` pointer forgery
// ============================================================================

#[test]
fn issue_0066_rejects_direct_assignment_after_non_null_narrowing() {
    assert_rejected(
        r#"
fn bad() -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    if x != null {
        x = null;
        return x.*;
    }
    0
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );
}

#[test]
fn issue_0066_rejects_pointer_write_through_alias_after_narrowing() {
    assert_rejected(
        r#"
fn bad() -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    let p: *?*i32 = x.ref;
    if x != null {
        p.* = null;
        return x.*;
    }
    0
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );
}

#[test]
fn issue_0066_rejects_call_mutating_address_taken_local_after_narrowing() {
    assert_rejected(
        r#"
fn clear(p: *?*i32) {
    p.* = null;
}

fn bad() -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    let p: *?*i32 = x.ref;
    if x != null {
        clear(p);
        return x.*;
    }
    0
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );
}

#[test]
fn issue_0066_rejects_effect_handler_mutation_after_narrowing() {
    assert_rejected(
        r#"
effect nuke() -> void;

fn bad() -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    do {
        if x != null {
            nuke()#;
            return x.*;
        }
        0
    } # {
        nuke() => { x = null; }
    }
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );
}

#[test]
fn issue_0066_rejects_loop_back_edge_and_nested_branch_mutation() {
    // `while` loop back-edge mutation: `x.*` runs on iteration 1 after iteration 0 set `x = null`.
    assert_rejected(
        r#"
fn bad_while() -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    if x != null {
        var i: i32 = 0;
        while i < 2 {
            let val = x.*;
            x = null;
            i = i + 1;
        }
    }
    0
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );

    // `for` loop back-edge mutation: `x.*` runs on iteration 1 after iteration 0 set `x = null`.
    assert_rejected(
        r#"
fn bad_for_loop() -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    if x != null {
        for _i in 0..2 {
            let val = x.*;
            x = null;
        }
    }
    0
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );

    // Nested branch mutation inside `if x != null`: `write_version` must not roll back on `if` exit.
    assert_rejected(
        r#"
fn bad_nested(flag: bool) -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    if x != null {
        if flag {
            x = null;
        }
        return x.*;
    }
    0
}
"#,
        Some(2224),
        "cannot dereference value of non-pointer type",
        false,
    );
}

#[test]
fn issue_0066_rejects_any_pointer_forgery_and_accepts_valid_narrowing() {
    // Repro 3: `*?*i32` / `**i32` must NEVER unify with `*Any` in safe runtime code.
    assert_rejected(
        r#"
fn bad_any_ptr() -> i32 {
    var v: i32 = 42;
    var x: *i32 = v.ref;
    let p: *Any = x.ref;
    0
}
"#,
        Some(2202),
        "type mismatch",
        false,
    );

    // Positive: unmutated narrowing and reassign + re-check both remain valid.
    assert_accepted(
        r#"
fn good() -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    if x != null {
        let a: i32 = x.*;
        x = null;
        if x != null {
            return x.*;
        }
        return a;
    }
    0
}
"#,
        false,
    );
}

// ============================================================================
// Issue 0075: `undefined` definite-init bypasses across conditional control flow
// ============================================================================

#[test]
fn issue_0075_rejects_all_seven_undefined_bypasses() {
    // 1. Short-circuit `and` RHS
    assert_rejected(
        r#"
fn bad_and() -> i32 {
    var x: i32 = undefined;
    let _ = false and do { x = 1; true };
    x
}
"#,
        Some(2269),
        "uninitialized",
        false,
    );

    // 2. Short-circuit `or` RHS
    assert_rejected(
        r#"
fn bad_or() -> i32 {
    var x: i32 = undefined;
    let _ = true or do { x = 1; false };
    x
}
"#,
        Some(2269),
        "uninitialized",
        false,
    );

    // 3. Uncalled closure body
    assert_rejected(
        r#"
fn bad_closure() -> i32 {
    var x: i32 = undefined;
    let _f = || { x = 1; };
    x
}
"#,
        Some(2269),
        "uninitialized",
        false,
    );

    // 4. Error-catch arm (`! { ... }`) on success path
    assert_rejected(
        r#"
enum MyErr {
    Boom,
}

fn may_ok() -> !MyErr i32 {
    7
}

fn bad_err_catch() -> i32 {
    var x: i32 = undefined;
    let _ = may_ok()! {
        MyErr.Boom => {
            x = 1;
            0
        }
    };
    x
}
"#,
        Some(2269),
        "uninitialized",
        false,
    );

    // 5. Effect-handler arm (`# { ... }`) that never fires
    assert_rejected(
        r#"
effect ping() -> void;

fn quiet(flag: bool) -> #ping i32 {
    if flag {
        ping()#;
    }
    0
}

fn bad_effect_arm() -> i32 {
    var x: i32 = undefined;
    let _ = quiet(false) # {
        ping() => { x = 1; }
    };
    x
}
"#,
        Some(2269),
        "uninitialized",
        false,
    );

    // 6. `let pat = expr else { ... }` where `else` does not run
    assert_rejected(
        r#"
fn bad_let_else() -> i32 {
    var x: i32 = undefined;
    let opt: ?i32 = 1;
    let _v? = opt else {
        x = 1;
        return 0;
    };
    x
}
"#,
        Some(2269),
        "uninitialized",
        false,
    );

    // 7. Zero-trip `for` range loop
    assert_rejected(
        r#"
fn bad_for() -> i32 {
    var x: i32 = undefined;
    for _i in 0..0 {
        x = 1;
    }
    x
}
"#,
        Some(2269),
        "uninitialized",
        false,
    );

    // 8. `when` without `else`
    assert_rejected(
        r#"
fn bad_when(flag: bool) -> i32 {
    var x: i32 = undefined;
    when {
        flag => { x = 1; }
    }
    x
}
"#,
        Some(2269),
        "uninitialized",
        false,
    );

    // Positive: definite initialization along all paths succeeds
    assert_accepted(
        r#"
fn good_init(flag: bool) -> i32 {
    var x: i32 = undefined;
    if flag {
        x = 1;
    } else {
        x = 2;
    }
    x
}
"#,
        false,
    );
}

// ============================================================================
// Issue 0080: Bodyless external FFI declarations require `unsafe` & reject `pure`
// ============================================================================

#[test]
fn issue_0080_bodyless_extern_fn_requires_unsafe_and_rejects_pure() {
    // Calling bodyless extern fn from safe fn must fail with E2262.
    assert_rejected(
        r#"
fn ext_memset(dst: usize, c: i32, n: usize) -> usize;

fn safe_caller() -> usize {
    ext_memset(0usize, 0, 1usize)
}
"#,
        Some(2262),
        "cannot call `unsafe` function `ext_memset`",
        false,
    );

    // Bodyless extern fn declared `pure` must be rejected and still treated as `unsafe`.
    assert_rejected(
        r#"
pure fn ext_pure(x: i32) -> i32;

pure fn caller() -> i32 {
    ext_pure(1)
}
"#,
        Some(2262),
        "cannot be declared `pure`",
        false,
    );

    // Indirect call through function pointer of bodyless extern fn outside `unsafe` must fail.
    assert_rejected(
        r#"
fn ext_memset(dst: usize, c: i32, n: usize) -> usize;

fn safe_indirect() -> usize {
    let fp = ext_memset;
    fp(0usize, 0, 1usize)
}
"#,
        Some(2262),
        "cannot call `unsafe` function pointer",
        false,
    );

    // Positive: calling bodyless extern fn inside `unsafe { ... }` succeeds.
    assert_accepted(
        r#"
fn ext_memset(dst: usize, c: i32, n: usize) -> usize;

fn ok_caller() -> usize {
    unsafe { ext_memset(0usize, 0, 1usize) }
}
"#,
        false,
    );
}

// ============================================================================
// Issue 0083: Safe by-value read of non-`Copy` `static` items rejected (`E2225`)
// ============================================================================

#[test]
fn issue_0083_rejects_safe_by_value_static_read_of_non_copy_type() {
    // Safe by-value read of non-`Copy` `static` (`?Tracked`) must fail with E2225.
    assert_rejected(
        r#"
pub trait Copy {}

struct Tracked {
    id: i32,
}

static SLOT: ?Tracked = null;

fn bad() -> ?Tracked {
    let a = SLOT;
    a
}
"#,
        Some(2225),
        "cannot move out of `static` item",
        true,
    );

    // Safe by-value read of a non-`Copy` field inside a `static` struct must also fail with E2225.
    assert_rejected(
        r#"
pub trait Copy {}

struct Tracked {
    id: i32,
}

struct Holder {
    count: u32,
    item: Tracked,
}

static HOLDER: Holder = Holder { count: 0u32, item: Tracked { id: 1 } };

fn bad_field() -> Tracked {
    HOLDER.item
}
"#,
        Some(2225),
        "cannot move out of `static` item",
        true,
    );

    // Positive: `.ref`, `*self` method calls, `Copy` statics, `Copy` fields of non-`Copy` statics,
    // and `unsafe` by-value reads all succeed.
    assert_accepted(
        r#"
pub trait Copy {}

struct Tracked {
    id: i32,
}

impl Tracked {
    fn get_id(*self) -> i32 {
        self.id.*
    }
}

struct Holder {
    count: u32,
    item: Tracked,
}

static COPY_NUM: u32 = 7u32;
static SLOT: Tracked = Tracked { id: 42 };
static HOLDER: Holder = Holder { count: 9u32, item: Tracked { id: 1 } };

fn good() -> i32 {
    let n: u32 = COPY_NUM;
    let p: *Tracked = SLOT.ref;
    let id1: i32 = SLOT.get_id();
    let c: u32 = HOLDER.count;
    let ip: *Tracked = HOLDER.item.ref;
    let id2: i32 = HOLDER.item.get_id();
    let moved: Tracked = unsafe { SLOT };
    let _ = (n, p, c, ip, moved);
    id1 + id2
}
"#,
        true,
    );
}

#[test]
fn case_function_safety_comes_from_the_head_and_checked_body() {
    assert_accepted(
        r#"
pure fn select(v: bool) -> i32;
fn select(case true) -> i32 { 1i32 }
fn select(case false) -> i32 { 2i32 }
fn call() -> i32 {
    let f = select;
    f(true)
}
"#,
        false,
    );
    assert_rejected(
        r#"
unsafe fn select(v: bool) -> i32;
fn select(case _) -> i32 { 1i32 }
fn call() -> i32 { select(true) }
"#,
        Some(2262),
        "cannot call `unsafe` function `select`",
        false,
    );
    assert_rejected(
        r#"
fn external(v: bool) -> i32;
mod nested {
    fn external(v: bool) -> i32;
    fn external(case _) -> i32 { 1i32 }
}
fn call() -> i32 { external(true) }
"#,
        Some(2262),
        "cannot call `unsafe` function `external`",
        false,
    );
    assert_rejected(
        r#"
fn external() -> i32;
fn select(v: bool) -> i32;
fn select(case _) -> i32 { external() }
fn call() -> i32 { select(true) }
"#,
        Some(2262),
        "cannot call `unsafe` function `external`",
        false,
    );
    assert_rejected(
        r#"
fn select(v: bool) -> i32;
fn select(case true) -> i32 { 1i32 }
fn call() -> i32 { select(false) }
"#,
        Some(2301),
        "non-exhaustive pattern function",
        false,
    );
}

#[test]
fn issue_0320_normal_loop_exits_supply_only_void() {
    for src in [
        "fn f() -> i32 { while false {} }",
        "fn f() -> i32 { while true { break; } }",
        "fn f(b: bool) -> i32 { while b {} }",
        "struct Ticket { id: i32 } fn f() -> Ticket { while false {} }",
        "fn f() -> i32 { while true { true match { true if false => continue, _ => break } } }",
        "fn f(b: bool) -> i32 { while true { true match { true if b => continue, _ => break } } }",
        "effect tick(); fn f() -> i32 { while true { tick()# { tick() => break } } }",
        "struct Flag { on: bool } fn f(b: bool) -> i32 { while true { Flag { on: b } match { Flag { on: true } => continue, _ => break } } }",
        "fn f(b: bool) -> i32 { while true { if b { break; }; } }",
        "fn f() -> i32 { while :outer true { while true { break outer; }; } }",
        "fn f(b: bool) -> i32 { while true { b match { true => continue, false => break } } }",
        "fn f() -> i32 { let x: i32 = if true { while false {} } else { 1i32 }; x }",
    ] {
        assert_rejected(src, Some(2202), "void", false);
    }
}

#[test]
fn issue_0320_loops_without_normal_exits_diverge() {
    for src in [
        "fn f() -> bool { while true {} }",
        "struct Flag { on: bool } fn f() -> bool { while true { Flag { on: true } match { Flag { on: true } => return true, _ => break, } } }",
        "fn f() -> bool { while true { return true; } }",
        "fn f() -> bool { while true { continue; break; } }",
        "fn f() -> bool { while :outer true { while true { continue outer; }; break; } }",
        "fn f() -> bool { while true { true match { true if true => continue, _ => break } } }",
        "fn f() -> bool { while true { while true { break; }; } }",
        "fn f() -> bool { while true { if false { break; }; } }",
        "fn f() -> bool { while not false and (false or true) {} }",
        "fn f() -> bool { while true { true match { true => continue, false => break } } }",
        "fn f() { while false {} }",
    ] {
        assert_accepted(src, false);
    }
}

#[test]
fn issue_0336_typed_patterns_constrain_the_input_without_converting_it() {
    for src in [
        "fn f(v: i32) -> bool { v match { (x: bool) => x } }",
        "fn f(v: i32) -> ?i32 { v match { (x: ?i32) => x } }",
        "fn f(v: i32) -> i32 { v match { (_: u32) => 1i32 } }",
        "struct A { n: i32 } struct B { n: i32 } fn f(v: A) -> i32 { v match { (x: B) => x.n } }",
    ] {
        assert_rejected(src, Some(2202), "type mismatch", false);
    }
    for src in [
        "fn f(v: i32) -> i32 { v match { (x: i32) => x } }",
        "fn f(v: T) -> T where T { v match { (x: T) => x } }",
        "fn f(v: ?i32) -> ?i32 { v match { (x: ?i32) => x } }",
    ] {
        assert_accepted(src, false);
    }
}

#[test]
fn issue_0337_alternatives_share_only_compatible_bindings() {
    for src in [
        "enum E { a(i32), b(bool) } fn f(v: E) -> i32 { v match { .a(x) or .b(x) => 1i32 } }",
        "enum E { a(i32), b(?i32) } fn f(v: E) -> i32 { v match { .b(x) or .a(x) => 1i32 } }",
    ] {
        assert_rejected(src, Some(2202), "type mismatch", false);
    }
    for src in [
        "enum E { a(i32), b } fn f(v: E) -> i32 { v match { .a(x) or .b => x } }",
        "enum E { a, b(i32) } fn f(v: E) -> i32 { v match { .a or .b(x) => 0i32 } }",
        "enum E { a(i32), b(i32) } fn f(v: E) -> i32 { v match { .a(x) or .b(y) => 0i32 } }",
        "enum E { a(i32), b(i32), c(i32) } fn f(v: E) -> i32 { v match { .a(x) or .b(_) or .c(x) => x } }",
    ] {
        assert_rejected(src, Some(2202), "same bindings", false);
    }
    for src in [
        "enum E { a(i32), b(i32) } fn f(v: E) -> i32 { v match { .a(x) or .b(x) => x } }",
        "enum E { a(i32), b(i32), c(i32) } fn f(v: E) -> i32 { v match { .a(x) or .b(x) or .c(x) => x } }",
    ] {
        assert_accepted(src, false);
    }
}
