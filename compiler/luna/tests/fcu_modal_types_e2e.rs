//! End-to-end conformance suite for Proposal 0017 (`A Calculus of Modal Types for Flurry`).
//!
//! Covers all rules and conformance obligations in Proposal 0017 §§1–8:
//! - §2 Error Modal Type (`!ρ A`): trailing/leading/lone `catch` execution order, early exits,
//!   success skip, affine (`Once`) double-consumption rejection, `!∅ A ≡ A`, `!ρ (!τ A) ≡ !(ρ ∪ τ) A`,
//!   partial payload coverage forwarding, and error arm re-raising the same label.
//! - §3 Effect Modal Type (`#ε A`): `#∅ A ≡ A`, `#ε (#δ A) ≡ #(ε · δ) A`, `#ask<T> #ask<U> A`
//!   vs `#[ask<T>, ask<U>] A` layering under `U = T`, direct vs deep resumption (`Once`),
//!   deep re-installation after forwarding, abandonment cleanup on the hidden abort channel,
//!   and §6.1 mixed elimination (`Y = A` vs `Y = !ρ A`).
//! - §4 Closure Modal Type (`%c A`): `%{} A ≡ A`, α-renaming of local bindings, pinned external
//!   identities, missing acquisition path, reusing a moved captured field, and reverse-order cleanup.
//! - §5 Reachability Modal Type (`&r A`): `&r (&s A) ≡ &(r, s) A`, single shallowest `AsCell`,
//!   post-cleanup `Escape` validity (moving owner vs deallocation/reallocation vs local owner drop),
//!   and `!ρ (&r A)` vs `&r (!ρ A)` error-payload scoping.
//! - §6 Six pairwise interactions (`!`&`#`, `!`&`%`, `!`&`&`, `#`&`%`, `#`&`&`, `%`&`&`).
//! - §7 Complete derivation of `%{enabled: bool} fn(s: str) -> #check !ReadErr &s str`.

mod common;

use common::{TempDir, shared_cache_dir};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("compiler dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

fn with_large_stack<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(f)
        .expect("spawn test thread with 16MiB stack")
        .join()
        .unwrap_or_else(|p| std::panic::resume_unwind(p))
}

fn check_source(label: &str, src: &str) -> (usize, String) {
    let label = label.to_string();
    let src = src.to_string();
    with_large_stack(move || {
        let dir = TempDir::new(&label);
        let path = dir.join("case.fl");
        fs::write(&path, src).expect("write flurry case");
        let rep = check_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), 2)
            .expect("run check_path_fcu");
        (rep.error_count, rep.diagnostics.join("\n"))
    })
}

fn assert_check_ok(label: &str, src: &str) {
    let (n, diag) = check_source(label, src);
    assert_eq!(n, 0, "[{label}] expected check success, got:\n{diag}");
}

fn assert_check_rejects(label: &str, src: &str, expected_substrings: &[&str]) {
    let (n, diag) = check_source(label, src);
    assert!(
        n > 0,
        "[{label}] expected semantic rejection ({expected_substrings:?}), but check succeeded!"
    );
    if !expected_substrings.is_empty() {
        assert!(
            expected_substrings.iter().any(|s| diag.contains(s)),
            "[{label}] expected diagnostic containing one of {expected_substrings:?}, got:\n{diag}"
        );
    }
}

fn build_and_run_exit_code(label: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let label = label.to_string();
    let src = src.to_string();
    with_large_stack(move || {
        let dir = TempDir::new(&label);
        let path = dir.join("case.fl");
        let bin = dir.join("case_bin");
        fs::write(&path, src).expect("write flurry case");
        let opts = FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        };
        build_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), &bin, opts)
            .unwrap_or_else(|e| panic!("[{label}] ({opt_level:?}) build failed: {e}"));
        let out = Command::new(&bin)
            .output()
            .unwrap_or_else(|e| panic!("[{label}] run failed: {e}"));
        out.status.code().unwrap_or(-1)
    })
}

fn build_and_run_o0_and_o2(label: &str, src: &str, expected_exit: i32) {
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code(&format!("{label}_{opt:?}"), src, opt);
        assert_eq!(
            code, expected_exit,
            "[{label}] ({opt:?}): expected exit {expected_exit}, got {code}"
        );
    }
}

// ── §2 Error Modal Type (`!ρ A`) ──────────────────────────────────────────────

#[test]
fn p17_s2_error_modal_trailing_and_leading_catch_runtime() {
    let src = r#"
enum IoErr { Missing, Denied, }
enum ParseErr { Bad, }

fn produce(mode: i32) -> ![IoErr, ParseErr] i32 {
    if mode == 0i32 { return 77i32; }
    if mode == 1i32 { return error IoErr.Missing; }
    error ParseErr.Bad
}

-- 1. Hit & miss & success with leading + matching + trailing catch:
--    Hit runs leading (1) -> matching (2) -> trailing (3), returning trailing result (90).
--    Miss runs leading (1) -> skips matching -> trailing (3), returning trailing result (90).
--    Success skips all three (log stays 0), returning 77.
fn run_full(mode: i32, log: *i32) -> i32 {
    produce(mode)! {
        catch _ => { log.* = log.* * 10i32 + 1i32; },
        IoErr.Missing => { log.* = log.* * 10i32 + 2i32; 33i32 },
        catch _ => { log.* = log.* * 10i32 + 3i32; 90i32 },
    }
}

-- 2. Lone catch is trailing and binds full error-qualified value.
fn run_lone_catch(mode: i32, log: *i32) -> i32 {
    produce(mode)! {
        catch _ => { log.* = log.* * 10i32 + 5i32; 55i32 },
    }
}

-- 3. Leading-only catch (no trailing catch) runs before matching arm and returns matching arm result.
fn run_leading_only(mode: i32, log: *i32) -> i32 {
    produce(mode)! {
        catch _ => { log.* = log.* * 10i32 + 1i32; },
        IoErr.Missing => { log.* = log.* * 10i32 + 2i32; 11i32 },
        IoErr.Denied => 12i32,
        ParseErr.Bad => { log.* = log.* * 10i32 + 4i32; 22i32 },
    }
}

-- 4. Explicit exits (`return`, `break`, `continue`) cut the sequence short.
fn run_early_return_in_leading(log: *i32) -> i32 {
    produce(1i32)! {
        catch _ => { log.* = log.* * 10i32 + 1i32; return 61i32; },
        IoErr.Missing => { log.* = log.* * 10i32 + 2i32; },
        catch _ => { log.* = log.* * 10i32 + 3i32; 99i32 },
    }
}

fn run_early_return_in_arm(log: *i32) -> i32 {
    produce(1i32)! {
        catch _ => { log.* = log.* * 10i32 + 1i32; },
        IoErr.Missing => { log.* = log.* * 10i32 + 2i32; return 62i32; },
        catch _ => { log.* = log.* * 10i32 + 3i32; 99i32 },
    }
}

fn run_loop_break_and_continue(log: *i32) -> i32 {
    var tries: i32 = 0i32;
    while :retry true {
        let v = produce(if tries < 2i32 { 1i32 } else { 0i32 })! {
            catch _ => { log.* = log.* * 10i32 + 1i32; },
            IoErr.Missing => {
                log.* = log.* * 10i32 + 2i32;
                tries = tries + 1i32;
                if tries == 1i32 { continue retry; }
                break retry;
            },
            catch _ => { log.* = log.* * 10i32 + 9i32; 0i32 },
        };
        return v;
    }
    tries
}

fn main() -> i32 {
    var l_ok = 0i32;
    let r_ok = run_full(0i32, l_ok.ref);
    if r_ok != 77i32 or l_ok != 0i32 { return 1i32; }

    var l_hit = 0i32;
    let r_hit = run_full(1i32, l_hit.ref);
    if r_hit != 90i32 or l_hit != 123i32 { return 2i32; }

    var l_miss = 0i32;
    let r_miss = run_full(2i32, l_miss.ref);
    if r_miss != 90i32 or l_miss != 13i32 { return 3i32; }

    var l_lone = 0i32;
    let r_lone = run_lone_catch(1i32, l_lone.ref);
    if r_lone != 55i32 or l_lone != 5i32 { return 4i32; }

    var l_lead = 0i32;
    let r_lead = run_leading_only(1i32, l_lead.ref);
    if r_lead != 11i32 or l_lead != 12i32 { return 5i32; }

    var l_ret1 = 0i32;
    let r_ret1 = run_early_return_in_leading(l_ret1.ref);
    if r_ret1 != 61i32 or l_ret1 != 1i32 { return 6i32; }

    var l_ret2 = 0i32;
    let r_ret2 = run_early_return_in_arm(l_ret2.ref);
    if r_ret2 != 62i32 or l_ret2 != 12i32 { return 7i32; }

    var l_loop = 0i32;
    let r_loop = run_loop_break_and_continue(l_loop.ref);
    if r_loop != 2i32 or l_loop != 1212i32 { return 8i32; }

    0i32
}
"#;
    build_and_run_o0_and_o2("p17_s2_catch_runtime", src, 0);
}

#[test]
fn p17_s2_error_modal_affine_double_consume_and_catch_placement() {
    let owned_defs = r#"
struct Owned { log: *i32, }
impl Drop for Owned {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
enum DiagErr { Detail(Owned), Empty, }
fn fail_owned(log: *i32) -> !DiagErr i32 { error DiagErr.Detail(Owned { log: log }) }
fn sink_owned(o: Owned) { let _ = o; }
fn sink_res(r: !DiagErr i32) { let _ = r; }
"#;

    // Rejected 1: leading catch consumes Once error value, then ordinary arm uses payload.
    assert_check_rejects(
        "p17_s2_affine_lead_and_arm",
        &format!(
            r#"{owned_defs}
fn bad(log: *i32) -> i32 {{
    fail_owned(log)! {{
        catch full => {{ sink_res(full); }},
        DiagErr.Detail(o) => {{ sink_owned(o); 1i32 }},
        DiagErr.Empty => 2i32,
    }}
}}
"#
        ),
        &["E7402"],
    );

    // Rejected 2: ordinary arm consumes Once payload, then trailing catch consumes full error value.
    assert_check_rejects(
        "p17_s2_affine_arm_and_trail",
        &format!(
            r#"{owned_defs}
fn bad(log: *i32) -> i32 {{
    fail_owned(log)! {{
        DiagErr.Detail(o) => {{ sink_owned(o); }},
        catch full => {{ sink_res(full); 9i32 }},
    }}
}}
"#
        ),
        &["E7402"],
    );

    // Rejected 3: misplaced catch arm between ordinary arms.
    assert_check_rejects(
        "p17_s2_mid_catch_rejected",
        r#"
enum E { A, B, }
fn f() -> !E i32 { error E.A }
fn bad() -> i32 {
    f()! {
        E.A => 1i32,
        catch _ => 2i32,
        E.B => 3i32,
    }
}
"#,
        &["catch"],
    );

    // Positive: consuming Once payload ONCE in matching arm + wildcard trailing catch drops once!
    let single_consume_src = format!(
        r#"{owned_defs}
fn recover_arm_consumes(log: *i32) -> i32 {{
    fail_owned(log)! {{
        catch _ => {{}},
        DiagErr.Detail(o) => {{ sink_owned(o); }},
        catch _ => 42i32,
    }}
}}
fn recover_trail_consumes(log: *i32) -> i32 {{
    fail_owned(log)! {{
        catch _ => {{}},
        DiagErr.Detail(_) => {{}},
        catch full => {{ sink_res(full); 43i32 }},
    }}
}}
fn main() -> i32 {{
    var drops1 = 0i32;
    let a = recover_arm_consumes(drops1.ref);
    if a != 42i32 or drops1 != 1i32 {{ return 1i32; }}
    var drops2 = 0i32;
    let b = recover_trail_consumes(drops2.ref);
    if b != 43i32 or drops2 != 1i32 {{ return 2i32; }}
    0i32
}}
"#
    );
    build_and_run_o0_and_o2("p17_s2_affine_single_consume", &single_consume_src, 0);
}

#[test]
fn p17_s2_error_modal_algebra_partial_coverage_and_reraise() {
    let src = r#"
enum ErrA { First, Second, }
enum ErrB { Boom, }

pure comptime fn same(a: Type, b: Type) -> bool = a == b;
typealias EmptyErr = ![] i32;
typealias StackedSame = !ErrA !ErrA i32;
typealias SingleA = !ErrA i32;
typealias StackedAB = !ErrA !ErrB i32;
typealias RowAB = ![ErrA, ErrB] i32;
typealias RowBA = ![ErrB, ErrA] i32;

const OK_EMPTY: bool = same(EmptyErr, i32);
const OK_IDEM: bool = same(StackedSame, SingleA);
const OK_UNION: bool = same(StackedAB, RowAB);
const OK_COMM: bool = same(RowAB, RowBA);

fn step(n: i32) -> !ErrA i32 {
    if n == 0i32 { return error ErrA.First; }
    if n == 1i32 { return error ErrA.Second; }
    n
}

-- Partial payload coverage forwards uncovered `ErrA.Second` to enclosing `!ErrA i32`.
fn handle_first_only(n: i32) -> !ErrA i32 {
    step(n)! {
        ErrA.First => 10i32,
    }
}

-- Error arm re-raising the same label `ErrA` keeps `!ErrA` in output row.
fn reraise_same_label(n: i32) -> !ErrA i32 {
    step(n)! {
        ErrA.First => error ErrA.Second,
        ErrA.Second => 20i32,
    }
}

fn main() -> i32 {
    if not (OK_EMPTY and OK_IDEM and OK_UNION and OK_COMM) { return 9i32; }
    let a = handle_first_only(0i32)! { ErrA.Second => 99i32, ErrA.First => 98i32, };
    if a != 10i32 { return 1i32; }
    let b = handle_first_only(1i32)! { ErrA.Second => 30i32, ErrA.First => 98i32, };
    if b != 30i32 { return 2i32; }
    let c = reraise_same_label(0i32)! { ErrA.Second => 40i32, ErrA.First => 98i32, };
    if c != 40i32 { return 3i32; }
    let d = reraise_same_label(1i32)! { ErrA.Second => 99i32, ErrA.First => 98i32, };
    if d != 20i32 { return 4i32; }
    0i32
}
"#;
    build_and_run_o0_and_o2("p17_s2_algebra_partial_reraise", src, 0);

    // Rejected: partial coverage without enclosing error boundary.
    assert_check_rejects(
        "p17_s2_partial_no_boundary",
        r#"
enum ErrA { First, Second, }
fn step() -> !ErrA i32 { error ErrA.Second }
fn bad() -> i32 {
    step()! { ErrA.First => 1i32, }
}
"#,
        &["E2244"],
    );

    // Rejected: error arm re-raising `ErrA` cannot return plain `i32`.
    assert_check_rejects(
        "p17_s2_reraise_cannot_drop_err",
        r#"
enum ErrA { First, Second, }
fn step() -> !ErrA i32 { error ErrA.First }
fn bad() -> i32 {
    step()! {
        ErrA.First => error ErrA.Second,
        ErrA.Second => 2i32,
    }
}
"#,
        &["E2202"],
    );
}

// ── §3 Effect Modal Type (`#ε A`) & §6.1 Mixed Elimination ───────────────────

#[test]
fn p17_s3_effect_layering_vs_single_layer_substitution() {
    // 1. `#[ask<T>, ask<U>] i32` shares one layer after `U = T = i32`.
    let single_layer_ok = r#"
effect ask() -> T where T: Type;
fn single_demand(f: fn() -> #[ask<T>, ask<U>] i32) -> #[ask<T>, ask<U>] i32
where T: Type, U: Type
{
    f()#
}
fn run_same(f: fn() -> #[ask<i32>] i32) -> i32 {
    single_demand<i32, i32>(f)# {
        ask<i32>() => 7i32,
    }
}
fn main() -> i32 {
    let v = run_same(|| ask<i32>()# + ask<i32>()#);
    if v == 14i32 { 0i32 } else { 1i32 }
}
"#;
    build_and_run_o0_and_o2("p17_s3_single_layer_subst", single_layer_ok, 0);

    // 2. `#ask<T> #ask<U> i32` RETAINS two layers even after `U = T = i32`:
    //    - ONE handler is REJECTED (`E2243`);
    //    - TWO nested handlers SUCCEED!
    let stacked_one_handler_bad = r#"
effect ask() -> T where T: Type;
fn stacked_demand(f: fn() -> #ask<T> #ask<U> i32) -> #ask<T> #ask<U> i32
where T: Type, U: Type
{
    f()#
}
fn bad_single_handler(f: fn() -> #ask<i32> #ask<i32> i32) -> i32 {
    stacked_demand<i32, i32>(f)# {
        ask<i32>() => 7i32,
    }
}
"#;
    assert_check_rejects(
        "p17_s3_stacked_needs_two",
        stacked_one_handler_bad,
        &["E2243"],
    );

    let stacked_two_handlers_ok = r#"
effect ask() -> T where T: Type;
fn stacked_demand(f: fn() -> #ask<T> #ask<U> i32) -> #ask<T> #ask<U> i32
where T: Type, U: Type
{
    f()#
}
fn good_two_handlers(f: fn() -> #ask<i32> #ask<i32> i32) -> i32 {
    (stacked_demand<i32, i32>(f)# {
        ask<i32>() => 7i32,
    })# {
        ask<i32>() => 9i32,
    }
}
fn main() -> i32 { 0i32 }
"#;
    assert_check_ok("p17_s3_stacked_two_handlers_ok", stacked_two_handlers_ok);

    // 3. Before substitution (`T`, `U` unconstrained), `#[ask<T>, ask<U>]` and `#ask<T> #ask<U>`
    //    are NOT equal and `#[ask<T>, ask<U>]` does NOT commute with `#[ask<U>, ask<T>]`.
    assert_check_rejects(
        "p17_s3_unsubstituted_layer_distinct",
        r#"
effect ask() -> T where T: Type;
fn bad(f: fn() -> #[ask<T>, ask<U>] i32) -> fn() -> #ask<T> #ask<U> i32
where T: Type, U: Type
{
    f
}
"#,
        &["E2202"],
    );

    // 4. `#[] T == T` and `#a #b T == #[a, b] T` for provably distinct concrete effects.
    build_and_run_o0_and_o2(
        "p17_s3_empty_and_distinct_commute",
        r#"
effect a() -> i32;
effect b() -> i32;
pure comptime fn same(x: Type, y: Type) -> bool = x == y;
typealias EmptyEff = #[] i32;
typealias StackAB = #a #b i32;
typealias ListAB = #[a, b] i32;
typealias ListBA = #[b, a] i32;
typealias StackAA = #a #a i32;
typealias SingleA = #a i32;
const OK: bool = same(EmptyEff, i32) and same(StackAB, ListAB) and same(ListAB, ListBA) and not same(StackAA, SingleA);
fn main() -> i32 { if OK { 0i32 } else { 1i32 } }
"#,
        0,
    );
}

#[test]
fn p17_s3_deep_resumption_forwarding_abandonment_and_s6_1_mixed_elim() {
    // 1. Deep resumption reinstalls inner handler after forwarding through an outer effect,
    //    and abandonment runs local Drop cleanup exactly once without changing user error row.
    let deep_and_abandon = r#"
effect inner(x: i32, catch k: builtin.Continuation) -> i32;
effect outer(x: i32) -> i32;

struct Guard { drops: *i32, }
impl Drop for Guard {
    fn drop(*self) { self.drops.*.* = self.drops.*.* + 1i32; }
}

fn body_deep() -> #[inner, outer] i32 {
    let a = inner(1i32)#;
    let b = outer(10i32)#;
    let c = inner(2i32)#;
    a + b + c
}

fn body_abandon(drops: *i32) -> #inner i32 {
    let _g = Guard { drops: drops };
    let v = inner(5i32)#;
    v + 100i32
}

fn main() -> i32 {
    var inner_hits = 0i32;
    let deep_res = (body_deep()# {
        inner(x, k) => {
            inner_hits = inner_hits + 1i32;
            resume (x * 10i32);
        },
    })# {
        outer(y) => y + 5i32,
    };
    -- First inner(1) -> 10, outer(10) -> 15, second inner(2) still hits inner -> 20; total = 45.
    if deep_res != 45i32 or inner_hits != 2i32 { return 1i32; }

    var drops = 0i32;
    let abandoned = body_abandon(drops.ref)# {
        inner(_, _k) => 99i32,
    };
    if abandoned != 99i32 or drops != 1i32 { return 2i32; }
    0i32
}
"#;
    build_and_run_o0_and_o2("p17_s3_deep_and_abandon", deep_and_abandon, 0);

    // 2. Reject second use of one captured resumption `k` (Once linearity).
    assert_check_rejects(
        "p17_s3_double_resume_rejected",
        r#"
effect pause(catch k: builtin.Continuation) -> i32;
fn body() -> #pause i32 { pause()# }
fn bad() -> i32 {
    body()# {
        pause(k) => {
            var inp = 1i32;
            var out = 0i32;
            let _ = unsafe { k.resume_raw(builtin.mem.ptr_addr(inp.ref), builtin.mem.ptr_addr(out.ref)) };
            let _ = unsafe { k.resume_raw(builtin.mem.ptr_addr(inp.ref), builtin.mem.ptr_addr(out.ref)) };
            out
        },
    }
}
"#,
        &["E7402"],
    );

    // 3. §6.1 mixed elimination: direct arm for `Y = i32` CANNOT return `!MyErr i32` as `Y`...
    assert_check_rejects(
        "p17_s6_1_direct_arm_cannot_return_body_err",
        r#"
enum MyErr { Bad, }
effect ask() -> i32;
fn work() -> #ask !MyErr i32 {
    let x = ask()#;
    x + 1i32
}
fn bad() -> !MyErr i32 {
    work()# {
        ask() => error MyErr.Bad,
    }
}
"#,
        &["E2202"],
    );

    // ...whereas direct arm for `Y = !MyErr i32` CAN return failure to the request site!
    let err_y_ok = r#"
enum MyErr { Bad, }
effect ask_fallible() -> !MyErr i32;
fn work() -> #ask_fallible !MyErr i32 {
    let x = ask_fallible()#! ;
    x + 1i32
}
fn main() -> i32 {
    let a = (work()# {
        ask_fallible() => 41i32,
    })! { MyErr.Bad => 0i32, };
    let b = (work()# {
        ask_fallible() => error MyErr.Bad,
    })! { MyErr.Bad => 7i32, };
    if a == 42i32 and b == 7i32 { 0i32 } else { 1i32 }
}
"#;
    build_and_run_o0_and_o2("p17_s6_1_direct_arm_with_err_y", err_y_ok, 0);
}

// ── §4 Closure Modal Type (`%c A`) ───────────────────────────────────────────

#[test]
fn p17_s4_closure_modal_alpha_pinned_delivery_move_and_cleanup() {
    // 1. `%{} A ≡ A`, α-renaming preserves equality, binding order is preserved,
    //    and reverse-order cleanup of captured `Drop` fields runs on exit.
    let ok_src = r#"
pure comptime fn same(a: Type, b: Type) -> bool = a == b;
typealias EmptyClos = %{} fn(i32) -> i32;
typealias PlainFn = fn(i32) -> i32;
typealias EnvAB = %{a: i32, b: bool} fn() -> i32;
typealias EnvXY = %{x: i32, y: bool} fn() -> i32;
typealias EnvBA = %{b: bool, a: i32} fn() -> i32;

const OK_CLOS_EQ: bool = same(EmptyClos, PlainFn) and same(EnvAB, EnvXY) and not same(EnvAB, EnvBA);

struct Token where quote key: lift *u32 { n: u32, }

struct DropTag { id: i32, log: *i32, }
impl Drop for DropTag {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + self.id.*; }
}

fn check_alpha_pinned() -> i32 {
    var k1 = 1u32;
    let t = Token<k1.ref> { n: 17u32 };
    let f: %{a: Token<k1.ref>} fn() -> u32 = || t.n;
    let g: %{renamed: Token<k1.ref>} fn() -> u32 = f;
    if g() == 17u32 { 0i32 } else { 1i32 }
}

fn check_reverse_cleanup(log: *i32) {
    let first = DropTag { id: 1i32, log: log };
    let second = DropTag { id: 2i32, log: log };
    let cb = || first.id + second.id;
    let _ = cb();
}

fn main() -> i32 {
    if not OK_CLOS_EQ { return 9i32; }
    if check_alpha_pinned() != 0i32 { return 1i32; }
    var log = 0i32;
    check_reverse_cleanup(log.ref);
    -- `first` captured first, `second` captured second -> reverse cleanup drops 2 then 1.
    if log != 21i32 { return 2i32; }
    0i32
}
"#;
    build_and_run_o0_and_o2("p17_s4_alpha_and_cleanup", ok_src, 0);

    // 2. Swapping a pinned external identity with another object of the same type FAILS!
    assert_check_rejects(
        "p17_s4_pinned_swap_rejected",
        r#"
struct Token where quote key: lift *u32 { n: u32, }
fn bad() -> u32 {
    var left = 1u32;
    var right = 2u32;
    let tok = Token<right.ref> { n: 7u32 };
    let f: %{t: Token<left.ref>} fn() -> u32 = || tok.n;
    f()
}
"#,
        &["E2202"],
    );

    // 3. Losing acquisition path (passing capturing closure to plain `fn` / missing quote binding).
    assert_check_rejects(
        "p17_s4_nonempty_env_to_plain_fn",
        r#"
fn call_plain(f: fn() -> i32) -> i32 { f() }
fn bad(x: i32) -> i32 {
    call_plain(|| x)
}
"#,
        &["E2260"],
    );

    assert_check_rejects(
        "p17_s4_missing_quote_acquisition",
        r#"
struct Arena { tag: u32, }
fn alloc_id() -> u32 where quote arena: lift *Arena { arena.*.tag }
fn bad() -> u32 {
    alloc_id()
}
"#,
        &["quote"],
    );

    // 4. Reusing a moved captured Once field fails resource verification (`E7401`).
    assert_check_rejects(
        "p17_s4_reuse_moved_capture_rejected",
        r#"
struct Owned { v: i32, }
fn consume(o: Owned) -> i32 { o.v }
fn bad() -> i32 {
    let o = Owned { v: 7i32 };
    let f = || consume(o);
    let a = f();
    let b = f();
    a + b
}
"#,
        &["E7402"],
    );
}

// ── §5 Reachability Modal Type (`&r A`) & §6 Pairwise Interactions ───────────

#[test]
fn p17_s5_reachability_chained_ascell_move_vs_dealloc_and_error_scope() {
    // 1. `&r &s A` == `&(r, s) A`, single shallowest `AsCell` on `str`,
    //    moving heap-buffer owner keeps view of surviving buffer usable!
    let ok_src = r#"
use std.prelude.*;

pub fn pick_chained(cond: bool, a: str, b: str) -> &a &b str {
    if cond { a } else { b }
}

pub fn pick_grouped(cond: bool, a: str, b: str) -> &(a, b) str {
    if cond { a } else { b }
}

enum CodeErr { Empty, }
enum StrErr { Bad(str), }

pub fn ok_success_only(ok: bool, s: str) -> !CodeErr &s str {
    if ok { s } else { error CodeErr.Empty }
}

pub fn ok_whole_outcome(s: str) -> &s !StrErr str {
    error StrErr.Bad(s)
}

pub fn ok_mixed_scope(ok: bool, a: str, b: str) -> &b !StrErr &a str {
    if ok { a } else { error StrErr.Bad(b) }
}

fn main() -> i32 {
    let x = pick_chained(true, "alpha", "beta");
    let y = pick_grouped(false, "alpha", "beta");
    if x.len() != 5usize or y.len() != 4usize { return 1i32; }

    var v = Vec<i32>.new();
    v.push(11i32);
    v.push(31i32);
    let p: *i32 = unsafe { v.as_ptr() };
    let sl = v.as_slice();
    -- Moving `v` transfers ownership while keeping the heap buffer alive.
    let moved_v = v;
    let first = p.*;
    if first != 11i32 or sl.len() != 2usize or moved_v.len() != 2usize { return 2i32; }
    0i32
}
"#;
    build_and_run_o0_and_o2("p17_s5_reachability_positive", ok_src, 0);

    // 2. Rejected: `!StrErr &s str` scopes `&s` ONLY over success, NOT over error payload!
    assert_check_rejects(
        "p17_s5_err_payload_not_covered_by_success_reach",
        r#"
enum StrErr { Bad(str), }
pub fn bad(s: str) -> !StrErr &s str {
    error StrErr.Bad(s)
}
"#,
        &["E7304"],
    );

    // 3. Rejected: `&b !StrErr &a str` cannot return `a` in error payload!
    assert_check_rejects(
        "p17_s5_mixed_scope_err_payload_rejected",
        r#"
enum StrErr { Bad(str), }
pub fn bad(ok: bool, a: str, b: str) -> &b !StrErr &a str {
    if ok { a } else { error StrErr.Bad(a) }
}
"#,
        &["E7304"],
    );

    // 4. Rejected: use after deallocation / reallocation (`Vec.push`).
    assert_check_rejects(
        "p17_s5_use_after_realloc_rejected",
        r#"
use std.prelude.*;
fn bad() -> i32 {
    var v = Vec<i32>.new();
    v.push(1i32);
    let p: *i32 = unsafe { v.as_ptr() };
    v.push(2i32);
    p.*
}
"#,
        &["E7302"],
    );

    // 5. Rejected: moving `v` to `moved_v` and then reallocating `moved_v` invalidates `p` (`E7302`)!
    assert_check_rejects(
        "p17_s5_use_after_moved_owner_realloc_rejected",
        r#"
use std.prelude.*;
fn bad() -> i32 {
    var v = Vec<i32>.new();
    v.push(11i32);
    let p: *i32 = unsafe { v.as_ptr() };
    var moved_v = v;
    moved_v.push(22i32);
    p.*
}
"#,
        &["E7302"],
    );

    // 6. Rejected: moving `v` into an inner block where `moved_v` is dropped invalidates `p` (`E7302`)!
    assert_check_rejects(
        "p17_s5_use_after_moved_owner_drop_rejected",
        r#"
use std.prelude.*;
fn bad() -> i32 {
    var v = Vec<i32>.new();
    v.push(11i32);
    let p: *i32 = unsafe { v.as_ptr() };
    do {
        let _moved_v = v;
    };
    p.*
}
"#,
        &["E7302"],
    );

    // 7. Rejected: returning view after local owner cleanup destroys its local owner.
    assert_check_rejects(
        "p17_s5_return_view_after_local_cleanup",
        r#"
use std.prelude.*;
fn bad() -> *i32 {
    var v = Vec<i32>.new();
    v.push(9i32);
    unsafe { v.as_ptr() }
}
"#,
        &["E7306"],
    );
}

#[test]
fn p17_s6_pairwise_interactions() {
    // 1. `!` & `%`: failure path of `%c fn() -> !Err i32` still cleans up captured resources.
    let err_and_closure = r#"
enum FailErr { Boom, }
struct Guard { drops: *i32, }
impl Drop for Guard {
    fn drop(*self) { self.drops.*.* = self.drops.*.* + 1i32; }
}
fn run_cb(cb: %c fn() -> !FailErr i32) -> i32 where c: Type.vars.Closure {
    cb()! { FailErr.Boom => 13i32, }
}
fn main() -> i32 {
    var drops = 0i32;
    let res = do {
        let g = Guard { drops: drops.ref };
        let cb = || -> !FailErr i32 {
            let _ = g.drops;
            error FailErr.Boom
        };
        run_cb(cb)
    };
    if res != 13i32 or drops != 1i32 { return 1i32; }
    0i32
}
"#;
    build_and_run_o0_and_o2("p17_s6_err_and_closure", err_and_closure, 0);

    // 2. `#` & `%`: same-label inner handler CANNOT intercept callback's outer route!
    let eff_and_closure = r#"
effect ask() -> i32;

fn with_inner_ask(cb: %c fn() -> #ask i32) -> #ask i32
where c: Type.vars.Closure
{
    let inner_val = (ask()#)# { ask() => 100i32, };
    inner_val + cb()#
}

fn main() -> i32 {
    let base = 5i32;
    let total = with_inner_ask(|| ask()# + base)# {
        ask() => 7i32,
    };
    -- inner_val = 100, callback's `ask()#` hits outer handler (7) + base (5) = 12; total = 112.
    if total == 112i32 { 0i32 } else { 1i32 }
}
"#;
    build_and_run_o0_and_o2("p17_s6_eff_and_closure_lexical_route", eff_and_closure, 0);

    // 3. `#` & `&`: unused resumption cannot escape past enclosing handler / stack pool lifetime!
    assert_check_rejects(
        "p17_s6_unused_resumption_escape_rejected",
        r#"
effect pause(catch k: builtin.Continuation) -> i32;
effect outer() -> i32;
fn bad() -> ?builtin.Continuation {
    var saved: ?builtin.Continuation = null;
    let _ = (do {
        let _ = pause()#;
        outer()#
    }# {
        pause(k) => {
            saved = k;
            0i32
        },
    })# {
        outer() => 1i32,
    };
    saved
}
"#,
        &["E7306", "E7302"],
    );

    // 4. `!` & `&`: forwarding an error containing a view preserves its own dependencies!
    assert_check_rejects(
        "p17_s6_forwarded_error_view_uaf_rejected",
        r#"
struct Cell { v: i32, }
impl Drop for Cell { fn drop(*self) { self.v.* = 0i32; } }
enum ViewErr { Bad(*Cell), }
pub fn make_err(p: *Cell) -> &p !ViewErr i32 { error ViewErr.Bad(p) }
pub fn forward_err(p: *Cell) -> &p !ViewErr i32 { make_err(p)! }
fn bad() -> i32 {
    var init = Cell { v: 1i32 };
    var leaked: *Cell = init.ref;
    do {
        let local = Cell { v: 9i32 };
        let _ = forward_err(local.ref)! {
            ViewErr.Bad(q) => { leaked = q; 0i32 },
        };
    };
    leaked.*.v
}
"#,
        &["E7302"],
    );

    // 5. `%` & `&`: closure capturing pointer retains dependency on target!
    assert_check_rejects(
        "p17_s6_closure_pointer_uaf_rejected",
        r#"
struct Cell { v: i32, }
impl Drop for Cell { fn drop(*self) { self.v.* = 0i32; } }
fn run(f: %c fn() -> i32) -> i32 where c: Type.vars.Closure { f() }
fn bad() -> i32 {
    let f = do {
        let local = Cell { v: 42i32 };
        let p = local.ref;
        || p.*.v
    };
    run(f)
}
"#,
        &["E7302"],
    );
}

// ── §7 Complete Derivation ───────────────────────────────────────────────────

#[test]
fn p17_s7_complete_derivation_positive_negative_and_rejections() {
    // Exact Section 7 callback: `%{enabled: bool} fn(s: str) -> #check !ReadErr &s str`
    // Record requests, reads, and cleanup on both positive and negative paths,
    // plus error arm re-raising `ReadErr` keeping `!ReadErr` in output row.
    let src = r#"
use std.prelude.*;

effect check() -> bool;
enum ReadErr { Denied, }

fn run_single_path(
    f: %{enabled: bool} fn(s: str) -> #check !ReadErr &s str,
    s: str,
    answer: bool,
    req_count: *i32,
    read_count: *i32,
    err_count: *i32,
) -> i32 {
    let handled: !ReadErr &s str = f(s)# {
        check() => {
            req_count.* = req_count.* + 1i32;
            answer
        },
    };
    handled match {
        view! => {
            read_count.* = read_count.* + 1i32;
            view.len().as(i32)
        },
        error ReadErr.Denied => {
            err_count.* = err_count.* + 1i32;
            -1i32
        },
    }
}

fn reraise_path(
    f: %{enabled: bool} fn(s: str) -> #check !ReadErr &s str,
    s: str,
) -> !ReadErr i32 {
    let handled = f(s)# { check() => false, };
    let v = handled! {
        ReadErr.Denied => return error ReadErr.Denied,
    };
    v.len().as(i32)
}

fn make_cb(enabled: bool) -> %{enabled: bool} fn(s: str) -> #check !ReadErr &s str {
    |s: str| {
        let allowed = check()#;
        if enabled and allowed {
            s
        } else {
            error ReadErr.Denied
        }
    }
}

fn main() -> i32 {
    var buf = String.new();
    buf.push_str("flurry");

    -- Positive path: check -> true, exactly 1 request, 1 read, 0 errors, returns 6.
    var req_pos = 0i32;
    var read_pos = 0i32;
    var err_pos = 0i32;
    let pos = run_single_path(make_cb(true), buf.as_str(), true, req_pos.ref, read_pos.ref, err_pos.ref);
    if pos != 6i32 or req_pos != 1i32 or read_pos != 1i32 or err_pos != 0i32 { return 1i32; }

    -- Negative path: check -> false, exactly 1 request, 0 reads, 1 error arm hit, returns -1.
    var req_neg = 0i32;
    var read_neg = 0i32;
    var err_neg = 0i32;
    let neg = run_single_path(make_cb(true), buf.as_str(), false, req_neg.ref, read_neg.ref, err_neg.ref);
    if neg != -1i32 or req_neg != 1i32 or read_neg != 0i32 or err_neg != 1i32 { return 2i32; }

    -- Re-raising ReadErr keeps `!ReadErr` in output row.
    let re = reraise_path(make_cb(true), buf.as_str())! { ReadErr.Denied => 77i32, };
    if re != 77i32 { return 3i32; }

    0i32
}
"#;
    build_and_run_o0_and_o2("p17_s7_complete_derivation", src, 0);

    // Rejection 0: callback parameter that OMITS `&s` must still reject borrowing callback (`E7304`)!
    assert_check_rejects(
        "p17_s7_unannotated_callback_param_rejected",
        r#"
effect check() -> bool;
enum ReadErr { Denied, }
fn run_unannotated(f: %{enabled: bool} fn(s: str) -> #check !ReadErr str, s: str) -> i32 {
    let _ = (f(s)# { check() => true, })! { ReadErr.Denied => "", };
    0i32
}
fn bad(s: str) -> i32 {
    let enabled = true;
    run_unannotated(|input: str| {
        let allowed = check()#;
        if enabled and allowed { input } else { error ReadErr.Denied }
    }, s)
}
"#,
        &["E7304"],
    );

    // Rejection 1: buffer freed after success but before the read -> E7302!
    assert_check_rejects(
        "p17_s7_buffer_freed_before_read",
        r#"
use std.prelude.*;
effect check() -> bool;
enum ReadErr { Denied, }

fn bad() -> usize {
    let enabled = true;
    let cb: %{enabled: bool} fn(s: str) -> #check !ReadErr &s str = |s: str| {
        let allowed = check()#;
        if enabled and allowed { s } else { error ReadErr.Denied }
    };
    let leaked: str = do {
        var buf = String.new();
        buf.push_str("temp");
        (cb(buf.as_str())# { check() => true, })! {
            ReadErr.Denied => "",
        }
    };
    leaked.len()
}
"#,
        &["E7302"],
    );

    // Rejection 2: closure environment moved/unavailable before the call -> E7402!
    assert_check_rejects(
        "p17_s7_env_unavailable_before_call",
        r#"
struct Flag { enabled: bool, }
effect check() -> bool;
enum ReadErr { Denied, }

fn consume_cb(f: %{flag: Flag} fn(s: str) -> #check !ReadErr &s str) { let _ = f; }

fn bad(s: str) -> i32 {
    let flag = Flag { enabled: true };
    let cb: %{flag: Flag} fn(s: str) -> #check !ReadErr &s str = |input: str| {
        let allowed = check()#;
        if flag.enabled and allowed { input } else { error ReadErr.Denied }
    };
    consume_cb(cb);
    let _ = (cb(s)# { check() => true, })! { ReadErr.Denied => s, };
    0i32
}
"#,
        &["E7402"],
    );
}

#[test]
fn p17_audit_soundness_boundaries() {
    // 1. User `moved_x match { _ => ... }` on a moved affine local MUST be rejected (`E7402`).
    assert_check_rejects(
        "p17_audit_moved_affine_wild_match_rejected",
        r#"
struct Res { v: i32, }
fn take(r: Res) -> i32 { r.v }
fn bad() -> i32 {
    let r = Res { v: 1i32 };
    let a = take(r);
    let b = r match {
        _ => 2i32,
    };
    a + b
}
"#,
        &["E7402"],
    );

    // 2. Omitting a required generic `quote ctx: lift *T` (no default value) MUST reject with `E2267`.
    assert_check_rejects(
        "p17_audit_missing_generic_required_quote_rejected",
        r#"
struct Boxed { n: u32, }
fn read_ctx() -> u32 where T: Type, quote ctx: lift *T { 1u32 }
fn bad() -> u32 {
    read_ctx<Boxed>()
}
"#,
        &["E2267"],
    );

    // 3. Forwarding a call returning `&s !ViewErr str` into `!ViewErr &s str` MUST be rejected (`E7304`),
    //    both via `!` propagation and via direct tail return, while recovering the error or forwarding
    //    a success-only callee is accepted.
    assert_check_rejects(
        "p17_audit_forwarded_call_prop_err_payload_rejected",
        r#"
enum ViewErr { Bad(str), }
pub fn make_err(s: str) -> &s !ViewErr str { error ViewErr.Bad(s) }
pub fn bad(s: str) -> !ViewErr &s str {
    let v = make_err(s)!;
    v
}
"#,
        &["E7304"],
    );

    assert_check_rejects(
        "p17_audit_forwarded_call_direct_err_payload_rejected",
        r#"
enum ViewErr { Bad(str), }
pub fn make_err(s: str) -> &s !ViewErr str { error ViewErr.Bad(s) }
pub fn bad(s: str) -> !ViewErr &s str {
    make_err(s)
}
"#,
        &["E7304"],
    );

    let ok_src = r#"
enum ViewErr { Bad(str), }
enum CodeErr { Failed, }
pub fn make_err(s: str) -> &s !ViewErr str { error ViewErr.Bad(s) }
pub fn ok_only(ok: bool, s: str) -> !ViewErr &s str {
    if ok { s } else { error ViewErr.Bad("static") }
}
pub fn forward_ok_only(ok: bool, s: str) -> !ViewErr &s str {
    ok_only(ok, s)
}
pub fn recover_err(s: str) -> !CodeErr &s str {
    let v = make_err(s)! {
        ViewErr.Bad(_) => return error CodeErr.Failed,
    };
    v
}
fn main() -> i32 {
    let a = forward_ok_only(true, "hi")! { ViewErr.Bad(_) => "", };
    let b = recover_err("yo")! { CodeErr.Failed => "ok", };
    if a.len() == 2usize and b.len() == 2usize { 0i32 } else { 1i32 }
}
"#;
    build_and_run_o0_and_o2("p17_audit_forwarded_err_positive", ok_src, 0);
}
