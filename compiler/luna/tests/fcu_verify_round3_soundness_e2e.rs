//! End-to-end soundness regression tests for Round 3 fixes:
//! - Issue 0048: Effect handler arm multi-shot outer non-Copy move (`E7406`) & `DirectPassing` outer move propagation
//! - Issue 0049: `async effect` unawaited task structured-scope pinning (`E7302`/`E7306`) & child-task stack pointer return (`E7306`)
//! - Issue 0047: Valid exhaustive `match` on `?Linear`, `!E Linear`, and `enum { some(Linear), none }` + negative controls (`E7409`)
//! - Issue 0034: `^attrs.effects.direct_passing` affine double-request (`E7401`/`E7406`), zero-request `Drop` cleanup (O0/O2), and `Linear` consumption (`E7409`)
//! - Issue 0040 (`fcu_verify` side): Safe `WritePtr` over `*Linear` (`E7409`) and live `Linear` held across `direct_passing` (`f2_1j`)
//! - Issue 0043 (`fcu_verify` side): `builtin.Continuation` reachability propagation (`E7302`/`E7306`), `p5_1` (`E7409`), `f4_4b` (`E7406`), and valid control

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
fn issue_0048_effect_handler_arm_outer_move_soundness() {
    let dir = fresh_temp_dir("issue0048");

    // r7b_3a: Direct handler arm moves outer `Trace` -> E7406.
    let r7b_3a = r#"effect ask() -> i32;
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + self.id.*;
    }
}
fn consume(t: Trace) -> i32 { t.id }
fn call_twice() -> #[ask] i32 { ask()# + ask()# }
fn main() -> i32 {
    var log = 0i32;
    let outer = Trace { id: 10, log: log.ref };
    let _ = call_twice()# {
        ask() => consume(outer),
    };
    let _ = consume(outer);
    log
}
"#;
    let (errs, diags) = check_case(&dir, "r7b_3a", r7b_3a);
    assert!(
        errs > 0 && diags.contains("E7406"),
        "r7b_3a must fail with E7406, got errs={errs}: {diags}"
    );

    // r7b_1d: Capturing handler arm moves outer `Trace` and resumes -> E7406.
    let r7b_1d = r#"effect step(x: i32, catch k: builtin.Continuation) -> i32;
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + self.id.*;
    }
}
fn consume(t: Trace) -> i32 { t.id }
fn work() -> #[step] i32 {
    let a = step(1)#;
    let b = step(2)#;
    a + b
}
fn main() -> i32 {
    var log = 0i32;
    let outer = Trace { id: 10, log: log.ref };
    let _ = work()# {
        step(x, k) => {
            let _ = consume(outer);
            resume (x + 1)
        },
    };
    log
}
"#;
    let (errs, diags) = check_case(&dir, "r7b_1d", r7b_1d);
    assert!(
        errs > 0 && diags.contains("E7406"),
        "r7b_1d must fail with E7406, got errs={errs}: {diags}"
    );

    // r7b_3b: Direct handler arm moves outer `Linear` `Tok` -> E7406.
    let r7b_3b = r#"effect ask() -> i32;
struct Tok { id: i32 }
impl Linear for Tok {}
fn eat(t: Tok) -> i32 { let Tok { id } = t; id }
fn call_twice() -> #[ask] i32 { ask()# + ask()# }
fn main() -> i32 {
    let tok = Tok { id: 7 };
    let r = call_twice()# {
        ask() => eat(tok),
    };
    r + eat(tok)
}
"#;
    let (errs, diags) = check_case(&dir, "r7b_3b", r7b_3b);
    assert!(
        errs > 0 && diags.contains("E7406"),
        "r7b_3b must fail with E7406, got errs={errs}: {diags}"
    );

    // r7b_3c: Capturing handler arm moves outer `Linear` `Tok` -> E7406.
    let r7b_3c = r#"effect step(x: i32, catch k: builtin.Continuation) -> i32;
struct Tok { id: i32 }
impl Linear for Tok {}
fn eat(t: Tok) -> i32 { let Tok { id } = t; id }
fn work() -> #[step] i32 { step(1)# + step(2)# }
fn main() -> i32 {
    let tok = Tok { id: 7 };
    let r = work()# {
        step(x, k) => {
            let v = eat(tok);
            resume (x + v)
        },
    };
    r + eat(tok)
}
"#;
    let (errs, diags) = check_case(&dir, "r7b_3c", r7b_3c);
    assert!(
        errs > 0 && diags.contains("E7406"),
        "r7b_3c must fail with E7406, got errs={errs}: {diags}"
    );

    // r7b_3f: Direct handler arm moves outer `std.collections.Vec<i32>` -> E7406.
    let r7b_3f = r#"use std.collections.Vec;
effect ask() -> i32;
fn consume_vec(v: Vec<i32>) -> i32 { v.len().as(i32) }
fn call_twice() -> #[ask] i32 { ask()# + ask()# }
fn main() -> i32 {
    var v = Vec<i32>.new();
    var i = 0i32;
    while i < 8 { v.push(i); i = i + 1; }
    let r = call_twice()# {
        ask() => consume_vec(v),
    };
    r + consume_vec(v)
}
"#;
    let (errs, diags) = check_case(&dir, "r7b_3f", r7b_3f);
    assert!(
        errs > 0 && diags.contains("E7406"),
        "r7b_3f must fail with E7406, got errs={errs}: {diags}"
    );

    // r7b_3g: `async` handler arm moves outer `Trace` -> E7406.
    let r7b_3g = r#"async effect ask() -> i32;
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* + self.id.*; }
}
fn consume(t: Trace) -> i32 { t.id }
pub fn bad() -> #AsyncRuntimeOps i32 {
    var log = 0i32;
    let outer = Trace { id: 5, log: log.ref };
    let r = do {
        let h = ask()#;
        h.await
    }# {
        async ask() => consume(outer),
    };
    r + consume(outer)
}
"#;
    let (errs, diags) = check_case(&dir, "r7b_3g", r7b_3g);
    assert!(
        errs > 0 && diags.contains("E7406"),
        "r7b_3g must fail with E7406, got errs={errs}: {diags}"
    );

    // DirectPassing installing outer `Trace` propagates move to caller -> second use rejected.
    let dp_outer_move = r#"^attrs.effects.direct_passing
effect get_trace() -> Trace;
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* + self.id.*; }
}
fn consume(t: Trace) -> i32 { t.id }
fn use_once() -> #[get_trace] i32 { consume(get_trace()#) }
fn main() -> i32 {
    var log = 0i32;
    let outer = Trace { id: 3, log: log.ref };
    let _ = use_once()# {
        get_trace() => outer,
    };
    consume(outer)
}
"#;
    let (errs, diags) = check_case(&dir, "dp_outer_move", dp_outer_move);
    assert!(
        errs > 0 && (diags.contains("E7401") || diags.contains("E7402")),
        "moving outer local into direct_passing handler then reusing must fail with E7401/E7402, got errs={errs}: {diags}"
    );

    // Valid control: reinitializing outer `var acc` inside inline Direct handler compiles & runs cleanly.
    let ok_reinit = r#"inline effect emit(x: i32) -> void;
struct BoxVal { n: i32 }
impl Drop for BoxVal { fn drop(*self) {} }
fn add_box(b: BoxVal, x: i32) -> BoxVal { BoxVal { n: b.n + x } }
fn run() -> #[emit] void {
    emit(10)#;
    emit(32)#;
}
fn main() -> i32 {
    var acc = BoxVal { n: 0 };
    run()# {
        emit(x) => {
            acc = add_box(acc, x);
        },
    };
    acc.n
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "ok_reinit", ok_reinit, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_case(&dir, "ok_reinit", ok_reinit, OptimizationLevel::O2),
        42
    );
}

#[test]
fn issue_0311_async_static_writes_are_independent_of_first_use() {
    let dir = fresh_temp_dir("issue0311");
    for (name, setup, arm) in [
        ("direct", "", "COUNTER = n; COUNTER"),
        ("pointer", "", "let p = unsafe { COUNTER.ref }; p.* = n; p.*"),
        ("call", "", "let p = unsafe { COUNTER.ref }; set(p, n)"),
        (
            "prior",
            "let _ = unsafe { COUNTER.ref };",
            "let p = unsafe { COUNTER.ref }; p.* = n; p.* ",
        ),
        ("local", "", "var slot = 0i32; set(slot.ref, n)"),
    ] {
        let source = format!(
            r#"static var COUNTER: i32 = 0;
async effect step(n: i32) -> i32;

fn set(p: *i32, n: i32) -> i32 {{
    p.* = n;
    p.*
}}

fn run() -> #AsyncRuntimeOps i32 {{
    {setup}
    do {{
        let a = step(1)#;
        let b = step(2)#;
        a.await + b.await
    }}# {{
        async step(n) => {{ {arm} }},
    }}
}}
"#
        );
        let (errors, diagnostics) = check_case(&dir, name, &source);
        if name == "local" {
            assert_eq!(errors, 0, "{diagnostics}");
        } else if name == "direct" {
            assert!(
                errors > 0 && diagnostics.contains("E2262") && diagnostics.contains("COUNTER"),
                "{name}: expected E2262 for safe direct write to static var, got {diagnostics}"
            );
        } else {
            assert!(
                errors > 0 && diagnostics.contains("E7405") && diagnostics.contains("COUNTER"),
                "{name}: expected a conflict on the shared static, got {diagnostics}"
            );
        }
    }
}

#[test]
fn issue_0049_async_effect_unawaited_and_task_local_escape() {
    let dir = fresh_temp_dir("issue0049");

    // r7_2b: unawaited `async effect` task borrowing inner-block `Boxed` -> E7302.
    let r7_2b = r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
async effect read_box(p: *Boxed) -> i32;

pub fn bad() -> #AsyncRuntimeOps i32 {
    do {
        do {
            let b = Boxed { v: 42 };
            let _ = read_box(b.ref)#;
        };
        0
    }# {
        async read_box(p) => p.v.*,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "r7_2b", r7_2b);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "r7_2b must fail with E7302, got errs={errs}: {diags}"
    );

    // Unhandled `async effect` passing function-local pointer -> E7306.
    let unhandled_async = r#"struct Boxed { v: i32 }
async effect read_box(p: *Boxed) -> i32;

pub fn bad_unhandled() -> #[read_box] i32 {
    let b = Boxed { v: 42 };
    let _ = read_box(b.ref)#;
    0
}
"#;
    let (errs, diags) = check_case(&dir, "unhandled_async", unhandled_async);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "unhandled async effect passing local.ref must fail with E7306, got errs={errs}: {diags}"
    );

    // r7_2c: `async` handler arm returning pointer to its own child-task stack local -> E7306.
    let r7_2c = r#"async effect leak_ptr() -> *i32;

pub fn bad() -> #AsyncRuntimeOps i32 {
    do {
        let p = leak_ptr()#.await;
        p.*
    }# {
        async leak_ptr() => {
            let task_local = 42i32;
            task_local.ref
        },
    }
}
"#;
    let (errs, diags) = check_case(&dir, "r7_2c", r7_2c);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "r7_2c must fail with E7306, got errs={errs}: {diags}"
    );

    // Positive control: `b` declared outside the `async` `EffectHandle` scope outlives scope drain.
    let ok_outer_box = r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
async effect read_box(p: *Boxed) -> i32;

pub fn good() -> #AsyncRuntimeOps i32 {
    let b = Boxed { v: 42 };
    do {
        let _ = read_box(b.ref)#;
        0
    }# {
        async read_box(p) => p.v.*,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "ok_outer_box", ok_outer_box);
    assert_eq!(
        errs, 0,
        "valid outer-scoped async effect must pass check, got: {diags}"
    );
}

#[test]
fn issue_0047_match_on_linear_optional_error_and_enum() {
    let dir = fresh_temp_dir("issue0047");

    // p10_1: `?Linear` exhaustive match.
    let p10_1 = r#"struct Tok { id: i32 }
impl Linear for Tok {}

fn main() -> i32 {
    let x: ?Tok = Tok { id: 42 };
    x match {
        t? => { let Tok { id } = t; id },
        null => 0,
    }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "p10_1", p10_1, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_case(&dir, "p10_1", p10_1, OptimizationLevel::O2),
        42
    );

    // p10_2: `!MyErr Linear` exhaustive match.
    let p10_2 = r#"struct Tok { id: i32 }
impl Linear for Tok {}
enum MyErr { E }

fn main() -> i32 {
    let x: !MyErr Tok = Tok { id: 42 };
    x match {
        t! => { let Tok { id } = t; id },
        error .E => 0,
    }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "p10_2", p10_2, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_case(&dir, "p10_2", p10_2, OptimizationLevel::O2),
        42
    );

    // p10_3: `enum Maybe { some(Tok), none }` exhaustive match.
    let p10_3 = r#"struct Tok { id: i32 }
impl Linear for Tok {}
enum Maybe { some(Tok), none }

fn main() -> i32 {
    let x = Maybe.some(Tok { id: 42 });
    x match {
        .some(t) => { let Tok { id } = t; id },
        .none => 0,
    }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "p10_3", p10_3, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_case(&dir, "p10_3", p10_3, OptimizationLevel::O2),
        42
    );

    // Negative controls: all must be rejected with E7409.
    let bad_drop_bound = r#"struct Tok { id: i32 }
impl Linear for Tok {}
fn main() -> i32 {
    let x: ?Tok = Tok { id: 42 };
    x match { t? => 1, null => 0 }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_drop_bound", bad_drop_bound);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "unconsumed bound linear payload must fail E7409, got: {diags}"
    );

    let bad_wild = r#"struct Tok { id: i32 }
impl Linear for Tok {}
fn main() -> i32 {
    let x: ?Tok = Tok { id: 42 };
    x match { _ => 0 }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_wild", bad_wild);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "wildcard matching ?Linear must fail E7409, got: {diags}"
    );

    let bad_group = r#"struct Tok { id: i32 }
impl Linear for Tok {}
enum Event {
    network.{ connected, received(Tok) },
    idle,
}
fn main() -> i32 {
    let e = Event.network.received(Tok { id: 9 });
    e match {
        .network => 10,
        .idle => 0,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_group", bad_group);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "group pattern discarding linear variant payload must fail E7409, got: {diags}"
    );

    let bad_lin_err_wild = r#"struct Tok { id: i32 }
impl Linear for Tok {}
enum LinErr { Bad(Tok) }
fn main() -> i32 {
    let x: !LinErr i32 = 42;
    x match {
        v! => v,
        error _ => 0,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_lin_err_wild", bad_lin_err_wild);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "error _ on Linear error type must fail E7409, got: {diags}"
    );
}

#[test]
fn issue_0034_direct_passing_affine_linear_and_drop() {
    let dir = fresh_temp_dir("issue0034");

    // DP34-A: requesting non-Copy `get_bomb()#` twice -> rejected (E7401/E7402).
    let dp34_a = r#"struct Bomb { id: i32, log: *i32 }
impl Drop for Bomb {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
^attrs.effects.direct_passing
effect get_bomb() -> Bomb;

fn take_two() -> #[get_bomb] i32 {
    let a = get_bomb()#;
    let b = get_bomb()#;
    a.id + b.id
}
fn main() -> i32 {
    var drops = 0i32;
    let _ = take_two()# {
        get_bomb() => Bomb { id: 5i32, log: drops.ref },
    };
    drops
}
"#;
    let (errs, diags) = check_case(&dir, "dp34_a", dp34_a);
    assert!(
        errs > 0 && (diags.contains("E7401") || diags.contains("E7402")),
        "DP34-A must reject double request on non-Copy direct_passing, got errs={errs}: {diags}"
    );

    // DP34-A loop: requesting non-Copy `get_bomb()#` inside loop -> rejected E7406.
    let dp34_loop = r#"struct Bomb { id: i32, log: *i32 }
impl Drop for Bomb {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
^attrs.effects.direct_passing
effect get_bomb() -> Bomb;

fn take_loop() -> #[get_bomb] i32 {
    var i = 0i32;
    var acc = 0i32;
    while i < 2 {
        let b = get_bomb()#;
        acc = acc + b.id;
        i = i + 1;
    }
    acc
}
"#;
    let (errs, diags) = check_case(&dir, "dp34_loop", dp34_loop);
    assert!(
        errs > 0 && diags.contains("E7406"),
        "consuming non-Copy direct_passing inside loop must fail E7406, got: {diags}"
    );

    // DP34-B: zero requests on `Bomb` runs DropGlue once at handler exit -> O0 & O2 return 1.
    let dp34_b = r#"struct Bomb { id: i32, log: *i32 }
impl Drop for Bomb {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
^attrs.effects.direct_passing
effect get_bomb() -> Bomb;

fn unused() -> #[get_bomb] i32 { 0i32 }

fn main() -> i32 {
    var drops = 0i32;
    let _ = unused()# {
        get_bomb() => Bomb { id: 5i32, log: drops.ref },
    };
    drops
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "dp34_b", dp34_b, OptimizationLevel::O0),
        1
    );
    assert_eq!(
        build_and_run_case(&dir, "dp34_b", dp34_b, OptimizationLevel::O2),
        1
    );

    // Single-use Bomb control: consumed once -> dropped exactly ONCE (not twice!) at O0 & O2.
    let dp34_single = r#"struct Bomb { id: i32, log: *i32 }
impl Drop for Bomb {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
^attrs.effects.direct_passing
effect get_bomb() -> Bomb;

fn take_one() -> #[get_bomb] i32 {
    let a = get_bomb()#;
    a.id
}
fn main() -> i32 {
    var drops = 0i32;
    let id = take_one()# {
        get_bomb() => Bomb { id: 5i32, log: drops.ref },
    };
    id * 10 + drops
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "dp34_single", dp34_single, OptimizationLevel::O0),
        51
    );
    assert_eq!(
        build_and_run_case(&dir, "dp34_single", dp34_single, OptimizationLevel::O2),
        51
    );

    // DP34-C: zero requests on `Linear` `get_tok` -> rejected E7409.
    let dp34_c = r#"struct Tok { id: i32 }
impl builtin.Linear for Tok {}
^attrs.effects.direct_passing
effect get_tok() -> Tok;

fn unused() -> #[get_tok] i32 { 0i32 }

fn main() -> i32 {
    unused()# {
        get_tok() => Tok { id: 7i32 },
    }
}
"#;
    let (errs, diags) = check_case(&dir, "dp34_c", dp34_c);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "DP34-C must reject unconsumed Linear direct_passing with E7409, got errs={errs}: {diags}"
    );

    // Single-use Linear Tok control -> O0 & O2 return 7.
    let dp34_lin_ok = r#"struct Tok { id: i32 }
impl builtin.Linear for Tok {}
^attrs.effects.direct_passing
effect get_tok() -> Tok;

fn use_tok() -> #[get_tok] i32 {
    let Tok { id } = get_tok()#;
    id
}
fn main() -> i32 {
    use_tok()# {
        get_tok() => Tok { id: 7i32 },
    }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "dp34_lin_ok", dp34_lin_ok, OptimizationLevel::O0),
        7
    );
    assert_eq!(
        build_and_run_case(&dir, "dp34_lin_ok", dp34_lin_ok, OptimizationLevel::O2),
        7
    );

    // Copy control: two requests install once -> 116 at O0 & O2.
    let dp34_copy = r#"^attrs.effects.direct_passing
effect lim() -> i32;

fn sum_lim() -> #[lim] i32 { lim()# + lim()# }

fn main() -> i32 {
    var installs = 0i32;
    let s = sum_lim()# {
        lim() => { installs = installs + 1; 8i32 },
    };
    installs * 100 + s
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "dp34_copy", dp34_copy, OptimizationLevel::O0),
        116
    );
    assert_eq!(
        build_and_run_case(&dir, "dp34_copy", dp34_copy, OptimizationLevel::O2),
        116
    );
}

#[test]
fn issue_0040_linear_write_ptr_and_direct_passing_live_linear() {
    let dir = fresh_temp_dir("issue0040");

    // f3_2a: `dst.* = src` on `*Tok` (`Linear`) in safe code -> E7409.
    let f3_2a = r#"struct Tok { id: i32 }
impl Linear for Tok {}
fn overwrite_tok(dst: *Tok, src: Tok) {
    dst.* = src;
}
fn main() -> i32 {
    var a = Tok { id: 1 };
    let b = Tok { id: 2 };
    overwrite_tok(a.ref, b);
    let Tok { id } = a;
    id
}
"#;
    let (errs, diags) = check_case(&dir, "f3_2a", f3_2a);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "f3_2a must fail with E7409, got errs={errs}: {diags}"
    );

    // f2_1h: generic `where T :- Linear` `dst.* = src` in safe code -> E7409.
    let f2_1h = r#"fn overwrite(dst: *T, src: T) where T :- Linear {
    dst.* = src;
}
struct Tok { id: i32 }
impl Linear for Tok {}
fn main() -> i32 {
    var a = Tok { id: 1 };
    let b = Tok { id: 2 };
    overwrite(a.ref, b);
    let Tok { id } = a;
    id
}
"#;
    let (errs, diags) = check_case(&dir, "f2_1h", f2_1h);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "f2_1h must fail with E7409, got errs={errs}: {diags}"
    );

    // f2_1j: holding live `Linear` `Tok` across `direct_passing` `cfg()#` -> O0 & O2 return 42.
    let f2_1j = r#"struct Tok { id: i32 }
impl Linear for Tok {}
^attrs.effects.direct_passing
effect cfg() -> i32;

fn work() -> #[cfg] i32 {
    let t = Tok { id: 40 };
    let c = cfg()#;
    let Tok { id } = t;
    id + c
}
fn main() -> i32 {
    work()# {
        cfg() => 2i32,
    }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "f2_1j", f2_1j, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_case(&dir, "f2_1j", f2_1j, OptimizationLevel::O2),
        42
    );
}

#[test]
fn issue_0043_continuation_reachability_and_arm_resume_verification() {
    let dir = fresh_temp_dir("issue0043");

    // p5_3: `fn leak_cont() -> ?builtin.Continuation` returning `saved` capturing `local.ref` -> E7306.
    let p5_3 = r#"effect pause(catch k: builtin.Continuation) -> i32;
fn body(p: *i32) -> #[pause] i32 {
    let a = pause()#;
    a + p.*
}
fn leak_cont() -> ?builtin.Continuation {
    let local = 42i32;
    var saved: ?builtin.Continuation = null;
    let _ = body(local.ref)# {
        pause(k) => {
            saved = k;
            0
        },
    };
    saved
}
fn main() -> i32 {
    let c = leak_cont();
    c match { k? => 1, null => 0 }
}
"#;
    let (errs, diags) = check_case(&dir, "p5_3", p5_3);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "p5_3 must fail with E7306, got errs={errs}: {diags}"
    );

    // p5_2: `saved` escapes `do { let b = Boxed...; ... }` and is dropped after `b` -> E7302.
    let p5_2 = r#"effect pause(catch k: builtin.Continuation) -> i32;
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 0; } }
fn body(p: *Boxed) -> #[pause] i32 {
    let a = pause()#;
    a + p.v.*
}
fn main() -> i32 {
    var saved: ?builtin.Continuation = null;
    do {
        let b = Boxed { v: 42 };
        let _ = body(b.ref)# {
            pause(k) => {
                saved = k;
                0
            },
        };
    };
    0
}
"#;
    let (errs, diags) = check_case(&dir, "p5_2", p5_2);
    assert!(
        errs > 0 && (diags.contains("E7302") || diags.contains("E7306")),
        "p5_2 must fail with E7302/E7306, got errs={errs}: {diags}"
    );

    // f5_2b: `saved` escapes `do { var local = 42; ... }` and is matched -> E7302.
    let f5_2b = r#"effect pause(catch k: builtin.Continuation) -> i32;
fn body(p: *i32) -> #[pause] i32 {
    let a = pause()#;
    a + p.*
}
fn main() -> i32 {
    var saved: ?builtin.Continuation = null;
    do {
        var local = 42i32;
        let _ = body(local.ref)# {
            pause(k) => {
                saved = k;
                0
            },
        };
    };
    saved match { k? => 1, null => 0 }
}
"#;
    let (errs, diags) = check_case(&dir, "f5_2b", f5_2b);
    assert!(
        errs > 0 && (diags.contains("E7302") || diags.contains("E7306")),
        "f5_2b must fail with E7302/E7306, got errs={errs}: {diags}"
    );

    // p5_1: unconsumed `Linear` `Tok` in capturing arm before `resume` -> E7409.
    let p5_1 = r#"effect ask(catch k: builtin.Continuation) -> i32;
struct Tok { id: i32 }
impl Linear for Tok {}
fn body() -> #[ask] i32 { ask()# }
fn main() -> i32 {
    body()# {
        ask(k) => {
            let t = Tok { id: 1 };
            resume 10;
        },
    }
}
"#;
    let (errs, diags) = check_case(&dir, "p5_1", p5_1);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "p5_1 must fail with E7409, got errs={errs}: {diags}"
    );

    // f4_4b: double `resume` in `while` loop -> E7406.
    let f4_4b = r#"effect ask(catch k: builtin.Continuation) -> i32;
fn body() -> #[ask] i32 { ask()# }
fn main() -> i32 {
    body()# {
        ask(k) => {
            var i = 0i32;
            while i < 2 {
                i = i + 1;
                resume i;
            }
            0
        },
    }
}
"#;
    let (errs, diags) = check_case(&dir, "f4_4b", f4_4b);
    assert!(
        errs > 0 && diags.contains("E7406"),
        "f4_4b must fail with E7406, got errs={errs}: {diags}"
    );

    // Valid control: `local` declared BEFORE `saved` outlives `saved` -> passes `check` cleanly.
    let ok_cont = r#"effect pause(catch k: builtin.Continuation) -> i32;
fn body(p: *i32) -> #[pause] i32 {
    let a = pause()#;
    a + p.*
}
fn main() -> i32 {
    let local = 42i32;
    var saved: ?builtin.Continuation = null;
    let _ = body(local.ref)# {
        pause(k) => {
            saved = k;
            0
        },
    };
    saved match { k? => 1, null => 0 }
}
"#;
    let (errs, diags) = check_case(&dir, "ok_cont", ok_cont);
    assert_eq!(
        errs, 0,
        "valid non-escaping Continuation where local outlives saved must pass check, got: {diags}"
    );
}
