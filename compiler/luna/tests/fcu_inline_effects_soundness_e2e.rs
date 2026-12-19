//! End-to-end regression tests for `fcu_iir::inline_effects` soundness fixes:
//! - Issue 0312: `CleanupScope` drops never run on uninitialized later locals on early
//!   `return`, `break`, `continue`, or `resume`.
//! - Issue 0316: `inline_callee` preserves `ErrorResult` wrapping & widening on `return`,
//!   bare `return;`, and fallthrough tails, and `effect_row_contains_decl` unwraps `ErrorResult`.
//! - Issue 0277: embedded pattern expressions (`PatView::Then` / `PatView::Guard`) are walked
//!   and rewritten across all `inline_effects` analyses and transformations.
//! - Issue 0227: generic `op_args` shadowing check distinguishes `emit<i32>` vs `emit<u64>`.
//! - Issue 0228: `UnitCloner` isolates nested `Closure` bodies from enclosing handler-arm drops.
//! - Issue 0229: simultaneous multi-handler elimination prevents sibling handler hijacking.
//! - Issue 0299: wildcard / non-moving handler arms (including guarded/refutable `for` fallbacks)
//!   drop moved `Drop` effect arguments.
//! - Issue 0244: labeled `break`/`continue` out of `for` loops drops remaining iterator elements.

mod common;

use common::{TempDir, shared_cache_dir};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu};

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

fn build_and_run_opt(name: &str, src: &str, opt: OptimizationLevel) -> i32 {
    let tag = match opt {
        OptimizationLevel::O0 => "o0",
        OptimizationLevel::O2 => "o2",
        _ => "ox",
    };
    let dir = TempDir::new(&format!("{name}_{tag}"));
    let src_path = dir.join("main.fl");
    let bin_path = dir.join("app_bin");
    fs::write(&src_path, src).expect("write source");
    let opts = FcuBuildOptions {
        opt_level: opt,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    let _report = build_path_fcu(&src_path, &sysroot_dir(), shared_cache_dir(), &bin_path, opts)
        .unwrap_or_else(|e| panic!("build_path_fcu failed for `{name}` ({tag}):\n{e}"));
    let output = Command::new(&bin_path)
        .output()
        .unwrap_or_else(|e| panic!("failed to run `{name}` ({tag}): {e}"));
    output.status.code().unwrap_or_else(|| {
        panic!(
            "`{name}` ({tag}) terminated by signal: status={:?}, stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[test]
fn issue_0312_inline_effects_never_drops_uninitialized_later_locals() {
    let common_defs = r#"
static var SUM: i32 = 0;

struct SafeRefDrop {
    p: *i32,
}
impl Drop for SafeRefDrop {
    fn drop(*self) {
        unsafe { SUM = SUM + self.p.*.*; }
    }
}

inline effect enum Bail {
    stop() -> i32,
}

inline effect enum Ask {
    get(x: i32) -> i32,
}
"#;
    let src_return = format!(
        "{common_defs}\n{}",
        r#"
^attrs.compilation.inline_never
fn run_uninit_return(before_val: *i32, after_val: *i32) -> i32 {
    let _before = SafeRefDrop { p: before_val };
    let res = (do {
        let _comp_before = SafeRefDrop { p: before_val };
        let v = Bail.stop();
        let never_built = SafeRefDrop { p: after_val };
        v + never_built.p.*
    })# {
        Bail.stop() => {
            return 7;
        },
    };
    res
}

pub fn main() -> i32 {
    let one: i32 = 1;
    let bad: i32 = 100;
    unsafe { SUM = 0; }
    let r1 = run_uninit_return(one.ref, bad.ref);
    let s1 = unsafe { SUM };
    if r1 != 7 or s1 != 2 { return 10 + s1; }
    0
}
"#
    );
    let src_resume = format!(
        "{common_defs}\n{}",
        r#"
^attrs.compilation.inline_never
fn run_arm_resume_uninit(before_val: *i32, after_val: *i32) -> i32 {
    (do {
        Ask.get(5) + 1
    })# {
        Ask.get(v) => {
            let _arm_before = SafeRefDrop { p: before_val };
            if v > 0 {
                resume v + 10;
            }
            let never_built = SafeRefDrop { p: after_val };
            never_built.p.*
        },
    }
}

pub fn main() -> i32 {
    let one: i32 = 1;
    let bad: i32 = 100;
    unsafe { SUM = 0; }
    let r2 = run_arm_resume_uninit(one.ref, bad.ref);
    let s2 = unsafe { SUM };
    if r2 != 16 or s2 != 1 { return 20 + s2; }
    0
}
"#
    );
    let src_break = format!(
        "{common_defs}\n{}",
        r#"
^attrs.compilation.inline_never
fn run_uninit_break(before_val: *i32, after_val: *i32) -> i32 {
    var acc: i32 = 0;
    while true {
        let _loop_before = SafeRefDrop { p: before_val };
        let _ = (do {
            let v = Bail.stop();
            let never_built = SafeRefDrop { p: after_val };
            acc = acc + v + never_built.p.*;
            0
        })# {
            Bail.stop() => {
                acc = 3;
                break;
            },
        };
        let _after_handle = SafeRefDrop { p: after_val };
        break;
    }
    acc
}

pub fn main() -> i32 {
    let one: i32 = 1;
    let bad: i32 = 100;
    unsafe { SUM = 0; }
    let r3 = run_uninit_break(one.ref, bad.ref);
    let s3 = unsafe { SUM };
    if r3 != 3 or s3 != 1 { return 30 + s3; }
    0
}
"#
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0312_ret", &src_return, opt), 0, "ret {opt:?}");
        assert_eq!(build_and_run_opt("issue_0312_res", &src_resume, opt), 0, "res {opt:?}");
        assert_eq!(build_and_run_opt("issue_0312_brk", &src_break, opt), 0, "brk {opt:?}");
    }
}

#[test]
fn issue_0316_inline_callee_preserves_error_result_coercion() {
    let src = r#"
struct Pair {
    a: i64,
    b: i64,
}

enum MyErr {
    Bad(*i32),
    Boom,
}

enum SubErr {
    Tiny,
}

inline effect get_pair() -> Pair;
inline effect get_val() -> i32;

fn helper_pair(p: *i32) -> !MyErr #get_pair Pair {
    let v = get_pair();
    if v.a < 0 {
        return error MyErr.Bad(p);
    }
    return v;
}

fn helper_val() -> !MyErr #get_val i32 {
    let v = get_val();
    if v < 0 {
        return error MyErr.Boom;
    }
    return v;
}

fn helper_tail() -> !MyErr #get_val i32 {
    get_val()
}

fn helper_void_bare_return() -> !MyErr #get_val void {
    let v = get_val();
    if v < 0 {
        return error MyErr.Boom;
    }
    return;
}

fn sub_fail() -> !SubErr i32 {
    return error SubErr.Tiny;
}

fn helper_widen() -> ![MyErr, SubErr] #get_val i32 {
    let v = get_val();
    if v == 0 {
        return sub_fail()!;
    }
    return v;
}

pub fn main() -> i32 {
    let valid: i32 = 7;
    let rp = (helper_pair(valid.ref)! {
        MyErr.Bad(forged) => Pair { a: forged.*.as(i64), b: 0 },
        MyErr.Boom => Pair { a: 99, b: 0 },
    })# {
        get_pair() => Pair { a: 1, b: 0xDEAD_BEEF },
    };
    if rp.a != 1 { return 1; }

    let r1 = (helper_val()! {
        _ => 99,
    })# {
        get_val() => 1,
    };
    if r1 != 1 { return 2; }

    let r42 = (helper_val()! {
        _ => 99,
    })# {
        get_val() => 42,
    };
    if r42 != 42 { return 3; }

    let rt = (helper_tail()! {
        _ => 99,
    })# {
        get_val() => 17,
    };
    if rt != 17 { return 4; }

    let rv = (helper_void_bare_return()! {
        _ => return 5,
    })# {
        get_val() => 1,
    };
    let _ = rv;

    let rw = (helper_widen()! {
        MyErr.Boom => 88,
        MyErr.Bad(_) => 89,
        SubErr.Tiny => 13,
    })# {
        get_val() => 0,
    };
    if rw != 13 { return 6; }

    0
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0316", src, opt), 0, "{opt:?}");
    }
}

#[test]
fn issue_0277_inline_effects_walks_and_rewrites_pattern_exprs() {
    let src = r#"
inline effect ping() -> i32;

struct Track {
    log: *i32,
}
impl Drop for Track {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + 100i32;
    }
}

struct Pair {
    a: u64,
    b: u64,
}

fn effectful_helper() -> #[ping] i32 {
    let v = ping();
    let _ = v match {
        _ and do { return 7i32; true } is _ => 0i32,
    };
    99i32
}

^attrs.compilation.inline_never
fn caller_with_drop(log: *i32) -> i32 {
    let _t = Track { log: log };
    let r: i32 = do {
        let a = effectful_helper();
        a + 35i32
    }# {
        ping() => resume(1i32),
    };
    r
}

^attrs.compilation.inline_never
fn caller_returns_pair() -> Pair {
    let r: i32 = do {
        let a = effectful_helper();
        a + 35i32
    }# {
        ping() => resume(1i32),
    };
    Pair { a: r.as(u64), b: 10u64 }
}

^attrs.compilation.inline_never
fn call_inline_effect_in_then() -> i32 {
    let r: i32 = do {
        if false {
            let _ = ping();
        }
        let out: i32 = 1i32 match {
            _ and do { let x = ping(); x > 0i32 } is _ => 42i32,
        };
        out
    }# {
        ping() => resume(7i32),
    };
    return r;
}

pub fn main() -> i32 {
    var log: i32 = 0i32;
    let r1 = caller_with_drop(log.ref);
    if r1 != 42 or log != 100 { return 1; }

    let p = caller_returns_pair();
    if (p.a + p.b).as(i32) != 52 { return 2; }

    let r3 = call_inline_effect_in_then();
    if r3 != 42 { return 3; }

    0
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0277", src, opt), 0, "{opt:?}");
    }
}

#[test]
fn issue_0227_inline_effects_generic_op_args_shadowing() {
    let src = r#"
inline effect emit(v: T) -> void where T;

^attrs.compilation.inline_never
fn perform_u64() -> #emit<u64> void {
    emit<u64>(1u64)#;
}

inline fn inner_block(f: fn() -> #emit<u64> void) -> #emit<i32> #emit<u64> void {
    f();
    emit<i32>(42)#;
}

inline fn run_inner(f: fn() -> #emit<u64> void) -> #emit<i32> void {
    inner_block(f)# {
        emit<u64>(_) => resume (),
    };
}

pub fn main() -> i32 {
    var got: i32 = 0;
    let fp: fn() -> #emit<u64> void = perform_u64;
    run_inner(fp)# {
        emit<i32>(x) => {
            got = got + x;
            resume ()
        },
    };
    if got == 42 { 0 } else { 99 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0227", src, opt), 0, "{opt:?}");
    }
}

#[test]
fn issue_0228_inline_effects_closure_in_handler_arm_does_not_splice_outer_drops() {
    let src = r#"
use std.collections.Vec;
use std.sync.atomics.{AtomicOrdering, AtomicU64, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

inline effect yield_val(v: i32) -> void;

struct DropCounter { id: i32 }
impl Drop for DropCounter {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst);
    }
}

inline fn producer() -> #yield_val void {
    let _c = DropCounter { id: 2 };
    yield_val(10)#;
}

fn run_with_closure_return() -> i32 {
    let _outer = DropCounter { id: 1 };
    var acc: i32 = 0;
    producer()# {
        yield_val(v) => {
            let f = |x: i32| -> i32 {
                if x > 0 { return x + 1; }
                0
            };
            acc = acc + f(v) + f(v);
            resume ()
        },
    };
    acc
}

fn probe_for_uaf() -> u64 {
    var v = Vec<u64>.new();
    var i: u64 = 0u64;
    while i < 8u64 {
        v.push(42u64);
        i = i + 1u64;
    }

    var observed: u64 = 0u64;
    let items: Array<i32, 2> = [1, 2];
    for x in items {
        let f = |n: i32| -> i32 {
            if n > 0 {
                return n + 1;
            }
            0
        };
        let _ = f(x);
        observed = v.get_ref(0usize) match {
            p? => p.*,
            null => 88u64,
        };
        break;
    }
    observed
}

pub fn main() -> i32 {
    if probe_for_uaf() != 42u64 { return 1; }
    let r = run_with_closure_return();
    let d = DROPS.load(AtomicOrdering.seq_cst);
    if r == 22 and d == 2u64 { 0 } else { d.as(i32) + 10 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0228", src, opt), 0, "{opt:?}");
    }
}

#[test]
fn issue_0229_inline_effects_simultaneous_multi_handler_no_sibling_hijack() {
    let src = r#"
inline effect eff_a() -> void;
inline effect eff_b() -> void;

inline fn body_ab() -> #eff_a #eff_b void {
    eff_a()#;
}

^attrs.compilation.inline_never
fn opaque_b() -> #eff_b void {
    eff_b()#;
}

inline fn inner_handle_ab(out: *i32) -> #eff_b void {
    body_ab()# {
        eff_a() => {
            eff_b()#;
            resume ()
        },
        eff_b() => {
            out.* = out.* + 1;
            resume ()
        },
    };
}

inline fn inner_handle_ba(out: *i32) -> #eff_b void {
    body_ab()# {
        eff_b() => {
            out.* = out.* + 1;
            resume ()
        },
        eff_a() => {
            eff_b()#;
            resume ()
        },
    };
}

fn inner_handle_partial_elim(f: fn() -> #eff_b void, out: *i32) -> #eff_b void {
    (do {
        eff_a()#;
        f();
    })# {
        eff_a() => {
            eff_b()#;
            resume ()
        },
        eff_b() => {
            out.* = out.* + 1;
            resume ()
        },
    };
}

pub fn main() -> i32 {
    var out1: i32 = 0;
    inner_handle_ab(out1.ref)# {
        eff_b() => {
            out1 = out1 + 100;
            resume ()
        },
    };
    if out1 != 100 { return 1; }

    var out2: i32 = 0;
    inner_handle_ba(out2.ref)# {
        eff_b() => {
            out2 = out2 + 100;
            resume ()
        },
    };
    if out2 != 100 { return 2; }

    var out3: i32 = 0;
    let fp: fn() -> #eff_b void = opaque_b;
    inner_handle_partial_elim(fp, out3.ref)# {
        eff_b() => {
            out3 = out3 + 100;
            resume ()
        },
    };
    -- eff_a's arm hits outer (+100), opaque_b hits inner (+1) => 101
    if out3 != 101 { return 3; }

    0
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0229", src, opt), 0, "{opt:?}");
    }
}

#[test]
fn issue_0299_and_0244_wild_handler_and_for_early_exit_drops() {
    let src = r#"
use std.prelude.*;
use std.collections.Vec;

struct Track {
    id: i32,
    log: *i32,
}

impl Drop for Track {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + self.id.*;
    }
}

inline effect send_track(t: Track);
effect send_track_dyn(t: Track);

inline fn produce_track(log: *i32) -> #send_track void {
    send_track(Track { id: 10, log })#;
    send_track(Track { id: 20, log })#;
}

^attrs.compilation.inline_never
fn produce_track_dyn(log: *i32) -> #send_track_dyn void {
    send_track_dyn(Track { id: 5, log })#;
    send_track_dyn(Track { id: 6, log })#;
}

fn test_for_guard_and_refutable(log: *i32) -> void {
    var v = Vec<Track>.new();
    v.push(Track { id: 10, log });
    v.push(Track { id: 20, log });
    for t if t.id == 999 in v {
        let _ = t.id;
    }

    var vp = Vec<Tuple<i32, Track>>.new();
    vp.push((1, Track { id: 3, log }));
    vp.push((2, Track { id: 4, log }));
    for (0, t) in vp {
        let _ = t.id;
    }
}

fn test_labeled_break_and_continue(log: *i32) -> void {
    var i: i32 = 0;
    while:outer i < 1 {
        i = i + 1;
        var v = Vec<Track>.new();
        v.push(Track { id: 10, log });
        v.push(Track { id: 20, log });
        v.push(Track { id: 40, log });
        for item in v {
            if item.id == 10 {
                break outer;
            }
        }
    }
    var j: i32 = 0;
    while:outer2 j < 2 {
        j = j + 1;
        var v = Vec<Track>.new();
        v.push(Track { id: 10, log });
        v.push(Track { id: 20, log });
        for item in v {
            if item.id == 10 {
                continue outer2;
            }
        }
    }
}

pub fn main() -> i32 {
    var drops: i32 = 0;
    test_for_guard_and_refutable(drops.ref);
    if drops != 37 { return 1; }

    drops = 0;
    produce_track(drops.ref)# {
        send_track(_) => {},
    };
    if drops != 30 { return 2; }

    drops = 0;
    produce_track_dyn(drops.ref)# {
        send_track_dyn(_) => {},
    };
    if drops != 11 { return 3; }

    drops = 0;
    test_labeled_break_and_continue(drops.ref);
    -- 10+20+40 = 70 plus 2*(10+20) = 60 => 130
    if drops != 130 { return 4; }

    0
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0299_0244", src, opt), 0, "{opt:?}");
    }
}
