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

#[test]
fn issue_0275_effect_handler_enum_layout_invalidation() {
    let dir = fresh_temp_dir("issue-0275");

    // Repro A: active payload pointer inside handled computation across `flip()` -> E7303.
    let bad_in_comp = r#"
effect flip() -> void;

enum Slot {
    ptr(*u64),
    num(usize),
}

fn smash_enum_via_handler() -> u64 {
    var val: u64 = 7u64;
    var e = Slot.ptr(val.ref);
    let ep = e.ref;
    do {
        ep match {
            Slot.ptr(p) => {
                flip();
                p.*.*
            },
            Slot.num(_) => 0u64,
        }
    }# {
        flip() => {
            ep.* = Slot.num(0x4141414141414141usize);
            resume(());
        }
    }
}
fn main() -> i32 { smash_enum_via_handler().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_in_comp", bad_in_comp);
    assert!(
        errs > 0 && (diags.contains("E7303") || diags.contains("E7302")),
        "Issue 0275: handler overwriting enum must invalidate active payload pointer inside computation, got errs={errs}:\n{diags}"
    );

    // Repro B: payload pointer outliving `EffectHandle` -> E7303.
    let bad_post_handle = r#"
effect flip() -> void;

enum Slot {
    ptr(*u64),
    num(usize),
}

fn smash_post_handle_enum() -> u64 {
    var val: u64 = 7u64;
    var e = Slot.ptr(val.ref);
    let ep = e.ref;
    ep match {
        Slot.ptr(p) => {
            do {
                flip();
            }# {
                flip() => {
                    ep.* = Slot.num(0x4141414141414141usize);
                    resume(());
                }
            };
            p.*.*
        },
        Slot.num(_) => 0u64,
    }
}
fn main() -> i32 { smash_post_handle_enum().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_post_handle", bad_post_handle);
    assert!(
        errs > 0 && (diags.contains("E7303") || diags.contains("E7302")),
        "Issue 0275: handler overwriting enum must invalidate payload pointer after EffectHandle, got errs={errs}:\n{diags}"
    );
}

#[test]
fn issue_0282_hof_closure_captured_resource_invalidation() {
    let dir = fresh_temp_dir("issue-0282");

    // Repro A1: `std.sync.OnceLock.get_or_init` closure overwriting captured enum -> E7303.
    let bad_once_enum = r#"
use std.sync.OnceLock;

enum Slot {
    ptr(*u64),
    num(usize),
}

fn smash_enum_via_std_once() -> u64 {
    var val: u64 = 7u64;
    var e = Slot.ptr(val.ref);
    let ep = e.ref;
    let once = OnceLock<u64>.new();
    ep match {
        Slot.ptr(p) => {
            let _ = once.get_or_init_copy(|| -> u64 {
                ep.* = Slot.num(0x4141414141414141usize);
                0u64
            });
            p.*.*
        },
        Slot.num(_) => 0u64,
    }
}
fn main() -> i32 { smash_enum_via_std_once().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_once_enum", bad_once_enum);
    assert!(
        errs > 0 && (diags.contains("E7303") || diags.contains("E7302")),
        "Issue 0282: OnceLock.get_or_init closure mutating enum must emit E7303/E7302, got errs={errs}:\n{diags}"
    );

    // Repro A2: cross-module `hof.run_thunk` closure reallocating captured `Vec` -> E7302.
    let bad_pub_thunk_vec = r#"
use std.collections.Vec;

mod hof {
    pub fn run_thunk(f: %c fn())
    where
        c: Type.vars.Closure,
    {
        f();
    }
}

fn uaf_vec_via_pub_thunk() -> u64 {
    var v = Vec<u64>.new();
    v.push(42u64);
    let p: *u64 = v[0];
    let vp = v.ref;
    hof.run_thunk(|| {
        vp.push(99u64);
    });
    p.*
}
fn main() -> i32 { uaf_vec_via_pub_thunk().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_pub_thunk_vec", bad_pub_thunk_vec);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "Issue 0282: pub HOF closure pushing to captured Vec must emit E7302, got errs={errs}:\n{diags}"
    );

    // Repro B: same-module `local_run_thunk` closure overwriting captured enum -> E7303.
    let bad_local_thunk_enum = r#"
enum Slot {
    ptr(*u64),
    num(usize),
}

fn local_run_thunk(f: %c fn())
where
    c: Type.vars.Closure,
{
    f();
}

fn smash_enum_via_local_thunk() -> u64 {
    var val: u64 = 7u64;
    var e = Slot.ptr(val.ref);
    let ep = e.ref;
    ep match {
        Slot.ptr(p) => {
            local_run_thunk(|| {
                ep.* = Slot.num(0x4141414141414141usize);
            });
            p.*.*
        },
        Slot.num(_) => 0u64,
    }
}
fn main() -> i32 { smash_enum_via_local_thunk().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_local_thunk_enum", bad_local_thunk_enum);
    assert!(
        errs > 0 && (diags.contains("E7303") || diags.contains("E7302")),
        "Issue 0282: same-module HOF closure overwriting enum must emit E7303/E7302, got errs={errs}:\n{diags}"
    );

    // Positive: read-only closure passed to HOF must NOT invalidate live views.
    let good_readonly_thunk = r#"
use std.collections.Vec;

fn local_run_thunk(f: %c fn() -> u64) -> u64
where
    c: Type.vars.Closure,
{
    f()
}

fn read_only_closure_preserves_view() -> u64 {
    var v = Vec<u64>.new();
    v.push(42u64);
    let p: *u64 = v[0];
    let vp = v.ref;
    let n = local_run_thunk(|| -> u64 { vp.len().as(u64) });
    p.* + n
}
fn main() -> i32 { read_only_closure_preserves_view().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "good_readonly_thunk", good_readonly_thunk);
    assert_eq!(
        errs, 0,
        "Issue 0282: read-only closure in HOF must preserve live Vec views, got:\n{diags}"
    );
}

#[test]
fn nested_loop_probes_preserve_break_exits_and_diagnostics() {
    let dir = fresh_temp_dir("nested-loop-probes");
    let nested = |body: &str| {
        format!(
            "{}{}{}",
            "while cond {\n".repeat(20),
            body,
            "break;\n}\n".repeat(20)
        )
    };
    let good = format!("pub fn run(cond: bool) {{ {} }}", nested(""));
    let (errs, diags) = check_case(&dir, "stable", &good);
    assert_eq!(errs, 0, "{diags}");

    let invalid = format!(
        "use std.collections.Vec;\npub fn run(cond: bool) -> u64 {{\n\
         var v = Vec<u64>.new(); v.push(11u64);\n\
         let p? = v.get_ref(0usize) else {{ return 0u64; }};\n\
         {} return p.*; }}",
        nested("v.clear();\n")
    );
    let (errs, diags) = check_case(&dir, "nested_kill", &invalid);
    assert!(errs > 0 && diags.contains("E7302"), "{diags}");
}

#[test]
fn issue_0265_and_0266_loop_break_continue_and_let_pattern_guard_invalidations() {
    let dir = fresh_temp_dir("issue-0265-0266");

    // Issue 0265 A: enum overwrite before `break` must invalidate post-loop payload view (`E7303`).
    let bad_break_enum = r#"
enum TagPtr {
    ptr(*u64),
    num(usize),
}

fn break_hides_enum_invalidation(cond: bool) -> u64 {
    var x: u64 = 42u64;
    var e = TagPtr.ptr(x.ref);
    e.ref match {
        TagPtr.ptr(q) => {
            while true {
                if cond {
                    e = TagPtr.num(1usize);
                    break;
                }
                break;
            }
            return q.*.*;
        },
        TagPtr.num(_) => return 0u64,
    }
}
fn main() -> i32 { break_hides_enum_invalidation(true).as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_break_enum", bad_break_enum);
    assert!(
        errs > 0 && (diags.contains("E7303") || diags.contains("E7302")),
        "Issue 0265: enum overwrite before `break` must invalidate post-loop view, got errs={errs}:\n{diags}"
    );

    // Issue 0265 B: `Vec.clear()` before `continue` must invalidate view on next iteration (`E7302`).
    let bad_continue_vec = r#"
use std.collections.Vec;

fn continue_hides_vec_clear() -> u64 {
    var v = Vec<u64>.new();
    v.push(11u64);
    let p? = v.get_ref(0usize) else { return 0u64; };
    var i: u64 = 0u64;
    while i < 2u64 {
        i = i + 1u64;
        if i == 1u64 {
            v.clear();
            continue;
        }
        return p.*;
    }
    return 0u64;
}
fn main() -> i32 { continue_hides_vec_clear().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_continue_vec", bad_continue_vec);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "Issue 0265: Vec.clear() before `continue` must emit E7302 on next iteration, got errs={errs}:\n{diags}"
    );

    // Issue 0266 A: `let pat if overwrite_enum_false(en.ref) = ... else { q.*.* }` -> E7303.
    let bad_let_guard_enum = r#"
enum TagPtr {
    ptr(*u64),
    num(usize),
}
enum One {
    a(u64),
    b,
}
fn overwrite_enum_false(ep: *TagPtr) -> bool {
    ep.* = TagPtr.num(1usize);
    return false;
}
fn test_let_guard_enum_else() -> u64 {
    var x: u64 = 42u64;
    var en = TagPtr.ptr(x.ref);
    let one = One.a(1u64);
    en.ref match {
        TagPtr.ptr(q) => {
            let One.a(_n) if overwrite_enum_false(en.ref) = one else {
                return q.*.*;
            };
            return 0u64;
        },
        TagPtr.num(_) => return 0u64,
    }
}
fn main() -> i32 { test_let_guard_enum_else().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_let_guard_enum", bad_let_guard_enum);
    assert!(
        errs > 0 && (diags.contains("E7303") || diags.contains("E7302")),
        "Issue 0266: failing guard overwriting enum must invalidate view in `else`, got errs={errs}:\n{diags}"
    );

    // Issue 0266 B: `let pat if clear_vec_false(v.ref) = ... else { p.* }` -> E7302.
    let bad_let_guard_vec = r#"
use std.collections.Vec;
enum One {
    a(u64),
    b,
}
fn clear_vec_false(vp: *Vec<u64>) -> bool {
    vp.clear();
    return false;
}
fn test_let_guard_vec_else() -> u64 {
    var v = Vec<u64>.new();
    v.push(11u64);
    let p? = v.get_ref(0usize) else { return 0u64; };
    let one = One.a(1u64);
    let One.a(_n) if clear_vec_false(v.ref) = one else {
        return p.*;
    };
    return 0u64;
}
fn main() -> i32 { test_let_guard_vec_else().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_let_guard_vec", bad_let_guard_vec);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "Issue 0266: failing guard clearing Vec must invalidate view in `else`, got errs={errs}:\n{diags}"
    );

    // `verification.AsCell` protocol discovery (#499 / Issue 0104): an `AsCell`-implementing
    // raw-address handle returning `&x` must be recognized as a view carrier and rejected on escape.
    let bad_as_cell_escape = r#"
struct RawView {
    addr: usize,
}
impl verification.AsCell for RawView {
    spec fn as_cell(*self) -> MemoryView {
        self
    }
}
fn borrow_raw(p: *i32) -> &p RawView {
    RawView { addr: 0usize }
}
fn escape_raw_view() -> RawView {
    var local: i32 = 42;
    borrow_raw(local.ref)
}
fn main() -> i32 {
    let _ = escape_raw_view();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_as_cell_escape", bad_as_cell_escape);
    assert!(
        errs > 0 && (diags.contains("E7306") || diags.contains("E7304")),
        "AsCell in verification pkg must be tracked as view carrier and reject local escape, got errs={errs}:\n{diags}"
    );
}

#[test]
fn pointer_payload_stores_distinguish_writes_from_owned_replacement() {
    let dir = fresh_temp_dir("pointer-payload-write");
    let source = r#"
pub fn put(p: ?*u8, byte: u8)
where outcomes write(p)
{
    let bp? = p else { return; }
    bp.* = byte;
}
pub fn put_copy(p: ?*u8, byte: u8)
where outcomes write(p)
{
    p match {
        null => {},
        q? => { let dst = q; dst.* = byte; },
    }
}
"#;
    let (errors, notes) = check_case(&dir, "scalar", source);
    assert_eq!(errors, 0, "{notes}");
    let (errors, notes) = check_case(&dir, "readonly", &source.replace("write(p)", "read(p)"));
    assert!(
        errors > 0 && notes.contains("E7301") && notes.contains("write("),
        "{notes}"
    );

    let owned = r#"
struct Resource { value: u32 }
impl Drop for Resource { fn drop(*self) {} }
pub fn replace(p: ?*Resource)
where outcomes write(p)
{
    let target? = p else { return; }
    target.* = Resource { value: 2u32 }
}
"#;
    let (errors, notes) = check_case(&dir, "owned", owned);
    assert!(
        errors > 0 && notes.contains("E7301") && notes.contains("kill("),
        "{notes}"
    );
}

#[test]
fn issue_0251_optional_and_error_result_overwrite_invalidates_layout() {
    let dir = fresh_temp_dir("issue-0251");

    // Repro 1a: `opt.ref match { p? => { opt = null; return p.*.*; } }` -> E7303/E7302.
    let bad_opt_assign = r#"
fn test_opt_ptr_niche_sigsegv() -> u64 {
    var x: u64 = 42u64;
    var opt: ?*u64 = x.ref;
    opt.ref match {
        p? => {
            opt = null;
            return p.*.*;
        },
        null => return 0u64,
    }
}
fn main() -> i32 { test_opt_ptr_niche_sigsegv().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_opt_assign", bad_opt_assign);
    assert!(
        errs > 0 && (diags.contains("E7303") || diags.contains("E7302")),
        "Issue 0251: overwriting ?*u64 with null while payload ptr is live must fail E7303/E7302, got errs={errs}:\n{diags}"
    );

    // Repro 1b: `opt.ref.* = null;` through WritePtr -> E7303/E7302.
    let bad_opt_writeptr = r#"
fn test_opt_writeptr_sigsegv() -> u64 {
    var x: u64 = 42u64;
    var opt: ?*u64 = x.ref;
    opt.ref match {
        p? => {
            opt.ref.* = null;
            return p.*.*;
        },
        null => return 0u64,
    }
}
fn main() -> i32 { test_opt_writeptr_sigsegv().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_opt_writeptr", bad_opt_writeptr);
    assert!(
        errs > 0 && (diags.contains("E7303") || diags.contains("E7302")),
        "Issue 0251: WritePtr overwriting ?*u64 with null must fail E7303/E7302, got errs={errs}:\n{diags}"
    );

    // Repro 2: `let p? = opt.ref else { return 0; }; opt = null; p.*.*` -> E7303/E7302.
    let bad_opt_let_else = r#"
fn main() -> i32 {
    var x: u64 = 42u64;
    var opt: ?*u64 = x.ref;
    let p? = opt.ref else { return 0; };
    opt = null;
    return p.*.*.as(i32);
}
"#;
    let (errs, diags) = check_case(&dir, "bad_opt_let_else", bad_opt_let_else);
    assert!(
        errs > 0 && (diags.contains("E7303") || diags.contains("E7302")),
        "Issue 0251: let-else borrowing ?*u64 overwritten with null must fail E7303/E7302, got errs={errs}:\n{diags}"
    );

    // Positive: reading `p.*.*` without overwriting `opt` must still pass.
    let good_opt_read = r#"
fn main() -> i32 {
    var x: u64 = 42u64;
    var opt: ?*u64 = x.ref;
    let p? = opt.ref else { return 0; };
    return p.*.*.as(i32);
}
"#;
    let (errs, diags) = check_case(&dir, "good_opt_read", good_opt_read);
    assert_eq!(
        errs, 0,
        "Issue 0251: non-mutating borrow of ?*u64 must pass, got:\n{diags}"
    );
}

#[test]
fn issue_0252_implicit_drop_havocs_address_taken_locals_in_flow_prover() {
    let dir = fresh_temp_dir("issue-0252");

    // In `verified fn`, `Drop` mutating address-taken `x` must prevent proving stale `x < 2` or `n + 1` no-overflow.
    let bad_drop_assumes = r#"
struct SetUsizeOnDrop { p: *usize, v: usize }
impl Drop for SetUsizeOnDrop {
    fn drop(*self) { self.p.*.* = self.v.*; }
}

verified fn drop_breaks_assumes() -> usize {
    var x: usize = 0usize;
    do {
        let g = SetUsizeOnDrop { p: x.ref, v: 100usize };
        let _ = g;
    };
    asserts x < 2usize;
    x
}
fn main() -> i32 { drop_breaks_assumes().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_drop_assumes", bad_drop_assumes);
    assert!(
        errs > 0 && diags.contains("E7504"),
        "Issue 0252: implicit Drop mutating address-taken `x` must havoc ArithEnv so `asserts x < 2` fails E7504, got errs={errs}:\n{diags}"
    );

    // Runtime check: safe `assumes x < 2usize` after `Drop` mutates `x = 100` MUST NOT be elided (must trap, exit != 100).
    let runtime_drop_trap = r#"
struct SetUsizeOnDrop { p: *usize, v: usize }
impl Drop for SetUsizeOnDrop {
    fn drop(*self) { self.p.*.* = self.v.*; }
}

^attrs.compilation.inline_never
fn drop_must_not_elide_assumes() -> usize {
    var x: usize = 0usize;
    do {
        let g = SetUsizeOnDrop { p: x.ref, v: 100usize };
        let _ = g;
    };
    assumes x < 2usize;
    x
}

fn main() -> i32 {
    drop_must_not_elide_assumes().as(i32)
}
"#;
    let rc = build_and_run_case(&dir, "runtime_drop_trap", runtime_drop_trap, OptimizationLevel::O0);
    assert_ne!(
        rc, 100,
        "Issue 0252: `assumes x < 2usize` after Drop mutating x=100 must trap (not return 100)"
    );
}

#[test]
fn issue_0188_nested_addressof_and_ptrfield_clone_preserve_provenance() {
    let dir = fresh_temp_dir("issue-0188");

    // Vector 1: `x.ref.clone()` returning local stack pointer -> E7306.
    let bad_stack_clone = r#"
use std.prelude.*;

fn return_dangling_stack_ptr() -> *i32 {
    var x: i32 = 12345;
    x.ref.clone()
}
fn main() -> i32 {
    let _ = return_dangling_stack_ptr();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_stack_clone", bad_stack_clone);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "Issue 0188: `x.ref.clone()` must preserve local provenance and fail E7306, got errs={errs}:\n{diags}"
    );

    // Vector 2: `s.ref.a.clone()` returning local struct field pointer -> E7306.
    let bad_ptrfield_clone = r#"
use std.prelude.*;
struct Pair { a: i32, b: i32 }

fn return_dangling_field_ptr() -> *i32 {
    var s = Pair { a: 55, b: 66 };
    s.ref.a.clone()
}
fn main() -> i32 {
    let _ = return_dangling_field_ptr();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_ptrfield_clone", bad_ptrfield_clone);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "Issue 0188: `s.ref.a.clone()` must preserve local field provenance and fail E7306, got errs={errs}:\n{diags}"
    );

    // Vector 3: `v.ref.clone().as_slice()[0]` after `v.ref.push(...)` -> E7302.
    let bad_vec_clone = r#"
use std.prelude.*;
use std.collections.Vec;

fn test_vec_uaf() -> i32 {
    var v = Vec<i32>.new();
    v.ref.push(111);
    let vp: *Vec<i32> = v.ref.clone();
    let sl = vp.as_slice();
    let p: *i32 = sl[0usize];
    v.ref.push(222);
    p.*
}
fn main() -> i32 { test_vec_uaf() }
"#;
    let (errs, diags) = check_case(&dir, "bad_vec_clone", bad_vec_clone);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "Issue 0188: `v.ref.clone()` must preserve Vec provenance and fail E7302 after push, got errs={errs}:\n{diags}"
    );

    // Vector 4: `let vp = v.ref; vp.clone().as_slice()[0]` and `v.ref.as_slice().clone()[0]`
    // must keep `buffer_depth` intact (not promote to nested depth 2) and fail E7302 after push.
    let bad_slice_clone = r#"
use std.prelude.*;
use std.collections.Vec;

fn test_slice_clone_uaf() -> i32 {
    var v = Vec<i32>.new();
    v.ref.push(111);
    let sl = v.ref.as_slice().clone();
    let p: *i32 = sl[0usize];
    v.ref.push(222);
    p.*
}
fn main() -> i32 { test_slice_clone_uaf() }
"#;
    let (errs, diags) = check_case(&dir, "bad_slice_clone", bad_slice_clone);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "Issue 0188: `v.ref.as_slice().clone()` must keep buffer_depth=1 and fail E7302 after push, got errs={errs}:\n{diags}"
    );

    // Positive: cloning a pointer to a static or within-scope local remains valid.
    let good_local_clone = r#"
use std.prelude.*;

fn main() -> i32 {
    var x: i32 = 42;
    let p: *i32 = x.ref.clone();
    p.*
}
"#;
    let (errs, diags) = check_case(&dir, "good_local_clone", good_local_clone);
    assert_eq!(
        errs, 0,
        "Issue 0188: non-escaping `x.ref.clone()` within scope must pass, got:\n{diags}"
    );
}



