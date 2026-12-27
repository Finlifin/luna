//! End-to-end soundness and precision tests for HO-DOSL
//! (Higher-Order Decidable OSL Projection on NIR).

#[path = "common/scratch.rs"]
mod scratch;

use scratch::TempDir;
use std::{fs, path::Path};

use luna::fcu_driver::check_path_fcu;

fn run_check(
    dir: &TempDir,
    sysroot: &Path,
    name: &str,
    source: &str,
    expected_errors: usize,
    expected_substrings: &[&str],
) {
    let path = dir.join(format!("{name}.fl"));
    fs::write(&path, source).unwrap();
    let report = check_path_fcu(&path, sysroot, &dir.join("cache"), 2).unwrap();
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
fn iterator_foreach_checks_callback_ownership() {
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let dir = TempDir::new("iterator_callback_ownership");
    run_check(
        &dir,
        &sysroot,
        "repeatable_iterator_callback",
        r#"
pub fn main() -> i32 {
    let items = 0u32..3u32;
    var sum = 0u32;
    let sink = sum.ref;
    items.as(Iterator).foreach(|n: u32| { sink.* += n; });
    sum.as(i32)
}
"#,
        0,
        &[],
    );
    run_check(
        &dir,
        &sysroot,
        "consumed_iterator_callback",
        r#"
struct Owner { tag: u32 }
impl Drop for Owner { fn drop(*self) {} }

fn consume(value: Owner) {}

pub fn main() {
    let items = 0u32..3u32;
    let token = Owner { tag: 12u32 }
    items.as(Iterator).foreach(|n: u32| { consume(token); });
}
"#,
        1,
        &["E7401", "affine capture"],
    );
}

#[test]
fn ho_dosl_sysroot_dag_and_verification_prelude_e2e() {
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let dir = TempDir::new("ho_dosl_core1");

    // 1. verification.prelude is auto-imported without any `use verification.*`,
    //    and explicit `verification.*` paths also resolve cleanly.
    run_check(
        &dir,
        &sysroot,
        "verification_prelude_and_explicit_paths",
        r#"
pub spec fn helper_view() -> verification.MemoryView = verification.empty_view();
pub spec fn helper_effect() -> verification.MemoryEffect = verification.empty_effect();

pub fn check_prelude(p: *i32, q: *i32) -> i32
where
    requires separated(p, q),
    requires sub_view(p'reach, p'reach),
    outcomes read(p'reach),
{
    p.*
}
"#,
        0,
        &[],
    );

    // 2. `x'reach` + `.immortal` root lattice + `reach_static` (pure verification spec fn):
    //    - Scalars have empty reach (sub_view(empty, .immortal) holds).
    //    - Global statics (.global ⊆ .immortal) and string literals (.constant ⊆ .immortal) hold.
    //    - Local addresses and structs carrying local pointers are soundly rejected.
    //    - Unproven opaque generics stay abstract Reach(x) and are soundly rejected.
    run_check(
        &dir,
        &sysroot,
        "immortal_accepts_scalar_global_and_constant",
        r#"
static GLOBAL_NUM: i32 = 42;

pub fn require_immortal(v: T)
where
    T,
    requires sub_view(v'reach, .immortal),
{}

pub fn require_static_sugar(v: T)
where
    T,
    requires reach_static(v),
{}

pub fn test_ok() {
    require_immortal(123);
    require_immortal(GLOBAL_NUM.ref);
    require_immortal("hello");
    require_static_sugar(456);
    require_static_sugar(GLOBAL_NUM.ref);
    require_static_sugar("world");
}
"#,
        0,
        &[],
    );

    run_check(
        &dir,
        &sysroot,
        "immortal_rejects_local_pointer",
        r#"
pub fn require_immortal(v: T)
where
    T,
    requires sub_view(v'reach, .immortal),
{}

pub fn test_bad() {
    let local: i32 = 7;
    require_immortal(local.ref);
}
"#,
        1,
        &["E7306"],
    );

    run_check(
        &dir,
        &sysroot,
        "immortal_rejects_struct_carrying_local_pointer",
        r#"
struct Holder {
    p: *i32,
}

pub fn require_static_sugar(v: T)
where
    T,
    requires reach_static(v),
{}

pub fn test_bad() {
    let local: i32 = 7;
    let h = Holder { p: local.ref };
    require_static_sugar(h);
}
"#,
        1,
        &["E7306"],
    );

    run_check(
        &dir,
        &sysroot,
        "immortal_rejects_opaque_generic_not_silently_empty",
        r#"
pub fn require_immortal(v: T)
where
    T,
    requires sub_view(v'reach, .immortal),
{}

pub fn forward_unproven(x: T)
where
    T,
{
    require_immortal(x);
}
"#,
        1,
        &["E7306"],
    );

    // 3. `sub_view` transitivity, cycle soundness, downward monotonicity of `separated`,
    //    and unification with `reach_subset`/`reach_static`.
    run_check(
        &dir,
        &sysroot,
        "sub_view_transitivity_and_separated_monotonicity_ok",
        r#"
pub fn need_sub(x: *i32, y: *i32)
where
    requires sub_view(x, y),
{}

pub fn need_immortal(x: *i32)
where
    requires sub_view(x'reach, .immortal),
{}

pub fn need_sep(x: *i32, y: *i32)
where
    requires separated(x, y),
{}

pub fn transitive_ok(a: *i32, b: *i32, c: *i32)
where
    requires sub_view(a, b),
    requires sub_view(b, c),
    requires sub_view(c, .immortal),
{
    need_sub(a, c);
    need_immortal(a);
}

pub fn unified_sugar_ok(a: *i32, b: *i32)
where
    requires reach_subset(a, b),
    requires reach_static(b),
{
    need_immortal(a);
}

pub fn downward_sep_ok(a: *i32, b: *i32, c: *i32)
where
    requires sub_view(a, b),
    requires separated(b, c),
{
    need_sep(a, c);
}
"#,
        0,
        &[],
    );

    run_check(
        &dir,
        &sysroot,
        "sub_view_cycle_never_fabricates_immortal",
        r#"
pub fn need_immortal(x: *i32)
where
    requires sub_view(x'reach, .immortal),
{}

pub fn cycle_bad(a: *i32, b: *i32)
where
    requires sub_view(a, b),
    requires sub_view(b, a),
{
    need_immortal(a);
}
"#,
        1,
        &["E7306"],
    );

    run_check(
        &dir,
        &sysroot,
        "separated_without_sub_view_rejected",
        r#"
pub fn need_sep(x: *i32, y: *i32)
where
    requires separated(x, y),
{}

pub fn missing_sub_view_bad(a: *i32, b: *i32, c: *i32)
where
    requires separated(b, c),
{
    need_sep(a, c);
}
"#,
        1,
        &["E7307"],
    );
}

#[test]
fn ho_dosl_cap_fact_and_higher_order_call_spec_e2e() {
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let dir = TempDir::new("ho_dosl_core2_core3");

    // 4. Core 2 — Discrete Capability Lattice (`CapFact`) downward inheritance along `sub_view`.
    run_check(
        &dir,
        &sysroot,
        "cap_fact_writable_inherited_but_alignment_proved_on_receiver",
        r#"
pub fn need_writable(p: *i32)
where
    requires p.ghost.mutability == .writable,
    outcomes write(p),
{
    p.* = 10;
}

pub fn need_align4(p: *i32)
where
    requires p.ghost.alignment >= 4,
    outcomes empty_effect(),
{}

pub fn forward_caps_ok(a: *i32, b: *i32)
where
    requires sub_view(a, b),
    requires b.ghost.mutability == .writable,
    requires a.ghost.alignment >= 8,
    outcomes write(a),
{
    need_writable(a);
    need_align4(a);
}
"#,
        0,
        &[],
    );

    run_check(
        &dir,
        &sysroot,
        "cap_fact_readonly_inherited_rejects_write",
        r#"
pub fn write_through_sub_readonly_bad(a: *i32, b: *i32)
where
    requires sub_view(a, b),
    requires b.ghost.mutability == .read_only,
    outcomes write(a),
{
    a.* = 1;
}
"#,
        1,
        &["read-only"],
    );

    run_check(
        &dir,
        &sysroot,
        "cap_fact_insufficient_alignment_rejected",
        r#"
pub fn need_align8(p: *i32)
where
    requires p.ghost.alignment >= 8,
{}

pub fn align_too_weak_bad(a: *i32, b: *i32)
where
    requires sub_view(a, b),
    requires b.ghost.alignment >= 8,
{
    need_align8(a);
}
"#,
        1,
        &["E7305"],
    );

    // 5. Core 3 — Higher-order `'call_outcomes` & `'call_view` via `OptionalOps.map` and custom HOFs.
    run_check(
        &dir,
        &sysroot,
        "optional_map_pure_closure_stays_pure",
        r#"
pub pure fn inc_opt(opt: ?i32) -> ?i32 =
    opt.map(|x: i32| x + 1);

pub fn read_opt(opt: ?*i32) -> ?i32
where
    outcomes read(opt'reach),
= opt.map(|p: *i32| p.*);

pub fn passthrough_opt(p: *i32) -> &p ?*i32 {
    let opt: ?*i32 = p;
    opt.map(|q: *i32| q)
}
"#,
        0,
        &[],
    );

    run_check(
        &dir,
        &sysroot,
        "optional_map_rejects_local_escape_via_call_view",
        r#"
pub fn escape_through_map_bad() -> ?*i32 {
    let local: i32 = 99;
    let opt: ?*i32 = local.ref;
    opt.map(|p: *i32| p)
}
"#,
        1,
        &["E7306"],
    );

    run_check(
        &dir,
        &sysroot,
        "optional_map_rejects_undeclared_write_outcome",
        r#"
pub fn mutate_through_map_bad(opt: ?*i32) -> ?i32
where
    outcomes read(opt'reach),
{
    opt.map(|p: *i32| {
        p.* = 5;
        0
    })
}
"#,
        1,
        &["E7301"],
    );

    run_check(
        &dir,
        &sysroot,
        "custom_hof_call_outcomes_and_call_view",
        r#"
pub fn apply(x: T, f: %c fn(T) -> U) -> &f(x)'call_view U
where
    T,
    U,
    c: Type.vars.Closure,
    outcomes f(x)'call_outcomes,
{
    f(x)
}

pub pure fn apply_pure_ok(v: i32) -> i32 = apply(v, |n: i32| n * 2);

pub fn apply_read_ok(p: *i32) -> i32
where
    outcomes read(p),
= apply(p, |q: *i32| q.*);
"#,
        0,
        &[],
    );

    run_check(
        &dir,
        &sysroot,
        "custom_hof_rejects_local_escape_via_call_view",
        r#"
pub fn apply(x: T, f: %c fn(T) -> U) -> &f(x)'call_view U
where
    T,
    U,
    c: Type.vars.Closure,
    outcomes f(x)'call_outcomes,
{
    f(x)
}

pub fn apply_escape_bad() -> *i32 {
    let local: i32 = 1;
    apply(local.ref, |p: *i32| p)
}
"#,
        1,
        &["E7306"],
    );

    run_check(
        &dir,
        &sysroot,
        "custom_hof_opaque_callback_conservative_sound_fallback",
        r#"
pub fn apply(x: T, f: %c fn(T) -> U) -> &f(x)'call_view U
where
    T,
    U,
    c: Type.vars.Closure,
    outcomes f(x)'call_outcomes,
{
    f(x)
}

pub fn opaque_in_empty_outcomes_bad(x: i32, f: %c fn(i32) -> i32) -> i32
where
    c: Type.vars.Closure,
    outcomes empty_effect(),
{
    apply(x, f)
}
"#,
        4,
        &[
            "E7301",
            "read(.external)",
            "write(.external)",
            "kill(.external)",
            "system()",
        ],
    );

    // 6. Refined callback parameter & struct field sub-contract checking.
    run_check(
        &dir,
        &sysroot,
        "refined_callback_param_and_struct_field_ok",
        r#"
struct CallbackHolder {
    cb: refines { repeatable(itself) and nonescaping_args(itself) } (fn(*i32) -> i32),
}

fn read_only_cb(p: *i32) -> i32
where
    outcomes read(p),
= p.*;

pub fn accept_refined(
    f: refines { repeatable(itself) and nonescaping_args(itself) } (%c fn(*i32) -> i32),
) -> i32
where
    c: Type.vars.Closure,
    outcomes system() and read(.external),
{
    let local: i32 = 5;
    let _holder = CallbackHolder { cb: read_only_cb };
    f(local.ref)
}

pub fn test_refined_ok() -> i32
where
    outcomes system() and read(.external),
{
    accept_refined(|p: *i32| p.*)
}
"#,
        0,
        &[],
    );

    run_check(
        &dir,
        &sysroot,
        "refined_callback_field_rejects_escaping_fn",
        r#"
static var STASH: ?*i32 = null;

struct CallbackHolder {
    cb: refines { repeatable(itself) and nonescaping_args(itself) } (fn(*i32) -> i32),
}

fn escaping_cb(p: *i32) -> i32
where
    outcomes write(.global) and connect(p, .global),
{
    unsafe { STASH = p; }
    0
}

pub fn build_bad_holder() -> CallbackHolder {
    CallbackHolder { cb: escaping_cb }
}
"#,
        1,
        &["nonescaping_args"],
    );

    run_check(
        &dir,
        &sysroot,
        "refined_callback_param_rejects_non_repeatable_closure",
        r#"
struct Token {
    id: i32,
}

fn consume(t: Token) -> i32 = t.id;

pub fn accept_repeatable(
    f: refines { repeatable(itself) } (%c fn() -> i32),
) -> i32
where
    c: Type.vars.Closure,
    outcomes f()'call_outcomes,
{
    f()
}

pub fn pass_once_closure_bad() -> i32 {
    let tok = Token { id: 1 };
    accept_repeatable(|| consume(tok))
}
"#,
        1,
        &["repeatable"],
    );
}

#[test]
fn projected_call_does_not_authorize_the_wrapper_to_write() {
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let dir = TempDir::new("projected_call_scope");
    run_check(
        &dir,
        &sysroot,
        "extra_write",
        r#"
pub fn bad(f: fn(*i32) -> void, p: *i32, other: *i32)
where outcomes f(p)'call_outcomes
{
    other.* = 2;
    f(p);
}
"#,
        1,
        &["E7301"],
    );
    run_check(
        &dir,
        &sysroot,
        "same_argument_write",
        r#"
pub fn bad(f: fn(*i32) -> void, p: *i32)
where outcomes f(p)'call_outcomes
{
    p.* = 2;
    f(p);
}
"#,
        1,
        &["E7301"],
    );
    run_check(
        &dir,
        &sysroot,
        "projected_call",
        r#"
pub fn forward(f: fn(*i32) -> void, p: *i32)
where outcomes f(p)'call_outcomes
{
    f(p);
}
"#,
        0,
        &[],
    );
}

#[test]
fn returns_only_allows_a_declared_borrow_but_forbids_retention() {
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let dir = TempDir::new("returns_only");
    run_check(
        &dir,
        &sysroot,
        "retain",
        include_str!("../../../issues/0418-result-only-callback/repro.fl"),
        1,
        &["E7306", "returns_only"],
    );
    run_check(
        &dir,
        &sysroot,
        "returned",
        r#"
pub fn relay(p: *i32, f: %c fn(*i32) -> *i32) -> &p &f *i32
where c: Type.vars.Closure, requires returns_only(f)
{
    f(p)
}
pub fn example(p: *i32) -> &p *i32 {
    relay(p, |x: *i32| x)
}
"#,
        0,
        &[],
    );
}

#[test]
fn resource_predicates_validate_arity_before_runtime_erasure() {
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let dir = TempDir::new("resource_predicate_arity");
    for (name, predicate) in [
        ("too_many", "separated(a, b, c)"),
        ("too_few", "verification.separated(a)"),
        ("nested", "separated(a, b) and separated(a, b, c)"),
        ("callback", "repeatable(a, b)"),
    ] {
        run_check(
            &dir,
            &sysroot,
            name,
            &format!("pub fn bad(a: *u32, b: *u32, c: *u32)\nwhere requires {predicate}\n{{}}"),
            1,
            &["E2001", "resource predicate", "arguments"],
        );
    }
    run_check(
        &dir,
        &sysroot,
        "alias",
        r#"
use verification.separated as separate;
pub fn excess(a: *u32, b: *u32, c: *u32)
where requires separate(a, b, c)
{}
"#,
        1,
        &["E2001", "separated", "expected 2, got 3"],
    );
    run_check(
        &dir,
        &sysroot,
        "grouped",
        "pub fn grouped(a: *u32, b: *u32, c: *u32)\nwhere requires separated(union_view(a, b), c)\n{}",
        0,
        &[],
    );
    let shadowed = "pure fn separated(a: u32, b: u32, c: u32) -> bool { a == b and b == c }";
    for (name, args, errors, expected) in [
        ("shadowed", "a, b, c", 0, &[][..]),
        (
            "ordinary_arity",
            "a, b",
            1,
            &["E2267", "missing required argument"][..],
        ),
    ] {
        run_check(
            &dir,
            &sysroot,
            name,
            &format!(
                "{shadowed}\npub fn ordinary(a: u32, b: u32, c: u32)\nwhere requires separated({args})\n{{}}"
            ),
            errors,
            expected,
        );
    }
}
