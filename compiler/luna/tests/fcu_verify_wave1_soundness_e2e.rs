//! End-to-end verification soundness regression tests (Wave 1):
//! - Issue 0268: `collect_copy_rigids_from_precondition` `Or`/`And` lattice soundness (`E7402`)
//! - Issue 0280: One-shot closure classification tracks diverging-branch capture moves (`E7401`, no double-drop)
//! - Issue 0281: One-shot closure early `return` enforces `Linear` (`E7409`) and drops unmoved captures
//! - Issue 0299 (`fcu_verify` side): `EffectHandle` wildcard handler arms reject `Linear` discard (`E7409`)

mod common;

use common::TempDir;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fcu_iir::OptimizationLevel;
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fresh_temp_dir(label: &str) -> TempDir {
    TempDir::new(label)
}

fn check_case(dir: &PathBuf, name: &str, src: &str) -> (usize, String) {
    let sysroot = repo_root().join("library");
    let cache_dir = common::shared_cache_dir();
    let path = dir.join(format!("{name}.fl"));
    fs::write(&path, src).unwrap();
    let rep = check_path_fcu(&path, &sysroot, cache_dir, 2).unwrap();
    (rep.error_count, rep.diagnostics.join("\n"))
}

fn build_and_run_case(dir: &PathBuf, name: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let sysroot = repo_root().join("library");
    let cache_dir = common::shared_cache_dir();
    let path = dir.join(format!("{name}.fl"));
    let bin = dir.join(format!("{name}_{opt_level:?}_bin"));
    fs::write(&path, src).unwrap();
    let opts = FcuBuildOptions {
        jobs: 2,
        opt_level,
        ..Default::default()
    };
    build_path_fcu(&path, &sysroot, cache_dir, &bin, opts)
        .unwrap_or_else(|e| panic!("expected `{name}` ({opt_level:?}) to build cleanly, got: {e}"));
    let out = Command::new(&bin).output().unwrap();
    out.status.code().unwrap_or(-1)
}

#[test]
fn issue_0268_precondition_or_and_does_not_forge_copy() {
    let dir = fresh_temp_dir("issue-0268");

    // Negative: `(T == i32 and true) or true` does NOT prove `T :- Copy`.
    let bad_or_true = r#"
fn dup_any(x: T) -> Tuple<T, T>
where
    T,
    requires (T == i32 and true) or true,
{
    return (x, x);
}

fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_or_true", bad_or_true);
    assert!(
        errs > 0 && (diags.contains("E7401") || diags.contains("E7402")),
        "Issue 0268: `(T == i32 and true) or true` must reject moving `x` twice, got errs={errs}:\n{diags}"
    );

    // Negative: `(T == i32 and U == i32) or (U == u32)` does NOT prove `T :- Copy`.
    let bad_disj_mismatch = r#"
fn dup_first(x: T, _y: U) -> Tuple<T, T>
where
    T,
    U,
    requires (T == i32 and U == i32) or (U == u32),
{
    return (x, x);
}

fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_disj_mismatch", bad_disj_mismatch);
    assert!(
        errs > 0 && (diags.contains("E7401") || diags.contains("E7402")),
        "Issue 0268: disjoint precondition must not prove `T` Copy, got errs={errs}:\n{diags}"
    );

    // Positive: `(T == i32 and U == i32) or (T == u32 and true)` DOES prove `T :- Copy` (intersection).
    let good_intersection = r#"
fn dup_proven(x: T, _y: U) -> Tuple<T, T>
where
    T,
    U,
    requires (T == i32 and U == i32) or (T == u32 and true),
{
    return (x, x);
}

fn main() -> i32 {
    let (a, b) = dup_proven(21, 0);
    a + b
}
"#;
    let (errs, diags) = check_case(&dir, "good_intersection", good_intersection);
    assert_eq!(
        errs, 0,
        "Issue 0268: intersection-proven `T` must remain accepted, got:\n{diags}"
    );
}

#[test]
fn issue_0280_closure_diverging_branch_move_marks_oneshot() {
    let dir = fresh_temp_dir("issue-0280");

    // Negative: calling closure twice when a diverging `return` branch moves capture `t` must fail E7401.
    let bad_multi_call = r#"
struct Track {
    log: *i32,
}
impl Drop for Track {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + 10i32;
    }
}

fn consume_track(t: Track) {
    let _ = t;
}

fn test_triple_drop() -> i32 {
    var log: i32 = 0i32;
    do {
        let t = Track { log: log.ref };
        let f = |cond: bool| -> i32 {
            if cond {
                consume_track(t);
                return 1i32;
            }
            2i32
        };
        let _ = f(true);
        let _ = f(true);
    };
    return log;
}

fn main() -> i32 { test_triple_drop() }
"#;
    let (errs, diags) = check_case(&dir, "bad_multi_call", bad_multi_call);
    assert!(
        errs > 0 && (diags.contains("E7401") || diags.contains("E7402")),
        "Issue 0280: closure moving capture in diverging branch must be one-shot, got errs={errs}:\n{diags}"
    );

    // Positive runtime check: calling once on the diverging branch drops `t` exactly once (`log == 10`),
    // and calling once on the fallthrough branch also drops `t` exactly once (`log == 10`).
    let good_single_call = r#"
struct Track {
    log: *i32,
}
impl Drop for Track {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + 10i32;
    }
}

fn consume_track(t: Track) {
    let _ = t;
}

^attrs.compilation.inline_never
fn run_once(flag: bool) -> i32 {
    var log: i32 = 0i32;
    do {
        let t = Track { log: log.ref };
        let f = |cond: bool| -> i32 {
            if cond {
                consume_track(t);
                return 1i32;
            }
            2i32
        };
        let _ = f(flag);
    };
    return log;
}

fn main() -> i32 {
    run_once(true) + run_once(false)
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "good_single_call", good_single_call, OptimizationLevel::O0),
        20,
        "Issue 0280: single-call diverging and fallthrough paths must each drop `Track` once (10+10=20)"
    );
}

#[test]
fn issue_0281_oneshot_closure_early_return_checks_linear_and_drops_captures() {
    let dir = fresh_temp_dir("issue-0281");

    // Negative: early `return` abandoning a captured `Linear` value must fail `E7409`.
    let bad_linear_early_return = r#"
struct MustUse {
    tag: i32,
}
impl Linear for MustUse {}

fn finish_linear(m: MustUse) -> i32 {
    let MustUse { tag } = m;
    return tag;
}

fn leak_linear_in_closure(cond: bool) -> i32 {
    let m = MustUse { tag: 7i32 };
    let f = || -> i32 {
        if cond {
            return 22i32;
        }
        finish_linear(m)
    };
    return f();
}

fn main() -> i32 { leak_linear_in_closure(true) }
"#;
    let (errs, diags) = check_case(&dir, "bad_linear_early_return", bad_linear_early_return);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "Issue 0281: early return abandoning captured Linear must emit E7409, got errs={errs}:\n{diags}"
    );

    // Positive runtime check: early `return` inside one-shot closure drops unmoved captures `t1` and `t2`.
    let good_drop_early_return = r#"
struct Track {
    log: *i32,
}
impl Drop for Track {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + 10i32;
    }
}

fn consume_track(t: Track) {
    let _ = t;
}

^attrs.compilation.inline_never
fn early_return_drops_captures(cond: bool) -> i32 {
    var log: i32 = 0i32;
    do {
        let t1 = Track { log: log.ref };
        let t2 = Track { log: log.ref };
        let f = || -> i32 {
            if cond {
                return 20i32;
            }
            consume_track(t1);
            consume_track(t2);
            1i32
        };
        let _ = f();
    };
    return log + 20i32;
}

fn main() -> i32 {
    early_return_drops_captures(true)
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "good_drop_early_return", good_drop_early_return, OptimizationLevel::O0),
        40,
        "Issue 0281: early return in one-shot closure must drop both t1 and t2 (log=20, ret=40)"
    );
}

#[test]
fn issue_0299_effect_handler_wildcard_rejects_linear_discard() {
    let dir = fresh_temp_dir("issue-0299");

    // Negative: `send_lin(_) => {}` discarding a `Linear` effect argument must emit `E7409`.
    let bad_wild_linear = r#"
struct MustUse {
    id: i32,
}
impl Linear for MustUse {}

inline effect send_lin(tok: MustUse);

inline fn produce_lin() -> #send_lin void {
    send_lin(MustUse { id: 7 })#;
}

fn main() -> i32 {
    produce_lin() # {
        send_lin(_) => {},
    };
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_wild_linear", bad_wild_linear);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "Issue 0299: wildcard handler arm discarding Linear effect arg must emit E7409, got errs={errs}:\n{diags}"
    );

    // Positive: binding and consuming the `Linear` effect argument must pass.
    let good_bound_linear = r#"
struct MustUse {
    id: i32,
}
impl Linear for MustUse {}

inline effect send_lin(tok: MustUse);

inline fn produce_lin() -> #send_lin void {
    send_lin(MustUse { id: 7 })#;
}

fn main() -> i32 {
    var out: i32 = 0;
    produce_lin() # {
        send_lin(tok) => {
            let MustUse { id } = tok;
            out = id;
        },
    };
    out
}
"#;
    let (errs, diags) = check_case(&dir, "good_bound_linear", good_bound_linear);
    assert_eq!(
        errs, 0,
        "Issue 0299: consuming Linear effect arg in handler arm must pass, got:\n{diags}"
    );
}

#[test]
fn issue_0276_scan_expr_locals_visits_pattern_exprs() {
    let dir = fresh_temp_dir("issue-0276");

    // 1. AddressOf hidden in `PatView::Then` must populate `address_taken`, so `WritePtr` havocs `x`.
    let writeptr_verified = r#"
verified fn test1_writeptr_hidden_addr() -> i32 {
    var x: i64 = 1i64;
    var dummy: i64 = 0i64;
    var p: *i64 = dummy.ref;
    let _ = 1u64 match {
        _ and do { p = x.ref; true } is _ => 0i32,
    };
    p.* = 99i64;
    asserts x == 1i64;
    0
}
fn main() -> i32 { test1_writeptr_hidden_addr() }
"#;
    let (errs, diags) = check_case(&dir, "writeptr_verified", writeptr_verified);
    assert!(
        errs > 0 && diags.contains("E7504"),
        "Issue 0276: hidden AddressOf in PatView::Then must prevent proving stale `x == 1`, got errs={errs}:\n{diags}"
    );

    // 2. Mutation hidden in `PatView::Then` inside a loop must populate `loop_modified`.
    let loop_verified = r#"
verified fn test2_loop_hidden_mutation() -> i32 {
    var x: i64 = 1i64;
    var i: i64 = 0i64;
    while i < 2i64 {
        if i == 1i64 {
            asserts x == 1i64;
        }
        let _ = 1u64 match {
            _ and do { x = 99i64; true } is _ => 0i32,
        };
        i = i + 1i64;
    }
    0
}
fn main() -> i32 { test2_loop_hidden_mutation() }
"#;
    let (errs, diags) = check_case(&dir, "loop_verified", loop_verified);
    assert!(
        errs > 0 && diags.contains("E7504"),
        "Issue 0276: hidden mutation in loop PatView::Then must prevent proving loop-invariant `x == 1`, got errs={errs}:\n{diags}"
    );

    // 3. Mutation hidden in `EffectHandle` arm `PatView::Then` must populate `handler_mod_set`.
    let handler_verified = r#"
effect ping(v: u64) -> void;

verified fn test3_handler_pattern_mutation() -> i32 {
    var x: i64 = 1i64;
    do {
        ping(1u64);
        asserts x == 1i64;
        0
    }# {
        ping(_ and do { x = 99i64; true } is _) => {
            resume(());
        },
        ping(_) => {
            resume(());
        },
    }
}
fn main() -> i32 { test3_handler_pattern_mutation() }
"#;
    let (errs, diags) = check_case(&dir, "handler_verified", handler_verified);
    assert!(
        errs > 0 && diags.contains("E7504"),
        "Issue 0276: hidden mutation in handler PatView::Then must prevent proving stale `x == 1`, got errs={errs}:\n{diags}"
    );
}

#[test]
fn issue_0298_call_preconditions_and_decreases_use_arg_snapshots() {
    let dir = fresh_temp_dir("issue-0298");

    // Negative A: self-recursive `decreases n` must reject passing `m == n` before arg 1 sets `m = n - 1`.
    let bad_inf_rec = r#"
^attrs.purity.p5
verified fn loop_forever(n: i32, dummy: i32) -> i32
where
    requires n >= 0,
    decreases n,
{
    if n == 0 {
        return 0;
    }
    var m: i32 = n;
    loop_forever(m, if true { m = n - 1; 0 } else { 0 })
}
fn main() -> i32 { loop_forever(5, 0) }
"#;
    let (errs, diags) = check_case(&dir, "bad_inf_rec", bad_inf_rec);
    assert!(
        errs > 0 && (diags.contains("E7501") || diags.contains("E7504")),
        "Issue 0298: infinite recursion disguised by later-arg mutation must fail, got errs={errs}:\n{diags}"
    );

    // Negative B: callee `requires a > 0` must reject passing `x == 0` before arg 1 sets `x = 1`.
    let bad_div0 = r#"
^attrs.purity.p5
verified fn div_pos(a: i32, dummy: i32) -> i32
where
    requires a > 0,
{
    100 / a
}

^attrs.purity.p5
verified fn verified_div_by_zero() -> i32 {
    var x: i32 = 0;
    div_pos(x, if true { x = 1; 0 } else { 0 })
}
fn main() -> i32 { verified_div_by_zero() }
"#;
    let (errs, diags) = check_case(&dir, "bad_div0", bad_div0);
    assert!(
        errs > 0 && diags.contains("E7504"),
        "Issue 0298: callee precondition violated by arg 0 before arg 1 mutates x must fail E7504, got errs={errs}:\n{diags}"
    );

    // Positive: valid `decreases n` and valid `requires a > 0` remain accepted.
    let good_verified = r#"
^attrs.purity.p5
verified fn div_pos(a: i32, dummy: i32) -> i32
where
    requires a > 0,
{
    100 / a
}

^attrs.purity.p5
verified fn count_down(n: i32, acc: i32) -> i32
where
    requires n >= 0,
    decreases n,
{
    if n == 0 {
        return acc;
    }
    count_down(n - 1, acc)
}

fn main() -> i32 {
    div_pos(2, 0) + count_down(3, 0)
}
"#;
    let (errs, diags) = check_case(&dir, "good_verified", good_verified);
    assert_eq!(
        errs, 0,
        "Issue 0298: valid verified decreases and preconditions must pass, got:\n{diags}"
    );
}

#[test]
fn issue_0267_let_pattern_walks_pattern_exprs_and_preserves_pre_guard_else_env() {
    let dir = fresh_temp_dir("issue-0267");

    // Negative A: `PatView::Then` mutation in `let` must update `env` so `asserts x == 1` fails.
    let bad_then = r#"
verified fn check_then_in_let() -> i32 {
    var x: i64 = 1i64;
    let _ and do { x = 100i64; true } is _ = 1u64;
    asserts x == 1i64;
    0
}
fn main() -> i32 { check_then_in_let() }
"#;
    let (errs, diags) = check_case(&dir, "bad_then", bad_then);
    assert!(
        errs > 0 && diags.contains("E7504"),
        "Issue 0267: PatView::Then mutation in LetPattern must invalidate `x == 1`, got errs={errs}:\n{diags}"
    );

    // Negative B: refutable `let One.a(_) if { x = 1; false } = e else { ... }` must not assume `x == 1` in `else`.
    let bad_else_guard = r#"
enum One {
    a(u64),
    b,
}

verified fn check_unexecuted_guard_in_else(e: One) -> i32 {
    var x: i64 = 0i64;
    let One.a(_) if do { x = 1i64; false } = e else {
        asserts x == 1i64;
        return 1;
    };
    0
}
fn main() -> i32 { check_unexecuted_guard_in_else(One.b) }
"#;
    let (errs, diags) = check_case(&dir, "bad_else_guard", bad_else_guard);
    assert!(
        errs > 0 && diags.contains("E7504"),
        "Issue 0267: pattern-mismatch path into `else` must not assume guard ran, got errs={errs}:\n{diags}"
    );
}

