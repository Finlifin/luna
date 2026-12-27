//! End-to-end soundness and precision tests for general `spec fn` expansion
//! in HO-DOSL (`MemoryEffect`, `MemoryView`, and `bool` predicates), including
//! cross-module and cross-package (`.flimg`) expansion and negative rejection controls.

#[path = "common/scratch.rs"]
mod scratch;

use scratch::TempDir;
use std::{fs, path::Path};

use luna::fcu_driver::check_path_fcu;

fn sysroot_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library")
}

fn run_check(
    dir: &TempDir,
    name: &str,
    source: &str,
    expected_errors: usize,
    expected_substrings: &[&str],
) {
    let path = dir.join(format!("{name}.fl"));
    fs::write(&path, source).unwrap();
    let report = check_path_fcu(&path, &sysroot_dir(), &dir.join("cache"), 2).unwrap();
    let diagnostics = report.diagnostics.join("\n");
    assert_eq!(
        report.error_count as usize, expected_errors,
        "{name}: expected {expected_errors} errors, got {}:\n{diagnostics}",
        report.error_count
    );
    for needle in expected_substrings {
        assert!(
            diagnostics.contains(needle),
            "{name}: expected diagnostic containing `{needle}`, got:\n{diagnostics}"
        );
    }
}

#[test]
fn spec_fn_memory_effect_atomics_diamond_if_volatile_and_generic_alloc_e2e() {
    let dir = TempDir::new("spec_fn_mem_effect_core");

    // 1. Plain `spec fn -> MemoryEffect` (read/write/modify), diamond `f(a) and f(b)`,
    //    `if` branch, `connect`, `kill`, `system()` + volatile access, and generic
    //    `Allocator.alloc_state_view` (both regular param and `quote` env param).
    run_check(
        &dir,
        "mem_effect_positive_all",
        r#"
use std.mem.{AllocErr, Allocator, DefaultAllocator, Layout};
use std.collections.Vec;

pub spec fn touch_one(p: *i32) -> MemoryEffect = modify(p);

pub spec fn touch_diamond(a: *i32, b: *i32) -> MemoryEffect =
    touch_one(a) and touch_one(b);

pub spec fn cond_write(flag: bool, a: *i32, b: *i32) -> MemoryEffect =
    if flag { write(a) } else { write(b) };

pub spec fn link_effect(src: *i32, dst: **i32) -> MemoryEffect =
    write(dst) and connect(src, dst);

pub spec fn volatile_write_eff(p: *i32) -> MemoryEffect =
    write(p) and system();

pub spec fn vec_push_eff(v: *Vec<i32>, alloc: *A) -> MemoryEffect
where
    A: Type,
    requires A :- Allocator,
= modify(v, A.as(Allocator).alloc_state_view(alloc))
    and read(.heap)
    and write(.heap)
    and kill(v.buffer(), .heap)
    and system();

pub spec fn generic_alloc_eff(alloc: *A) -> MemoryEffect
where
    A: Type,
    requires A :- Allocator,
= modify(A.as(Allocator).alloc_state_view(alloc))
    and read(.heap)
    and write(.heap)
    and kill(.heap)
    and system();

pub fn do_diamond(a: *i32, b: *i32)
where
    outcomes touch_diamond(a, b),
{
    a.* = a.* + 1;
    b.* = b.* + 2;
}

pub fn do_cond_write(flag: bool, a: *i32, b: *i32)
where
    outcomes cond_write(flag, a, b),
{
    if flag {
        a.* = 10;
    } else {
        b.* = 20;
    }
}

pub fn do_link(src: *i32, dst: **i32)
where
    outcomes link_effect(src, dst),
{
    dst.* = src;
}

pub fn do_volatile_write(p: *i32)
where
    outcomes volatile_write_eff(p),
{
    unsafe {
        builtin.mem.volatile_write(p, 77);
    }
}

pub fn do_generic_alloc(alloc: *A) -> !AllocErr usize
where
    A: Type,
    requires A :- Allocator,
    outcomes generic_alloc_eff(alloc),
{
    let layout? = Layout.new(8u64, 8u64) else { return error AllocErr.InvalidLayout; };
    let blk = alloc.allocate(layout)!;
    let addr = blk.address();
    unsafe {
        alloc.deallocate(blk);
    }
    addr
}

pub fn do_quote_alloc() -> !AllocErr usize
where
    .A: Type = std.mem.SystemAllocator,
    requires A :- Allocator,
    quote .a: lift *A = DefaultAllocator.default,
    outcomes generic_alloc_eff(a),
{
    let layout? = Layout.new(8u64, 8u64) else { return error AllocErr.InvalidLayout; };
    let blk = a.allocate(layout)!;
    let addr = blk.address();
    unsafe {
        a.deallocate(blk);
    }
    addr
}

pub fn do_vec_push(v: *Vec<i32>)
where
    outcomes vec_push_eff(v, DefaultAllocator.default),
{
    v.push(42);
}
"#,
        0,
        &[],
    );

    // 2. Negative: diamond `touch_diamond(a, b)` still rejects writing undeclared `c` (E7301).
    run_check(
        &dir,
        "diamond_rejects_undeclared_third_param",
        r#"
pub spec fn touch_one(p: *i32) -> MemoryEffect = modify(p);
pub spec fn touch_diamond(a: *i32, b: *i32) -> MemoryEffect =
    touch_one(a) and touch_one(b);

pub fn bad_diamond(a: *i32, b: *i32, c: *i32)
where
    outcomes touch_diamond(a, b),
{
    a.* = 1;
    b.* = 2;
    c.* = 3;
}
"#,
        1,
        &["E7301"],
    );

    // 3. Negative: `spec fn` WITHOUT `system()` MUST STILL reject volatile write (E7301)!
    run_check(
        &dir,
        "spec_fn_without_system_still_rejects_volatile",
        r#"
pub spec fn write_no_sys(p: *i32) -> MemoryEffect = write(p);

pub fn bad_volatile(p: *i32)
where
    outcomes write_no_sys(p),
{
    unsafe {
        builtin.mem.volatile_write(p, 99);
    }
}
"#,
        1,
        &["E7301", "system()"],
    );

    // 4. Negative: `spec fn` WITHOUT `connect(src, dst)` MUST STILL reject pointer store (E7301)!
    run_check(
        &dir,
        "spec_fn_without_connect_rejects_store",
        r#"
pub spec fn write_only_dst(dst: **i32) -> MemoryEffect = write(dst);

pub fn bad_link(src: *i32, dst: **i32)
where
    outcomes write_only_dst(dst),
{
    dst.* = src;
}
"#,
        1,
        &["E7301"],
    );

    // 5. Negative: `if` branch `spec fn` still rejects undeclared write on `c` (E7301).
    run_check(
        &dir,
        "if_spec_fn_rejects_undeclared_write",
        r#"
pub spec fn cond_write(flag: bool, a: *i32, b: *i32) -> MemoryEffect =
    if flag { write(a) } else { write(b) };

pub fn bad_cond(flag: bool, a: *i32, b: *i32, c: *i32)
where
    outcomes cond_write(flag, a, b),
{
    if flag {
        a.* = 1;
    } else {
        c.* = 2;
    }
}
"#,
        1,
        &["E7301"],
    );

    // 6. Negative: generic `Allocator` `spec fn` missing `alloc_state_view` STILL rejected (E7301).
    run_check(
        &dir,
        "generic_alloc_missing_state_view_rejected",
        r#"
use std.mem.{AllocErr, Allocator, Layout};

pub spec fn bad_alloc_eff() -> MemoryEffect =
    read(.heap) and write(.heap) and kill(.heap) and system();

pub fn bad_do_alloc(alloc: *A) -> !AllocErr usize
where
    A: Type,
    requires A :- Allocator,
    outcomes bad_alloc_eff(),
{
    let layout? = Layout.new(8u64, 8u64) else { return error AllocErr.InvalidLayout; };
    let blk = alloc.allocate(layout)!;
    blk.address()
}
"#,
        2,
        &["E7301", "read(alloc)", "write(alloc)"],
    );

    // 7. Positive + Negative: `spec fn -> MemoryEffect` containing `connect` propagates
    //    across `pub` boundary so caller cannot smuggle a local pointer out via `dst`.
    run_check(
        &dir,
        "spec_fn_connect_propagates_to_caller_and_catches_escape",
        r#"
pub spec fn link_effect(src: *i32, dst: **i32) -> MemoryEffect =
    write(dst) and connect(src, dst);

pub fn stash_ptr(src: *i32, dst: **i32)
where
    outcomes link_effect(src, dst),
{
    dst.* = src;
}

pub fn escape_local_bad(out_slot: **i32) {
    let local: i32 = 42;
    stash_ptr(local.ref, out_slot);
}
"#,
        1,
        &["E7306"],
    );
}

#[test]
fn spec_fn_memory_effect_match_call_outcomes_and_drop_outcomes_e2e() {
    let dir = TempDir::new("spec_fn_match_call_drop");

    // 1. Positive: `OptionalOps.map` and `ErrorResultOps.map` patterns wrapped in
    //    `spec fn -> MemoryEffect` and `spec fn -> MemoryView` with `match`, `'call_outcomes`,
    //    `'drop_outcomes`, and `'call_view`.
    run_check(
        &dir,
        "match_call_drop_outcomes_positive",
        r#"
pub spec fn opt_map_view(opt: ?T, f: %c fn(T) -> U) -> MemoryView
where
    T,
    U,
    c: Type.vars.Closure,
= opt match {
    value? => f(value)'call_view,
    null => empty_view(),
};

pub spec fn opt_map_outcomes(opt: ?T, f: %c fn(T) -> U) -> MemoryEffect
where
    T,
    U,
    c: Type.vars.Closure,
= opt match {
    value? => f(value)'call_outcomes,
    null => f'drop_outcomes,
};

pub fn my_opt_map(opt: ?T, f: %c fn(T) -> U) -> &(opt_map_view(opt, f)) ?U
where
    T,
    U,
    c: Type.vars.Closure,
    outcomes opt_map_outcomes(opt, f),
{
    opt match {
        value? => f(value),
        null => null,
    }
}

enum SampleErr {
    Failed,
}

pub spec fn err_map_view(res: !SampleErr T, f: %c fn(T) -> U) -> MemoryView
where
    T,
    U,
    c: Type.vars.Closure,
= res match {
    value! => f(value)'call_view,
    error _ => empty_view(),
};

pub spec fn err_map_outcomes(res: !SampleErr T, f: %c fn(T) -> U) -> MemoryEffect
where
    T,
    U,
    c: Type.vars.Closure,
= res match {
    value! => f(value)'call_outcomes,
    error _ => f'drop_outcomes,
};

pub fn my_err_map(res: !SampleErr T, f: %c fn(T) -> U) -> &(err_map_view(res, f)) !SampleErr U
where
    T,
    U,
    c: Type.vars.Closure,
    outcomes err_map_outcomes(res, f),
{
    res match {
        value! => f(value),
        error e => error e,
    }
}

pub pure fn inc_via_spec_opt_map(opt: ?i32) -> ?i32 =
    my_opt_map(opt, |x: i32| x + 1);

pub fn read_via_spec_opt_map(opt: ?*i32) -> ?i32
where
    outcomes read(opt'reach),
= my_opt_map(opt, |p: *i32| p.*);

pub fn passthrough_via_spec_opt_map(p: *i32) -> &p ?*i32 {
    let opt: ?*i32 = p;
    my_opt_map(opt, |q: *i32| q)
}

pub pure fn inc_via_spec_err_map(res: !SampleErr i32) -> !SampleErr i32 =
    my_err_map(res, |x: i32| x + 1);
"#,
        0,
        &[],
    );

    // 2. Negative: mutating callback passed to `my_opt_map` under `outcomes read(opt'reach)` -> E7301!
    run_check(
        &dir,
        "match_call_outcomes_rejects_undeclared_write_in_caller",
        r#"
pub spec fn opt_map_view(opt: ?T, f: %c fn(T) -> U) -> MemoryView
where
    T,
    U,
    c: Type.vars.Closure,
= opt match {
    value? => f(value)'call_view,
    null => empty_view(),
};

pub spec fn opt_map_outcomes(opt: ?T, f: %c fn(T) -> U) -> MemoryEffect
where
    T,
    U,
    c: Type.vars.Closure,
= opt match {
    value? => f(value)'call_outcomes,
    null => f'drop_outcomes,
};

pub fn my_opt_map(opt: ?T, f: %c fn(T) -> U) -> &(opt_map_view(opt, f)) ?U
where
    T,
    U,
    c: Type.vars.Closure,
    outcomes opt_map_outcomes(opt, f),
{
    opt match {
        value? => f(value),
        null => null,
    }
}

pub fn mutate_bad(opt: ?*i32) -> ?i32
where
    outcomes read(opt'reach),
{
    my_opt_map(opt, |p: *i32| {
        p.* = 9;
        0
    })
}
"#,
        1,
        &["E7301"],
    );

    // 3. Negative: wrapper with `opt_map_outcomes` performing an ambient write -> E7301!
    run_check(
        &dir,
        "match_call_outcomes_rejects_ambient_write_in_wrapper",
        r#"
pub spec fn opt_map_outcomes(opt: ?i32, f: %c fn(i32) -> i32) -> MemoryEffect
where
    c: Type.vars.Closure,
= opt match {
    value? => f(value)'call_outcomes,
    null => f'drop_outcomes,
};

pub fn bad_wrapper(opt: ?i32, f: %c fn(i32) -> i32, extra: *i32) -> ?i32
where
    c: Type.vars.Closure,
    outcomes opt_map_outcomes(opt, f),
{
    extra.* = 1;
    opt match {
        value? => f(value),
        null => null,
    }
}
"#,
        1,
        &["E7301"],
    );

    // 4. Negative: local pointer escaping through `my_opt_map`'s `opt_map_view` -> E7306!
    run_check(
        &dir,
        "match_call_view_rejects_local_escape",
        r#"
pub spec fn opt_map_view(opt: ?T, f: %c fn(T) -> U) -> MemoryView
where
    T,
    U,
    c: Type.vars.Closure,
= opt match {
    value? => f(value)'call_view,
    null => empty_view(),
};

pub spec fn opt_map_outcomes(opt: ?T, f: %c fn(T) -> U) -> MemoryEffect
where
    T,
    U,
    c: Type.vars.Closure,
= opt match {
    value? => f(value)'call_outcomes,
    null => f'drop_outcomes,
};

pub fn my_opt_map(opt: ?T, f: %c fn(T) -> U) -> &(opt_map_view(opt, f)) ?U
where
    T,
    U,
    c: Type.vars.Closure,
    outcomes opt_map_outcomes(opt, f),
{
    opt match {
        value? => f(value),
        null => null,
    }
}

pub fn escape_local_bad() -> ?*i32 {
    let local: i32 = 55;
    let opt: ?*i32 = local.ref;
    my_opt_map(opt, |p: *i32| p)
}
"#,
        1,
        &["E7306"],
    );
}

#[test]
fn spec_fn_multi_arg_memory_view_e2e() {
    let dir = TempDir::new("spec_fn_multi_arg_view");

    // 1. Positive: multi-arg `spec fn -> MemoryView` (`union_view(a, b)`) preserves reachability
    //    across ALL arguments and works across submodules.
    run_check(
        &dir,
        "multi_arg_view_positive",
        r#"
mod views {
    pub spec fn both_views(a: *i32, b: *i32) -> MemoryView = union_view(a, b);
}

pub fn pick(cond: bool, a: *i32, b: *i32) -> &(views.both_views(a, b)) *i32 {
    if cond { a } else { b }
}

pub fn caller_ok(cond: bool, x: *i32, y: *i32) -> &(x, y) *i32 {
    pick(cond, x, y)
}
"#,
        0,
        &[],
    );

    // 2. Negative: caller returning `pick(cond, global.ref, local.ref)` MUST be rejected (E7306)
    //    because `both_views(a, b)` publishes Reach(b) (arg 2), NOT just arg 1!
    run_check(
        &dir,
        "multi_arg_view_catches_second_arg_escape_at_caller",
        r#"
static GLOBAL_X: i32 = 1;

pub spec fn both_views(a: *i32, b: *i32) -> MemoryView = union_view(a, b);

pub fn pick(cond: bool, a: *i32, b: *i32) -> &(both_views(a, b)) *i32
where
    outcomes empty_effect(),
{
    if cond { a } else { b }
}

pub fn bad_escape(cond: bool) -> *i32 {
    let local: i32 = 2;
    pick(cond, GLOBAL_X.ref, local.ref)
}
"#,
        1,
        &["E7306"],
    );

    // 3. Negative: `only_first(a, b) = a` rejects returning `b` (E7304).
    run_check(
        &dir,
        "multi_arg_view_only_first_rejects_returning_second",
        r#"
pub spec fn only_first(a: *i32, b: *i32) -> MemoryView = a;

pub fn bad_pick(cond: bool, a: *i32, b: *i32) -> &(only_first(a, b)) *i32 {
    if cond { a } else { b }
}
"#,
        1,
        &["E7304"],
    );

    // 4. Negative: `opt_map_view(opt, f)` rejects returning an unrelated `extra: *i32` (E7304).
    run_check(
        &dir,
        "match_call_view_rejects_unrelated_param_return",
        r#"
pub spec fn opt_map_view(opt: ?*i32, f: %c fn(*i32) -> *i32) -> MemoryView
where
    c: Type.vars.Closure,
= opt match {
    value? => f(value)'call_view,
    null => empty_view(),
};

pub fn bad_return_extra(opt: ?*i32, extra: *i32, f: %c fn(*i32) -> *i32) -> &(opt_map_view(opt, f)) ?*i32
where
    c: Type.vars.Closure,
{
    opt match {
        _? => extra,
        null => null,
    }
}
"#,
        1,
        &["E7304"],
    );
}

#[test]
fn spec_fn_bool_requires_and_refines_e2e() {
    let dir = TempDir::new("spec_fn_bool_predicates");

    // 1. Positive: user `spec fn -> bool` in `requires` AND `refines { pred(itself) }`
    //    AND struct field refinements AND `pairwise_separated` AND `separated(union_view(...), ...)`
    //    AND arithmetic `spec fn -> bool` inside `verified fn` (0 spurious E7504!).
    run_check(
        &dir,
        "bool_spec_fn_requires_and_refines_positive",
        r#"
pub spec fn repeatable_scoped(f: F) -> bool
where
    F,
= repeatable(f) and nonescaping_args(f);

pub spec fn pairwise_separated(a: MemoryView, b: MemoryView, c: MemoryView) -> bool =
    separated(a, b) and separated(b, c) and separated(a, c);

pub spec fn positive_i32(x: i32) -> bool = x > 0;

struct ScopedHolder {
    cb: refines { repeatable_scoped(itself) } (fn(*i32) -> i32),
}

fn read_cb(p: *i32) -> i32
where
    outcomes read(p),
= p.*;

pub verified fn take_requires_scoped(f: %c fn(*i32) -> i32) -> i32
where
    c: Type.vars.Closure,
    requires repeatable_scoped(f),
    outcomes system() and read(.external),
{
    let local: i32 = 10;
    let a = f(local.ref);
    let b = f(local.ref);
    a + b
}

pub verified fn take_refines_scoped(
    f: refines { repeatable_scoped(itself) } (%c fn(*i32) -> i32),
) -> i32
where
    c: Type.vars.Closure,
    outcomes system() and read(.external),
{
    let local: i32 = 20;
    let _h = ScopedHolder { cb: read_cb };
    f(local.ref)
}

pub verified fn need_sep(a: *i32, b: *i32)
where
    requires separated(a, b),
    outcomes empty_effect(),
{}

pub verified fn take_pairwise(a: *i32, b: *i32, c: *i32)
where
    requires pairwise_separated(a, b, c),
    outcomes empty_effect(),
{
    need_sep(a, b);
    need_sep(b, c);
    need_sep(a, c);
}

pub verified fn take_union_sep(a: *i32, b: *i32, c: *i32)
where
    requires separated(union_view(a, b), c),
    outcomes empty_effect(),
{
    need_sep(a, c);
    need_sep(b, c);
}

pub verified fn need_positive(x: i32) -> i32
where
    requires positive_i32(x),
= x;

pub verified fn verified_callers_ok(p: *i32, q: *i32, r: *i32) -> i32
where
    requires pairwise_separated(p, q, r),
    outcomes system() and read(.external),
{
    take_pairwise(p, q, r);
    take_union_sep(p, q, r);
    let _v1 = take_requires_scoped(|x: *i32| x.*);
    let _v2 = take_refines_scoped(|x: *i32| x.*);
    need_positive(5)
}
"#,
        0,
        &[],
    );

    // 2. Negative: `requires repeatable_scoped(f)` rejects non-repeatable (affine-capturing) closure!
    run_check(
        &dir,
        "requires_repeatable_scoped_rejects_once_closure",
        r#"
struct Token { id: i32 }
fn consume(t: Token) -> i32 = t.id;

pub spec fn repeatable_scoped(f: F) -> bool
where
    F,
= repeatable(f) and nonescaping_args(f);

pub fn take_scoped(f: %c fn() -> i32) -> i32
where
    c: Type.vars.Closure,
    requires repeatable_scoped(f),
    outcomes f()'call_outcomes,
{
    f()
}

pub fn bad_once() -> i32 {
    let tok = Token { id: 1 };
    take_scoped(|| consume(tok))
}
"#,
        1,
        &["repeatable"],
    );

    // 3. Negative: `refines { repeatable_scoped(itself) }` rejects escaping callback on struct field!
    run_check(
        &dir,
        "refines_repeatable_scoped_rejects_escaping_cb",
        r#"
static var STASH: ?*i32 = null;

pub spec fn repeatable_scoped(f: F) -> bool
where
    F,
= repeatable(f) and nonescaping_args(f);

struct ScopedHolder {
    cb: refines { repeatable_scoped(itself) } (fn(*i32) -> i32),
}

fn escaping_cb(p: *i32) -> i32
where
    outcomes write(.global) and connect(p, .global),
{
    unsafe { STASH = p; }
    0
}

pub fn bad_holder() -> ScopedHolder {
    ScopedHolder { cb: escaping_cb }
}
"#,
        1,
        &["nonescaping_args"],
    );

    // 4. Negative: `requires pairwise_separated(a, b, c)` rejects aliasing args `(p, p, q)` (E7307)!
    run_check(
        &dir,
        "requires_pairwise_separated_rejects_alias",
        r#"
pub spec fn pairwise_separated(a: MemoryView, b: MemoryView, c: MemoryView) -> bool =
    separated(a, b) and separated(b, c) and separated(a, c);

pub fn three_way(a: *i32, b: *i32, c: *i32)
where
    requires pairwise_separated(a, b, c),
{}

pub fn bad_alias(p: *i32, q: *i32)
where
    requires separated(p, q),
{
    three_way(p, p, q);
}
"#,
        1,
        &["E7307"],
    );

    // 5. Negative: arithmetic `spec fn -> bool` rejects unproven arg in `verified fn` (E7504)!
    run_check(
        &dir,
        "requires_arith_spec_fn_rejects_unproven_verified_call",
        r#"
pub spec fn positive_i32(x: i32) -> bool = x > 0;

pub verified fn need_positive(x: i32) -> i32
where
    requires positive_i32(x),
= x;

pub verified fn bad_unproven(k: i32) -> i32 {
    need_positive(k)
}
"#,
        1,
        &["E7504"],
    );

    // 6. Negative: opaque bodyless `spec fn -> bool` is NOT silently treated as non-runtime (E7504)!
    run_check(
        &dir,
        "requires_opaque_spec_fn_still_rejected_in_verified",
        r#"
pub spec fn unknown_pred(x: i32) -> bool;

pub verified fn need_unknown(x: i32) -> i32
where
    requires unknown_pred(x),
= x;

pub verified fn bad_opaque(k: i32) -> i32 {
    need_unknown(k)
}
"#,
        1,
        &["E7504"],
    );
}

#[test]
fn spec_fn_cross_package_flimg_dosl_abstraction_e2e() {
    let dir = TempDir::new("spec_fn_cross_pkg_dosl");
    let lib_dir = dir.join("dosl_lib");
    let app_ok_dir = dir.join("dosl_app_ok");
    let app_bad_dir = dir.join("dosl_app_bad");
    fs::create_dir_all(lib_dir.join("src")).unwrap();
    fs::create_dir_all(app_ok_dir.join("src")).unwrap();
    fs::create_dir_all(app_bad_dir.join("src")).unwrap();

    fs::write(
        lib_dir.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.dosl",
    name: "dosl_lib",
    version: "0.1.0",
    entry: "src/lib.fl",
    implicit_prelude: false,
}
"#,
    )
    .unwrap();

    fs::write(
        lib_dir.join("src/lib.fl"),
        r#"
use builtin.{i32, bool, Type};

pub spec fn lib_io_write(p: *i32) -> MemoryEffect = write(p) and system();

pub spec fn lib_write_only(p: *i32) -> MemoryEffect = write(p);

pub spec fn lib_pair_view(a: *i32, b: *i32) -> MemoryView = union_view(a, b);

pub spec fn lib_repeatable_scoped(f: F) -> bool
where
    F,
= repeatable(f) and nonescaping_args(f);

pub spec fn lib_opt_map_view(opt: ?T, f: %c fn(T) -> U) -> MemoryView
where
    T,
    U,
    c: Type.vars.Closure,
= opt match {
    value? => f(value)'call_view,
    null => empty_view(),
};

pub spec fn lib_opt_map_outcomes(opt: ?T, f: %c fn(T) -> U) -> MemoryEffect
where
    T,
    U,
    c: Type.vars.Closure,
= opt match {
    value? => f(value)'call_outcomes,
    null => f'drop_outcomes,
};
"#,
    )
    .unwrap();

    let app_pkg_toml = r#"pub const PACKAGE = {
    namespace: "test.dosl",
    name: "dosl_app",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {
        dosl_lib: {
            namespace: "test.dosl",
            version: ">=0.1.0",
            path: "../dosl_lib",
        },
    },
}
"#;

    // Positive cross-package consumer: uses all 3 categories (`MemoryEffect`, `MemoryView`, `bool`)
    // imported across `.flimg` package boundary!
    fs::write(app_ok_dir.join("package.fl"), app_pkg_toml).unwrap();
    fs::write(
        app_ok_dir.join("src/main.fl"),
        r#"
use builtin.{i32, bool, Type};
use dosl_lib.{
    lib_io_write,
    lib_pair_view,
    lib_repeatable_scoped,
    lib_opt_map_view,
    lib_opt_map_outcomes,
};

pub fn cross_pkg_volatile(p: *i32)
where
    outcomes lib_io_write(p),
{
    unsafe {
        builtin.mem.volatile_write(p, 123);
    }
}

pub fn cross_pkg_pick(cond: bool, a: *i32, b: *i32) -> &(lib_pair_view(a, b)) *i32 {
    if cond { a } else { b }
}

pub fn cross_pkg_map(opt: ?T, f: %c fn(T) -> U) -> &(lib_opt_map_view(opt, f)) ?U
where
    T,
    U,
    c: Type.vars.Closure,
    outcomes lib_opt_map_outcomes(opt, f),
{
    opt match {
        value? => f(value),
        null => null,
    }
}

pub verified fn cross_pkg_scoped(
    f: refines { lib_repeatable_scoped(itself) } (%c fn(*i32) -> i32),
) -> i32
where
    c: Type.vars.Closure,
    outcomes system() and read(.external),
{
    let v: i32 = 5;
    f(v.ref)
}

pub verified fn main() -> i32
where
    outcomes system() and read(.external),
{
    let x: i32 = 7;
    let y: i32 = 8;
    let p = cross_pkg_pick(true, x.ref, y.ref);
    let m = cross_pkg_map(p, |q: *i32| q.*);
    let _r = cross_pkg_scoped(|q: *i32| q.*);
    m match {
        v? => v,
        null => 0,
    }
}
"#,
    )
    .unwrap();

    let cache = dir.join("cache");
    let ok_rep =
        check_path_fcu(&app_ok_dir.join("src/main.fl"), &sysroot_dir(), &cache, 2).unwrap();
    let ok_diags = ok_rep.diagnostics.join("\n");
    assert_eq!(
        ok_rep.error_count, 0,
        "cross_pkg_ok: expected 0 errors, got {}:\n{ok_diags}",
        ok_rep.error_count
    );

    // Negative cross-package consumer: verifies cross-package `spec fn`s STILL enforce
    // missing `system()` (E7301), arg-2 local escape via `lib_pair_view` (E7306),
    // and `nonescaping_args` via `lib_repeatable_scoped`!
    fs::write(app_bad_dir.join("package.fl"), app_pkg_toml).unwrap();
    fs::write(
        app_bad_dir.join("src/main.fl"),
        r#"
use builtin.{i32, bool, Type};
use dosl_lib.{lib_write_only, lib_pair_view, lib_repeatable_scoped};

static GLOBAL_G: i32 = 1;
static var STASH: ?*i32 = null;

pub fn bad_cross_pkg_volatile(p: *i32)
where
    outcomes lib_write_only(p),
{
    unsafe {
        builtin.mem.volatile_write(p, 5);
    }
}

pub fn pick(cond: bool, a: *i32, b: *i32) -> &(lib_pair_view(a, b)) *i32
where
    outcomes empty_effect(),
{
    if cond { a } else { b }
}

pub fn bad_cross_pkg_escape(cond: bool) -> *i32 {
    let local: i32 = 2;
    pick(cond, GLOBAL_G.ref, local.ref)
}

fn escaping_cb(p: *i32) -> i32
where
    outcomes write(.global) and connect(p, .global),
{
    unsafe { STASH = p; }
    0
}

struct Holder {
    cb: refines { lib_repeatable_scoped(itself) } (fn(*i32) -> i32),
}

pub fn bad_cross_pkg_holder() -> Holder {
    Holder { cb: escaping_cb }
}
"#,
    )
    .unwrap();

    let bad_rep =
        check_path_fcu(&app_bad_dir.join("src/main.fl"), &sysroot_dir(), &cache, 2).unwrap();
    let bad_diags = bad_rep.diagnostics.join("\n");
    assert_eq!(
        bad_rep.error_count, 3,
        "cross_pkg_bad: expected 3 errors (E7301 + E7306 escape + E7306 nonescaping_args), got {}:\n{bad_diags}",
        bad_rep.error_count
    );
    assert!(
        bad_diags.contains("E7301") && bad_diags.contains("system()"),
        "cross_pkg_bad: expected E7301 system(), got:\n{bad_diags}"
    );
    assert!(
        bad_diags.contains("E7306") && bad_diags.contains("nonescaping_args"),
        "cross_pkg_bad: expected E7306 nonescaping_args, got:\n{bad_diags}"
    );
}

#[test]
fn checked_spec_predicates_route_arguments_before_erasure() {
    let dir = TempDir::new("spec_predicate_arguments");
    let helpers = r#"
spec fn disjoint(a: MemoryView, b: MemoryView) -> bool { separated(a, b) }
spec fn with_default(a: MemoryView, .b: MemoryView = empty_view()) -> bool { separated(a, b) }
spec fn many(a: MemoryView, ...bs: MemoryView) -> bool { separated(a, bs) }
"#;
    run_check(
        &dir,
        "valid_predicates",
        &format!(
            r#"{helpers}
pub fn valid(a: *u32, b: *u32, c: *u32)
where
    requires disjoint(a, b),
    requires with_default(a),
    requires with_default(a, .b = b),
    requires many(a),
    requires many(a, b, c),
    requires many(a, .bs = b),
{{}}
"#
        ),
        0,
        &[],
    );
    for (name, requirement, diagnostic) in [
        ("excess", "disjoint(a, b, c)", "too many arguments"),
        ("missing", "disjoint(a)", "missing required argument"),
        (
            "nested",
            "disjoint(a, b) and disjoint(a, b, c)",
            "too many arguments",
        ),
        (
            "unknown",
            "with_default(a, .other = b)",
            "unknown named argument",
        ),
        ("missing_fixed", "many()", "missing required argument"),
        (
            "duplicate",
            "with_default(a, .b = b, .b = c)",
            "duplicate input",
        ),
        (
            "conflict",
            "many(a, b, .bs = c)",
            "conflicting variadic inputs",
        ),
    ] {
        run_check(
            &dir,
            name,
            &format!(
                "{helpers}\npub fn bad(a: *u32, b: *u32, c: *u32)\nwhere requires {requirement}\n{{}}"
            ),
            1,
            &["E2267", diagnostic],
        );
    }
}

#[test]
fn separation_wrappers_bind_named_defaults_and_all_collected_views() {
    let dir = TempDir::new("spec_projection_bindings");
    let wrappers = r#"
spec fn positional(.skip: MemoryView = empty_view(), a: MemoryView, b: MemoryView) -> bool {
    separated(a, b)
}
spec fn fallback(a: MemoryView, b: MemoryView, .target: MemoryView = b) -> bool {
    separated(a, target)
}
spec fn many(a: MemoryView, ...bs: MemoryView) -> bool { separated(a, bs) }
"#;
    for (name, requirement) in [
        ("leading_default", "positional(a, c)"),
        ("omitted", "fallback(a, c)"),
        ("named", "fallback(a, b, .target = c)"),
        ("variadic", "many(a, b, c)"),
    ] {
        run_check(
            &dir,
            name,
            &format!(
                r#"{wrappers}
pub fn need(a: *u32, b: *u32, c: *u32)
where requires {requirement}
{{}}
pub fn invalid(p: *u32, q: *u32)
where requires separated(p, q)
{{ need(p, q, p); }}
"#
            ),
            1,
            &["E7307", "alias"],
        );
    }
}

#[test]
fn fixed_predicate_arguments_use_the_as_cell_protocol() {
    let dir = TempDir::new("fixed_predicate_as_cell");
    run_check(
        &dir,
        "view_inputs",
        r#"
use std.prelude.*;
struct Window { data: *u32, }
impl AsCell for Window {
    spec fn as_cell(self) -> MemoryView { self.data'refcell }
}
spec fn detached(a: MemoryView, .b: MemoryView = empty_view()) -> bool { separated(a, b) }
pub fn root(a: *u32) where requires detached(a, .b = .external) {}
pub fn named(a: *u32, b: ?*u32) where requires detached(a, .b = b) {}
pub fn slice_view(a: *u32, b: Slice<u32>) where requires separated(a, b) {}
pub fn optional_view(a: *u32, b: ?*u32) where requires separated(a, b) {}
pub fn custom_view(a: *u32, b: Window) where requires separated(a, b) {}
pub fn conditional(a: *u32, b: Slice<u32>, flag: bool)
where requires separated(if flag { b } else { empty_view() }, a)
{}
"#,
        0,
        &[],
    );
    for (name, requirement) in [
        ("no_view", "separated(a, b)"),
        ("not_a_root", "separated(a, .strange_zone)"),
        ("named_no_view", "detached(a, .b = b)"),
        ("named_not_a_root", "detached(a, .b = .strange_zone)"),
        ("named_symbol", "detached(a, .b = s)"),
    ] {
        run_check(
            &dir,
            name,
            &format!(
                r#"
spec fn detached(a: MemoryView, .b: MemoryView = empty_view()) -> bool {{ separated(a, b) }}
pub fn invalid(a: *u32, b: u32, s: Symbol)
where requires {requirement}
{{}}
"#
            ),
            1,
            &["E2202", "AsCell"],
        );
    }
    run_check(
        &dir,
        "no_branch_view",
        r#"
pub fn invalid(a: *u32, b: u32, flag: bool)
where requires separated(if flag { b } else { empty_view() }, a)
{}
"#,
        1,
        &["E2202", "AsCell"],
    );
}
