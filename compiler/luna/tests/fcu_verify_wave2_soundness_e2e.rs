//! End-to-end verification soundness regression tests (Wave 2):
//! - Issue 0259: Effect handler diverging arm guard moves & post-resume outer moves (`E7406`/`E7401`)
//! - Issue 0234 / 0263: Depth >= 3 local field move & depth >= 2 rvalue projection (`E7408`/`E7409`)
//! - Issue 0235 / 0262: `AssignPlace` moved-root check & nested conditionally-moved parent (`E7401`/`E7402`)
//! - Issue 0194: `Loop` back-edge `PartialMoved` check (`E7406`) & loop reinit fixed-point (`E7409` / drops)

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
fn issue_0259_effect_handler_diverging_arm_checks_guard_and_pre_resume_moves() {
    let dir = fresh_temp_dir("issue-0259");

    // Repro A: guard moves outer local before a diverging arm body (`return 99u64`).
    let bad_guard_diverge = r#"
struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {}
}

effect ping(n: u64) -> u64;

fn consume_false(t: Track) -> bool {
    let _ = t;
    return false;
}

fn check_guard_diverge() -> u64 {
    let outer = Track { id: 10u64 };
    let _ = do {
        let _ = ping(1u64)#;
        0u64
    }# {
        ping(_n) if consume_false(outer) => return 99u64,
        ping(n) => resume(n),
    };
    let _second = outer;
    0u64
}

fn main() -> i32 {
    let _ = check_guard_diverge();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_guard_diverge", bad_guard_diverge);
    assert!(
        errs > 0 && (diags.contains("E7406") || diags.contains("E7401")),
        "Issue 0259 Repro A must reject guard move before diverging arm, got errs={errs}:\n{diags}"
    );

    // Repro B: arm moves outer local, calls `resume(n)`, then diverges (`return 0u64`).
    let bad_resume_diverge = r#"
struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {}
}

effect ping(n: u64) -> u64;

fn check_resume_then_return() -> u64 {
    let outer = Track { id: 10u64 };
    let _ = do {
        let a = ping(1u64)#;
        let b = ping(2u64)#;
        a + b
    }# {
        ping(n) => {
            let _moved = outer;
            resume(n);
            return 0u64;
        },
    };
    1u64
}

fn main() -> i32 {
    let _ = check_resume_then_return();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_resume_diverge", bad_resume_diverge);
    assert!(
        errs > 0 && diags.contains("E7406"),
        "Issue 0259 Repro B must reject outer move before `resume` + diverging tail, got errs={errs}:\n{diags}"
    );

    // Positive: moving outer local in an aborting arm WITHOUT guard move or `resume`.
    let good_abort_move = r#"
struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {}
}

effect ping(n: u64) -> u64;

fn check_abort_move() -> u64 {
    let outer = Track { id: 10u64 };
    let _ = do {
        let _ = ping(1u64)#;
        0u64
    }# {
        ping(_n) => {
            let _moved = outer;
            return 99u64;
        },
    };
    0u64
}

fn main() -> i32 {
    let _ = check_abort_move();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "good_abort_move", good_abort_move);
    assert_eq!(
        errs, 0,
        "Issue 0259 positive aborting arm without resume must pass, got:\n{diags}"
    );
}

#[test]
fn issue_0234_0263_deep_local_and_rvalue_field_moves_enforce_drop_and_linear() {
    let dir = fresh_temp_dir("issue-0263");

    // Repro A1: depth-3 local field move out of custom-Drop Level3Drop + sibling Track.
    let bad_depth3_drop = r#"
struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {}
}

struct Level3Drop { keep: Track, sibling: Track }
impl Drop for Level3Drop {
    fn drop(*self) -> void {}
}
struct Level2Drop { inner: Level3Drop }
struct Level1Drop { mid: Level2Drop }

fn move_depth3() -> u64 {
    let o = Level1Drop {
        mid: Level2Drop {
            inner: Level3Drop { keep: Track { id: 10u64 }, sibling: Track { id: 20u64 } },
        },
    };
    let k = o.mid.inner.keep;
    let _ = k;
    0u64
}

fn main() -> i32 {
    let _ = move_depth3();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_depth3_drop", bad_depth3_drop);
    assert!(
        errs > 0 && diags.contains("E7408"),
        "Issue 0234/0263 depth-3 custom Drop + sibling must fail E7408, got errs={errs}:\n{diags}"
    );

    // Repro A2: depth-3 local field move with Linear sibling.
    let bad_depth3_linear = r#"
struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {}
}
struct Token { id: i32 }
impl Linear for Token {}

struct Level3Lin { keep: Track, tok: Token }
struct Level2Lin { inner: Level3Lin }
struct Level1Lin { mid: Level2Lin }

fn move_depth3_lin() -> u64 {
    let o = Level1Lin {
        mid: Level2Lin {
            inner: Level3Lin { keep: Track { id: 5u64 }, tok: Token { id: 7 } },
        },
    };
    let k = o.mid.inner.keep;
    let _ = k;
    0u64
}

fn main() -> i32 {
    let _ = move_depth3_lin();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_depth3_linear", bad_depth3_linear);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "Issue 0234/0263 depth-3 Linear sibling must fail E7409, got errs={errs}:\n{diags}"
    );

    // Repro B: depth-2 rvalue temporary projection out of custom-Drop Inner + sibling Track.
    let bad_rvalue_depth2 = r#"
struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {}
}

struct Inner { keep: Track, sibling: Track }
impl Drop for Inner {
    fn drop(*self) -> void {}
}
struct Outer { mid: Inner }

fn make_outer() -> Outer {
    Outer { mid: Inner { keep: Track { id: 10u64 }, sibling: Track { id: 20u64 } } }
}

fn main() -> i32 {
    let k = make_outer().mid.keep;
    let _ = k;
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_rvalue_depth2", bad_rvalue_depth2);
    assert!(
        errs > 0 && diags.contains("E7408"),
        "Issue 0263 depth-2 rvalue projection must fail E7408, got errs={errs}:\n{diags}"
    );

    // Positive: depth-3 move when intermediate levels have no custom Drop and only Copy siblings.
    let good_depth3_copy_siblings = r#"
struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {}
}
struct L3 { keep: Track, tag: u64 }
struct L2 { inner: L3, tag: u64 }
struct L1 { mid: L2, other: Track }

fn main() -> i32 {
    let o = L1 {
        mid: L2 { inner: L3 { keep: Track { id: 1u64 }, tag: 2u64 }, tag: 3u64 },
        other: Track { id: 4u64 },
    };
    let k = o.mid.inner.keep;
    let _ = k;
    0
}
"#;
    let (errs, diags) = check_case(&dir, "good_depth3_copy_siblings", good_depth3_copy_siblings);
    assert_eq!(
        errs, 0,
        "Issue 0263 positive depth-3 move with Copy intermediate siblings must pass, got:\n{diags}"
    );
}

#[test]
fn issue_0235_0262_assign_place_checks_moved_root_and_cond_moved_parent() {
    let dir = fresh_temp_dir("issue-0262");

    // Repro A: nested field assignment into conditionally moved parent field -> E7401.
    let bad_cond_nested = r#"
struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {}
}
struct Inner { header: u64, leaf: Track }
struct Outer { mid: Inner, other: u64 }

fn check_cond(flag: bool) -> i32 {
    var o = Outer {
        mid: Inner { header: 1u64, leaf: Track { id: 10u64 } },
        other: 2u64,
    };
    if flag {
        let _moved = o.mid;
    }
    o.mid.leaf = Track { id: 20u64 };
    0
}

fn main() -> i32 { check_cond(true) }
"#;
    let (errs, diags) = check_case(&dir, "bad_cond_nested", bad_cond_nested);
    assert!(
        errs > 0 && diags.contains("E7401"),
        "Issue 0235/0262 Repro A must fail E7401, got errs={errs}:\n{diags}"
    );

    // Repro B: depth-1 field assignment on completely moved root -> E7402.
    let bad_moved_root_drop = r#"
struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {}
}
struct Pair { a: Track, b: Track }

fn main() -> i32 {
    var p = Pair { a: Track { id: 10u64 }, b: Track { id: 20u64 } };
    let _moved = p;
    p.a = Track { id: 99u64 };
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_moved_root_drop", bad_moved_root_drop);
    assert!(
        errs > 0 && (diags.contains("E7401") || diags.contains("E7402")),
        "Issue 0262 Repro B must fail E7401/E7402, got errs={errs}:\n{diags}"
    );

    // Repro C: depth-1 Linear field assignment on completely moved root -> E7402.
    let bad_moved_root_linear = r#"
struct Token { id: i32 }
impl Linear for Token {}
struct Holder { tok: Token, tag: u64 }

fn consume_holder(h: Holder) -> i32 {
    let Holder { tok, tag } = h;
    let Token { id } = tok;
    id + tag.as(i32)
}

fn main() -> i32 {
    var h = Holder { tok: Token { id: 1 }, tag: 2u64 };
    let r = consume_holder(h);
    h.tok = Token { id: 99 };
    r
}
"#;
    let (errs, diags) = check_case(&dir, "bad_moved_root_linear", bad_moved_root_linear);
    assert!(
        errs > 0 && (diags.contains("E7401") || diags.contains("E7402") || diags.contains("E7409")),
        "Issue 0262 Repro C must fail E7401/E7402/E7409, got errs={errs}:\n{diags}"
    );

    // Positive: reinitializing a depth-1 moved field of a PartialMoved struct remains valid.
    let good_partial_reinit = r#"
struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {}
}
struct Pair { a: Track, b: Track }

fn main() -> i32 {
    var p = Pair { a: Track { id: 10u64 }, b: Track { id: 20u64 } };
    let _a = p.a;
    p.a = Track { id: 30u64 };
    let _all = p;
    0
}
"#;
    let (errs, diags) = check_case(&dir, "good_partial_reinit", good_partial_reinit);
    assert_eq!(
        errs, 0,
        "Issue 0262 positive depth-1 partial reinit must pass, got:\n{diags}"
    );
}

#[test]
fn issue_0194_loop_back_edge_partial_moved_and_reinit_fixed_point() {
    let dir = fresh_temp_dir("issue-0194");

    // Repro 1: moving live field `s.b` of a `PartialMoved` struct inside a loop -> E7406.
    let bad_partial_loop = r#"
struct Track { id: i32 }
impl Drop for Track {
    fn drop(*self) -> void {}
}
struct TrackPair { a: Track, b: Track }

fn main() -> i32 {
    let s = TrackPair { a: Track { id: 1 }, b: Track { id: 2 } };
    let _a = s.a;
    var i: i32 = 0;
    while i < 3 {
        let _b = s.b;
        i = i + 1;
    }
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_partial_loop", bad_partial_loop);
    assert!(
        errs > 0 && diags.contains("E7406"),
        "Issue 0194 Repro 1 must fail E7406, got errs={errs}:\n{diags}"
    );

    // Repro 2a: reinitializing a moved `Linear` local inside a loop without consuming -> E7409.
    let bad_linear_reinit_loop = r#"
struct LinToken { id: i32 }
impl Linear for LinToken {}
fn consume_lin(t: LinToken) -> i32 { let { id } = t; id }

fn main() -> i32 {
    var tok = LinToken { id: 0 };
    let _ = consume_lin(tok);
    var i: i32 = 0;
    while i < 3 {
        if i >= 1 {
            tok = LinToken { id: i };
        }
        i = i + 1;
    }
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_linear_reinit_loop", bad_linear_reinit_loop);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "Issue 0194 Repro 2a (Linear reinit in loop) must fail E7409, got errs={errs}:\n{diags}"
    );

    // Repro 2b (Runtime O0): reinitializing a moved `Drop` local in a loop MUST drop every
    // overwritten value AND the final value at scope exit (`DROPS == 6`, NOT `1`).
    let run_track_reinit_loop = r#"
use std.prelude.*;

static var DROPS: i32 = 0;
struct Track { id: i32 }
impl Drop for Track {
    fn drop(*self) -> void {
        unsafe { DROPS = DROPS + 1; }
    }
}

fn test_track_loop_reinit() -> i32 {
    unsafe { DROPS = 0; };
    do {
        var x = Track { id: 0 };
        let _m = x;
        var i: i32 = 0;
        while i < 6 {
            if i >= 1 {
                x = Track { id: i };
            }
            i = i + 1;
        }
    };
    unsafe { DROPS }
}

fn main() -> i32 {
    test_track_loop_reinit()
}
"#;
    let rc = build_and_run_case(
        &dir,
        "run_track_reinit_loop",
        run_track_reinit_loop,
        OptimizationLevel::O0,
    );
    assert_eq!(
        rc, 6,
        "Issue 0194 Repro 2b: all 6 Track values (initial + 5 loop reinits) must drop (got {rc})"
    );
}

#[test]
fn direct_requests_share_reinstalled_outer_ownership() {
    let dir = fresh_temp_dir("direct-request-owners");
    let src = r#"
struct DropProbe { count: *usize, }

impl Drop for DropProbe {
    fn drop(*self) {
        self.count.*.* += 1usize;
    }
}
effect replace_first() -> void;
effect replace_second() -> void;

fn request_replacements() -> #[replace_first, replace_second] void {
    replace_first()#;
    replace_second()#;
}

pub fn main() -> i32 {
    var original = 0usize;
    var first = 0usize;
    var second = 0usize;
    do {
        var held = DropProbe { count: original.ref }
        let saved = held;
        request_replacements()# {
            replace_first() => do {
                held = DropProbe { count: first.ref }
            },
            replace_second() => do {
                held = DropProbe { count: second.ref }
            },
        }
        return 1i32 while original != 0usize or first != 1usize or second != 0usize;
    }
    return 2i32 while original != 1usize or first != 1usize or second != 1usize;
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O3] {
        let rc = build_and_run_case(&dir, "direct_request_drop", src, opt);
        assert_eq!(rc, 0, "wrong cross-request lifetime at {opt:?}");
    }
}

#[test]
fn closure_parameter_flags_are_live_at_each_invocation() {
    let dir = fresh_temp_dir("closure-drop-owners");
    let src = r#"
use std.prelude.*;

struct Probe { count: *usize }
impl Drop for Probe {
    fn drop(*self) { self.count.*.* += 1usize; }
}

pub fn main() -> i32 {
    var held_drops = 0usize;
    var moved = 0usize;
    var retained = 0usize;
    let count = held_drops.ref;
    let accept = |incoming: Probe, enabled: bool| -> void {
        var held = Probe { count: count }
        if enabled {
            held = incoming;
        }
    }
    accept(Probe { count: moved.ref }, true);
    return 1i32 while held_drops != 1usize or moved != 1usize;
    accept(Probe { count: retained.ref }, false);
    return 2i32 while held_drops != 2usize or retained != 1usize;
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O3] {
        let rc = build_and_run_case(&dir, "closure_parameter_drop", src, opt);
        assert_eq!(rc, 0, "wrong closure argument lifetime at {opt:?}");
    }
}

#[test]
fn loop_back_edges_distinguish_fresh_drop_owners_from_carried_bindings() {
    let dir = fresh_temp_dir("loop-drop-owners");
    let src = r#"
use std.prelude.*;

struct Mark { trace: *i32, tag: i32 }

impl Drop for Mark {
    fn drop(*self) {
        let trace = self.trace.*;
        trace.* = trace.* * 10i32 + self.tag.*;
    }
}

fn fallthrough() -> i32 {
    var trace = 0i32;
    do {
        var best = Mark { trace: trace.ref, tag: 1i32 };
        for i in 1i32..5i32 {
            let candidate = Mark { trace: trace.ref, tag: i + 1i32 }
            if i % 2i32 == 1i32 {
                best = candidate;
            }
        }
    }
    trace
}

fn explicit_continue() -> i32 {
    var trace = 0i32;
    do {
        var best = Mark { trace: trace.ref, tag: 1i32 };
        -- Start moved out. The second installation must clean up the first.
        do { let _initial = best; }
        var i = 0i32;
        while i < 4i32 {
            i += 1i32;
            let candidate = Mark { trace: trace.ref, tag: i + 1i32 }
            if i % 2i32 == 1i32 {
                best = candidate;
            }
            continue;
        }
    }
    trace
}

pub fn main() -> i32 {
    -- Initial best, unused 3, overwritten 2, unused 5, final 4.
    return 1i32 while fallthrough() != 13254i32;
    return 2i32 while explicit_continue() != 13254i32;
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O3] {
        let rc = build_and_run_case(&dir, "fresh_loop_drop", src, opt);
        assert_eq!(
            rc, 0,
            "wrong drop sequence at {opt:?} (1 fallthrough, 2 continue)"
        );
    }
}

#[test]
fn loop_back_edges_reject_unreinitialized_outer_move_on_continue() {
    let dir = fresh_temp_dir("loop-outer-move");
    let src = r#"
struct Mark { tag: i32 }
impl Drop for Mark { fn drop(*self) {} }

pub fn main() -> i32 {
    let outer = Mark { tag: 1i32 }
    var i = 0i32;
    while i < 4i32 {
        i += 1i32;
        let _taken = outer;
        continue;
    }
    0i32
}
"#;
    let (errs, diags) = check_case(&dir, "outer_move_on_continue", src);
    assert!(
        errs > 0 && diags.contains("E7406"),
        "expected E7406, got {diags}"
    );
}

#[test]
fn issue_0192_match_guard_cannot_overwrite_scrutinee_directly_or_via_ptr() {
    let dir = fresh_temp_dir("issue-0192");

    // Vector A: direct overwrite `e = ETrack.b(99)` inside wildcard arm guard -> E7403 / E7303.
    let bad_direct_overwrite = r#"
struct Track { id: i32 }
impl Drop for Track { fn drop(*self) {} }
enum ETrack { a(Track), b(i32) }

fn main() -> i32 {
    var e: ETrack = ETrack.a(Track { id: 10 });
    let r = e match {
        ETrack.a(_) if do { e = ETrack.b(99); false } => 0,
        ETrack.a(t) => t.id + 100,
        ETrack.b(n) => n,
    };
    r
}
"#;
    let (errs, diags) = check_case(&dir, "bad_direct_overwrite", bad_direct_overwrite);
    assert!(
        errs > 0 && (diags.contains("E7403") || diags.contains("E7303")),
        "Issue 0192 Vector A (direct guard overwrite of scrutinee) must fail E7403/E7303, got errs={errs}:\n{diags}"
    );

    // Vector B: overwrite via pointer `overwrite_ptr(e.ref)` inside wildcard arm guard -> E7303.
    let bad_ptr_overwrite = r#"
use std.prelude.*;
use std.mem.Box;

enum EBox { a(Box<i32>), b(i32) }
fn overwrite_ptr(p: *EBox) { p.* = EBox.b(99); }

fn main() -> i32 {
    var e: EBox = EBox.a(Box<i32>.new(12345));
    let r = e match {
        EBox.a(_) if do { overwrite_ptr(e.ref); false } => 0,
        EBox.a(bx) => bx.get(),
        EBox.b(n) => n,
    };
    r
}
"#;
    let (errs, diags) = check_case(&dir, "bad_ptr_overwrite", bad_ptr_overwrite);
    assert!(
        errs > 0 && diags.contains("E7303"),
        "Issue 0192 Vector B (pointer guard overwrite of scrutinee) must fail E7303, got errs={errs}:\n{diags}"
    );
}

#[test]
fn issue_0255_match_guard_cannot_mutate_non_copy_pattern_binding_but_allows_reads() {
    let dir = fresh_temp_dir("issue-0255");

    // Repro A: mutating/reallocating Vec pattern binding via `.ref` in guard -> E7303.
    let bad_vec_mutate_guard = r#"
use std.prelude.*;
use std.collections.Vec;

enum VecEnum { holding(Vec<u64>), empty }

fn push_and_false(v: *Vec<u64>) -> bool {
    v.push(777u64);
    false
}

fn main() -> i32 {
    var v = Vec<u64>.new();
    v.push(11u64);
    let e = VecEnum.holding(v);
    e match {
        VecEnum.holding(inner) if push_and_false(inner.ref) => { let _ = inner; 0 },
        VecEnum.holding(inner2) => inner2.len().as(i32),
        VecEnum.empty => 0,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_vec_mutate_guard", bad_vec_mutate_guard);
    assert!(
        errs > 0 && diags.contains("E7303"),
        "Issue 0255 Repro A (Vec push on pattern binding in guard) must fail E7303, got errs={errs}:\n{diags}"
    );

    // Repro B: overwriting Drop pattern binding via `.ref` in guard -> E7303.
    let bad_overwrite_binding_guard = r#"
struct Track { id: u64 }
impl Drop for Track { fn drop(*self) {} }
enum Two { a(Track), b(u64) }

fn overwrite_and_false(p: *Track) -> bool {
    p.* = Track { id: 0u64 };
    false
}

fn main() -> i32 {
    let e = Two.a(Track { id: 10u64 });
    e match {
        Two.a(t) if overwrite_and_false(t.ref) => { let _ = t; 0 },
        other => { let _ = other; 1 },
    }
}
"#;
    let (errs, diags) = check_case(
        &dir,
        "bad_overwrite_binding_guard",
        bad_overwrite_binding_guard,
    );
    assert!(
        errs > 0 && diags.contains("E7303"),
        "Issue 0255 Repro B (overwrite pattern binding in guard) must fail E7303, got errs={errs}:\n{diags}"
    );

    // Positive: read-only observation (`inner.ref.len()`) on non-Copy pattern binding in guard MUST pass!
    let good_readonly_guard = r#"
use std.prelude.*;
use std.collections.Vec;

enum VecEnum { holding(Vec<u64>), empty }

fn main() -> i32 {
    var v = Vec<u64>.new();
    v.push(11u64);
    let e = VecEnum.holding(v);
    e match {
        VecEnum.holding(inner) if inner.ref.len() > 0usize => { let _ = inner; 1 },
        VecEnum.holding(inner2) => { let _ = inner2; 2 },
        VecEnum.empty => 0,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "good_readonly_guard", good_readonly_guard);
    assert_eq!(
        errs, 0,
        "Issue 0255 positive read-only `inner.ref.len()` guard must pass, got:\n{diags}"
    );
}

#[test]
fn issue_0256_let_pattern_else_diverge_guard_moves_and_unmatched_drop() {
    let dir = fresh_temp_dir("issue-0256");

    // Repro A: non-diverging `else` in `let pat = expr else { ... }` -> error.
    let bad_nondiv_else = r#"
struct Track { id: u64 }
impl Drop for Track { fn drop(*self) {} }
enum Two { a(Track), b(u64) }

fn non_div(e: Two) -> i32 {
    let Two.a(_t) = e else {
        let _ = 1;
    };
    42
}

fn main() -> i32 { non_div(Two.b(99u64)) }
"#;
    let (errs, diags) = check_case(&dir, "bad_nondiv_else", bad_nondiv_else);
    assert!(
        errs > 0,
        "Issue 0256 Repro A (non-diverging `let ... else`) must fail check, got errs={errs}:\n{diags}"
    );

    // Repro B: guard moves outer local before failing into `else` -> E7401.
    let bad_guard_outer_move = r#"
struct Track { id: u64 }
impl Drop for Track { fn drop(*self) {} }
enum One { a(u64), b }

fn consume_false(t: Track) -> bool { let _ = t; false }

fn main() -> i32 {
    let outer = Track { id: 10u64 };
    let e = One.a(1u64);
    let One.a(_n) if consume_false(outer) = e else {
        let _again = outer;
        return 1;
    };
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_guard_outer_move", bad_guard_outer_move);
    assert!(
        errs > 0 && diags.contains("E7401"),
        "Issue 0256 Repro B (outer move in `let` guard used in `else`) must fail E7401, got errs={errs}:\n{diags}"
    );

    // Repro C (Runtime O0): unmatched local scrutinee in `let Two.a(t) = e else { return ... }`
    // and guard-fail `let Two.a(t) if false = e else { return ... }` MUST drop `e` (`7 + 13 = 20`)!
    let run_else_drops_scrut = r#"
static var DROPS: i32 = 0;

struct Track { id: i32 }
impl Drop for Track {
    fn drop(*self) -> void {
        unsafe { DROPS = DROPS + self.id.*; }
    }
}
enum Two { a(Track), b(Track) }

fn run_mismatch() -> i32 {
    let e = Two.b(Track { id: 7 });
    let Two.a(t) = e else { return 1; };
    let _ = t;
    2
}

fn run_guard_fail() -> i32 {
    let e = Two.a(Track { id: 13 });
    let Two.a(t) if false = e else { return 1; };
    let _ = t;
    2
}

fn main() -> i32 {
    unsafe { DROPS = 0; }
    let _ = run_mismatch();
    let d1 = unsafe { DROPS };
    let _ = run_guard_fail();
    let d2 = unsafe { DROPS };
    if d1 == 7 and d2 == 20 { return 0; }
    100 + d1 + d2
}
"#;
    let rc = build_and_run_case(
        &dir,
        "run_else_drops_scrut",
        run_else_drops_scrut,
        OptimizationLevel::O0,
    );
    assert_eq!(
        rc, 0,
        "Issue 0256 Repro C: unmatched and guard-failed `let ... else` locals must drop (got rc={rc})"
    );
}

#[test]
fn issue_0257_computed_then_pattern_rejects_linear_and_owning_drop_intermediates() {
    let dir = fresh_temp_dir("issue-0257");

    // Repro A1: `_ and make_lin() is _` discards Linear -> E7409.
    let bad_then_lin_wild = r#"
struct Lin { x: i32 }
impl Linear for Lin {}
fn make_lin() -> Lin { Lin { x: 42 } }

fn main() -> i32 {
    1 match {
        _ and make_lin() is _ => 42,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_then_lin_wild", bad_then_lin_wild);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "Issue 0257 Repro A1 (`_ and make_lin() is _`) must fail E7409, got errs={errs}:\n{diags}"
    );

    // Repro A2: `_ and make_lin_b() is LinEnum.a(l)` discards Linear on mismatch -> E7409.
    let bad_then_lin_mismatch = r#"
struct Lin { x: i32 }
impl Linear for Lin {}
enum LinEnum { a(Lin), b(Lin) }
fn make_lin_b() -> LinEnum { LinEnum.b(Lin { x: 7 }) }

fn main() -> i32 {
    1 match {
        _ and make_lin_b() is LinEnum.a(l) => { let Lin { x } = l; x },
        _ => 42,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_then_lin_mismatch", bad_then_lin_mismatch);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "Issue 0257 Repro A2 (Linear mismatch in Then pattern) must fail E7409, got errs={errs}:\n{diags}"
    );

    // Repro B: owning Drop intermediate in Then pattern -> E7408.
    let bad_then_drop = r#"
struct Track { id: u64 }
impl Drop for Track { fn drop(*self) {} }
enum Two { a(Track), b(Track) }
fn make_two_b() -> Two { Two.b(Track { id: 7u64 }) }

fn main() -> i32 {
    let x = 1u64;
    x match {
        _ and make_two_b() is Two.a(t) => { let _ = t; 1 },
        _ => 2,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_then_drop", bad_then_drop);
    assert!(
        errs > 0 && diags.contains("E7408"),
        "Issue 0257 Repro B (owning Drop intermediate in Then pattern) must fail E7408, got errs={errs}:\n{diags}"
    );

    // Positive: Copy scalar intermediate in Then pattern remains valid.
    let good_then_copy = r#"
fn double(n: i32) -> i32 { n * 2 }

fn main() -> i32 {
    21 match {
        x and double(x) is 42 => 0,
        _ => 1,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "good_then_copy", good_then_copy);
    assert_eq!(
        errs, 0,
        "Issue 0257 positive Copy Then pattern must pass, got:\n{diags}"
    );
}

#[test]
fn issue_0190_moving_local_allocator_while_runtime_dependent_box_live_fails() {
    let dir = fresh_temp_dir("issue-0190");

    // Negative: moving `arena` while `b: Box<i32, .A = ArenaAllocator, .allocator = arena.ref>` is live -> E7403.
    let bad_move_arena = r#"
use std.prelude.*;
use std.mem.{AllocErr, Box, ArenaAllocator};

fn consume_arena(a: ArenaAllocator) { let _ = a; }

fn test_arena_move() -> !AllocErr i32 {
    var arena = ArenaAllocator.new();
    let b = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(12345)!;
    consume_arena(arena);
    b.get()
}

fn main() -> i32 {
    test_arena_move() match {
        error _ => 1,
        v! => v,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_move_arena", bad_move_arena);
    assert!(
        errs > 0 && diags.contains("E7403"),
        "Issue 0190: moving local allocator while runtime-dependent Box is live must fail E7403, got errs={errs}:\n{diags}"
    );

    // Positive: consuming `b` FIRST releases its env borrow so `consume_arena(arena)` succeeds.
    let good_consume_order = r#"
use std.prelude.*;
use std.mem.{AllocErr, Box, ArenaAllocator};

fn consume_arena(a: ArenaAllocator) { let _ = a; }

fn test_good_order() -> !AllocErr i32 {
    var arena = ArenaAllocator.new();
    let b = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(12345)!;
    let v = b.into_inner();
    consume_arena(arena);
    v
}

fn main() -> i32 {
    test_good_order() match {
        error _ => 1,
        v! => v,
    }
}
"#;
    let (errs, diags) = check_case(&dir, "good_consume_order", good_consume_order);
    assert_eq!(
        errs, 0,
        "Issue 0190 positive: consuming Box before moving local allocator must pass, got:\n{diags}"
    );
}

#[test]
fn issue_0211_box_leak_and_into_raw_preserve_parametric_pointer_provenance() {
    let dir = fresh_temp_dir("issue-0211");

    // Repro 1: returning `Box<*i32>.new(local_x.ref).into_raw()` -> E7306.
    let bad_stack_leak = r#"
use std.prelude.*;
use std.mem.Box;

fn make_dangling_stack() -> *(*i32) {
    var local_x = 12345;
    let b = Box<*i32>.new(local_x.ref);
    b.into_raw()
}

fn main() -> i32 {
    let _ = make_dangling_stack();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_stack_leak", bad_stack_leak);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "Issue 0211 Repro 1 (`Box<*i32>.new(local_x.ref).into_raw()`) must fail E7306, got errs={errs}:\n{diags}"
    );

    // Repro 2: returning `Box<str>.new(s.as_str()).leak()` -> E7306.
    let bad_str_leak = r#"
use std.prelude.*;
use std.mem.Box;
use std.string.String;

fn launder_freed_str() -> *str {
    let s = String.from_str("hello_freed_heap_string");
    let view: str = s.as_str();
    Box<str>.new(view).leak()
}

fn main() -> i32 {
    let _ = launder_freed_str();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_str_leak", bad_str_leak);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "Issue 0211 Repro 2 (`Box<str>.new(s.as_str()).leak()`) must fail E7306, got errs={errs}:\n{diags}"
    );

    // Positive: `Box<i32>.new(42).leak()` has no local provenance and remains valid.
    let good_owned_leak = r#"
use std.prelude.*;
use std.mem.Box;

fn leak_owned() -> *i32 {
    Box<i32>.new(42).leak()
}

fn main() -> i32 {
    let p = leak_owned();
    p.*
}
"#;
    let (errs, diags) = check_case(&dir, "good_owned_leak", good_owned_leak);
    assert_eq!(
        errs, 0,
        "Issue 0211 positive `Box<i32>.new(42).leak()` must pass, got:\n{diags}"
    );
}

#[test]
fn issue_0193_linear_locals_rejected_across_indirect_capturing_effect_calls() {
    let dir = fresh_temp_dir("issue-0193");

    // Vector 1 (direct helper), Vector 2 (fn pointer), Vector 3 (`dyn Trait` method).
    let bad_helper = r#"
struct LinToken { id: i32 }
impl Linear for LinToken {}
fn consume_lin(t: LinToken) -> i32 { let { id } = t; id }
effect bail(catch k: builtin.Continuation) -> i32;
fn do_bail() -> #bail i32 { bail()# }

fn body_helper_bail() -> #bail i32 {
    let tok = LinToken { id: 1 };
    let _ = do_bail();
    consume_lin(tok)
}
fn main() -> i32 {
    body_helper_bail()# { bail(k) => { let _ = k; 10 } }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_helper", bad_helper);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "Issue 0193 Vector 1 (helper `#bail`) must fail E7409, got errs={errs}:\n{diags}"
    );

    let bad_fn_ptr = r#"
struct LinToken { id: i32 }
impl Linear for LinToken {}
fn consume_lin(t: LinToken) -> i32 { let { id } = t; id }
effect bail(catch k: builtin.Continuation) -> i32;
fn do_bail() -> #bail i32 { bail()# }

fn body_closure_bail(f: fn() -> #bail i32) -> #bail i32 {
    let tok = LinToken { id: 2 };
    let _ = f();
    consume_lin(tok)
}
fn main() -> i32 {
    body_closure_bail(do_bail)# { bail(k) => { let _ = k; 20 } }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_fn_ptr", bad_fn_ptr);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "Issue 0193 Vector 2 (fn ptr `#bail`) must fail E7409, got errs={errs}:\n{diags}"
    );

    let bad_dyn_trait = r#"
struct LinToken { id: i32 }
impl Linear for LinToken {}
fn consume_lin(t: LinToken) -> i32 { let { id } = t; id }
effect bail(catch k: builtin.Continuation) -> i32;

trait Bailer {
    fn go(*self) -> #bail i32;
}
struct B {}
impl Bailer for B {
    fn go(*self) -> #bail i32 { bail()# }
}

fn body_dyn_bail(d: *dyn Bailer) -> #bail i32 {
    let tok = LinToken { id: 3 };
    let _ = d.go();
    consume_lin(tok)
}
fn main() -> i32 {
    var b = B {};
    let d: *dyn Bailer = b.ref.dyn(Bailer);
    body_dyn_bail(d)# { bail(k) => { let _ = k; 30 } }
}
"#;
    let (errs, diags) = check_case(&dir, "bad_dyn_trait", bad_dyn_trait);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "Issue 0193 Vector 3 (`dyn Trait` `#bail`) must fail E7409, got errs={errs}:\n{diags}"
    );

    // Positive: `direct_passing` helper while holding a `Linear` local MUST still pass!
    let good_dp = r#"
struct LinToken { id: i32 }
impl Linear for LinToken {}
fn consume_lin(t: LinToken) -> i32 { let { id } = t; id }
^attrs.effects.direct_passing
effect ask() -> i32;
fn read_ask() -> #ask i32 { ask()# }

fn body_dp() -> #ask i32 {
    let tok = LinToken { id: 7 };
    let n = read_ask();
    n + consume_lin(tok)
}
fn main() -> i32 {
    body_dp()# { ask() => 1 }
}
"#;
    let (errs, diags) = check_case(&dir, "good_dp", good_dp);
    assert_eq!(
        errs, 0,
        "Issue 0193 positive `direct_passing` helper with live Linear local must pass, got:\n{diags}"
    );
}

#[test]
fn issue_0185_eq_and_null_cmp_borrow_locals_without_moving_linear_or_dropping_skip() {
    let dir = fresh_temp_dir("issue-0185");

    // Negative: `tok == null` must NOT silently discharge a `Linear` `?LinToken` -> E7409.
    let bad_linear_null_cmp = r#"
struct LinToken {}
impl Linear for LinToken {}

fn test_linear_discharge() -> i32 {
    let tok: ?LinToken = LinToken {};
    if tok == null {
        return 1;
    }
    0
}
fn main() -> i32 { test_linear_discharge() }
"#;
    let (errs, diags) = check_case(&dir, "bad_linear_null_cmp", bad_linear_null_cmp);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "Issue 0185: `tok == null` must not discharge `?LinToken`, expected E7409, got errs={errs}:\n{diags}"
    );

    // Positive + Runtime O0: `o != null` borrows `o: ?Track`, allows occurrence-typed move inside
    // `if o != null`, AND drops `o` at scope exit when not moved (`DROPS == 1`).
    let run_opt_null_cmp_drop = r#"
static var DROPS: i32 = 0;
struct Track { id: i32 }
impl Drop for Track {
    fn drop(*self) -> void {
        unsafe { DROPS = DROPS + 1; }
    }
}

fn test_occ_narrow_use() -> i32 {
    let o: ?Track = Track { id: 7 };
    if o != null {
        let t: Track = o;
        return t.id;
    }
    0
}

fn test_local_ne_null_drop() -> i32 {
    unsafe { DROPS = 0; };
    do {
        let o: ?Track = Track { id: 1 };
        if o != null { let _z = 1; }
    };
    unsafe { DROPS }
}

fn main() -> i32 {
    let r1 = test_occ_narrow_use();
    let d = test_local_ne_null_drop();
    if r1 == 7 and d == 1 { return 0; }
    10 + d
}
"#;
    let rc = build_and_run_case(
        &dir,
        "run_opt_null_cmp_drop",
        run_opt_null_cmp_drop,
        OptimizationLevel::O0,
    );
    assert_eq!(
        rc, 0,
        "Issue 0185: `o != null` must preserve `o` for occurrence narrowing and scope-exit drop (got rc={rc})"
    );
}

#[test]
fn issue_0191_box_leak_and_into_raw_enforce_local_allocator_reachability() {
    let dir = fresh_temp_dir("issue-0191");

    // Negative 1: `Box.leak()` backed by local `ArenaAllocator` escaping function -> E7306.
    let bad_arena_leak = r#"
use std.prelude.*;
use std.mem.{AllocErr, ArenaAllocator, Box};

fn escape_arena_leak() -> !AllocErr *i32 {
    var arena = ArenaAllocator.new();
    let b = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(12345)!;
    b.leak()
}

fn main() -> i32 {
    let _ = escape_arena_leak();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_arena_leak", bad_arena_leak);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "Issue 0191: Box.leak() on local ArenaAllocator must fail E7306, got errs={errs}:\n{diags}"
    );

    // Negative 2: `Box.into_raw()` backed by local `ArenaAllocator` escaping function -> E7306.
    let bad_arena_into_raw = r#"
use std.prelude.*;
use std.mem.{AllocErr, ArenaAllocator, Box};

fn escape_arena_into_raw() -> !AllocErr *i32 {
    var arena = ArenaAllocator.new();
    let b = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(12345)!;
    b.into_raw()
}

fn main() -> i32 {
    let _ = escape_arena_into_raw();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_arena_into_raw", bad_arena_into_raw);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "Issue 0191: Box.into_raw() on local ArenaAllocator must fail E7306, got errs={errs}:\n{diags}"
    );

    // Positive: `Box.leak()` on `DefaultAllocator` escapes AND remains writable (`p.* = 99`).
    let good_default_leak_write = r#"
use std.prelude.*;
use std.mem.Box;

fn leak_global_box() -> *i32 {
    Box<i32>.new(42).leak()
}

fn main() -> i32 {
    let p = leak_global_box();
    p.* = 99;
    p.*
}
"#;
    let (errs, diags) = check_case(&dir, "good_default_leak_write", good_default_leak_write);
    assert_eq!(
        errs, 0,
        "Issue 0191 positive: DefaultAllocator Box.leak() must escape and stay writable, got:\n{diags}"
    );
}

#[test]
fn dr_0015_volatile_p0_purity_and_no_safe_field_ptr_escape() {
    let dir = fresh_temp_dir("dr-0015");

    // Negative 1: `pure fn` reading/writing `^attrs.mem.volatile` field -> E7501.
    let bad_pure_vol_field = r#"
struct Regs {
    ^attrs.mem.volatile
    status: u32,
    normal: u32,
}

pure fn read_mmio(r: *Regs) -> u32 {
    r.status.*
}

fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_pure_vol_field", bad_pure_vol_field);
    assert!(
        errs > 0 && diags.contains("E7501"),
        "DR-0015: pure fn reading volatile field must fail E7501, got errs={errs}:\n{diags}"
    );

    // Negative 2: `pure fn` dereferencing/overwriting `*VolatileNewtype` or local `VolatileNewtype` -> E7501.
    let bad_pure_vol_newtype = r#"
^attrs.mem.volatile
newtype Reg32 = u32;
derive Clone, Copy for Reg32;

pure fn touch_reg(p: *Reg32) -> u32 {
    let v = p.*;
    v.as(u32)
}

fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_pure_vol_newtype", bad_pure_vol_newtype);
    assert!(
        errs > 0 && diags.contains("E7501"),
        "DR-0015: pure fn reading *VolatileNewtype must fail E7501, got errs={errs}:\n{diags}"
    );

    // Negative 3 (DR-0015 Option A): safe escaping non-volatile `*u32` from `^attrs.mem.volatile` field -> rejected.
    let bad_escape_vol_field_ptr = r#"
struct Regs {
    ^attrs.mem.volatile
    status: u32,
    normal: u32,
}

fn leak_mmio_ptr(r: *Regs) -> &r *u32 {
    r.status
}

fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_escape_vol_field_ptr", bad_escape_vol_field_ptr);
    assert!(
        errs > 0 && (diags.contains("E2263") || diags.contains("E73")),
        "DR-0015 Option A: safe non-volatile `*u32` from volatile field must fail E2263/E73xx, got errs={errs}:\n{diags}"
    );

    // Positive: direct volatile read/write in non-pure fn, `*VolatileNewtype` projection, and
    // pure read of non-volatile sibling field MUST all pass.
    let good_volatile = r#"
^attrs.mem.volatile
newtype Reg32 = u32;
derive Clone, Copy for Reg32;

struct Regs {
    ^attrs.mem.volatile
    status: u32,
    reg: Reg32,
    normal: u32,
}

fn rw_direct(r: *Regs) -> u32 {
    r.status.* = 1u32;
    r.status.*
}

fn borrow_vol_newtype(r: *Regs) -> &r *Reg32 {
    r.reg
}

pure fn read_normal() -> u32 {
    let r = Regs { status: 0u32, reg: Reg32(5u32), normal: 7u32 };
    r.normal
}

fn main() -> i32 {
    var r = Regs { status: 0u32, reg: Reg32(5u32), normal: 7u32 };
    let _ = rw_direct(r.ref);
    let p = borrow_vol_newtype(r.ref);
    let _ = p.*;
    read_normal().as(i32)
}
"#;
    let (errs, diags) = check_case(&dir, "good_volatile", good_volatile);
    assert_eq!(
        errs, 0,
        "DR-0015 positive direct volatile access, *VolatileNewtype, and sibling pure read must pass, got:\n{diags}"
    );
}

#[test]
fn dr_0013_issue_0120_blanket_impl_does_not_leak_purity_or_memory_none() {
    let dir = fresh_temp_dir("dr-0013");

    // Negative: `pure fn` calling generic `T.as(Act).run()` must fail E7501 even if the
    // overridable blanket impl is `pure` (because trait `Act.run` is not `pure`).
    let bad_pure_blanket = r#"
trait Act {
    fn run() -> i32;
}
impl Act for T where T {
    pure fn run() -> i32 { 1 }
}

pure fn call_act() -> i32 where T {
    T.as(Act).run()
}

fn main() -> i32 { call_act<i32>() }
"#;
    let (errs, diags) = check_case(&dir, "bad_pure_blanket", bad_pure_blanket);
    assert!(
        errs > 0 && diags.contains("E7501"),
        "DR-0013: pure fn calling non-pure trait method with pure blanket impl must fail E7501, got errs={errs}:\n{diags}"
    );

    // Runtime O0 & O2 (#0120 Repro A1): specialized impl atomic write MUST NOT be deleted at O2.
    let run_spec_atomic = r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
static COUNTER: AtomicU64 = static_atomic_u64(0u64);

trait Act {
    fn run() -> i32;
}
impl Act for T where T {
    fn run() -> i32 { 1 }
}
impl Act for u64 {
    fn run() -> i32 {
        let _ = COUNTER.fetch_add(41u64, AtomicOrdering.relaxed);
        1
    }
}

fn call_act() -> i32 where T {
    T.as(Act).run()
}

fn wrapper() -> i32 {
    let _ = call_act<u64>();
    1
}

fn main() -> i32 {
    let a = wrapper();
    let c = COUNTER.load(AtomicOrdering.relaxed).as(i32);
    a + c
}
"#;
    let rc_o0 = build_and_run_case(
        &dir,
        "run_spec_atomic",
        run_spec_atomic,
        OptimizationLevel::O0,
    );
    assert_eq!(rc_o0, 42, "DR-0013 (#0120) O0 expected 42, got {rc_o0}");
    let rc_o2 = build_and_run_case(
        &dir,
        "run_spec_atomic",
        run_spec_atomic,
        OptimizationLevel::O2,
    );
    assert_eq!(rc_o2, 42, "DR-0013 (#0120) O2 expected 42, got {rc_o2}");
}

#[test]
fn dr_0018_stack_pool_acquire_stack_reachability_enforced() {
    let dir = fresh_temp_dir("dr-0018");

    // Negative 1: escaping `StackSlot` out of local `GuardedStackPool`'s function -> E7306.
    let bad_escape_slot = r#"
use std.runtime.{GuardedStackPool, StackPool, StackPoolErr, StackSlot};

fn escape_slot() -> !StackPoolErr StackSlot {
    var pool = GuardedStackPool.new(65536usize)!;
    pool.ref.as(StackPool).acquire_stack(4096usize)
}

fn main() -> i32 {
    let _ = escape_slot();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_escape_slot", bad_escape_slot);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "DR-0018: escaping StackSlot past local GuardedStackPool must fail E7306, got errs={errs}:\n{diags}"
    );

    // Negative 2: using `StackSlot` after inner-block `GuardedStackPool` drops -> E7302.
    let bad_block_uaf_slot = r#"
use std.runtime.{GuardedStackPool, StackPool, StackPoolErr, StackSlot};

fn use_after_pool_drop() -> !StackPoolErr usize {
    var escaped: ?StackSlot = null;
    do {
        var pool = GuardedStackPool.new(65536usize)!;
        let slot = pool.ref.as(StackPool).acquire_stack(4096usize)!;
        escaped = slot;
    };
    escaped match {
        s? => s.base_addr(),
        null => 0usize,
    }
}

fn main() -> i32 {
    let _ = use_after_pool_drop();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "bad_block_uaf_slot", bad_block_uaf_slot);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "DR-0018: using StackSlot after GuardedStackPool drops must fail E7302, got errs={errs}:\n{diags}"
    );

    // Negative 3: public wrapper returning acquired `StackSlot` without declaring `&p` -> E7304.
    let bad_undeclared_wrapper = r#"
use std.runtime.{StackPool, StackPoolErr, StackSlot};

pub fn wrap_bad(p: *P) -> !StackPoolErr StackSlot
where
    P: Type,
    requires P :- StackPool,
{
    p.as(StackPool).acquire_stack(4096usize)
}

fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_undeclared_wrapper", bad_undeclared_wrapper);
    assert!(
        errs > 0 && diags.contains("E7304"),
        "DR-0018: wrapper returning StackSlot without `&p` must fail E7304, got errs={errs}:\n{diags}"
    );

    // Positive: declaring `&p` on wrapper and acquiring/using/releasing two slots while pool lives.
    let good_pool_usage = r#"
use std.runtime.{GuardedStackPool, StackPool, StackPoolErr, StackSlot};

pub fn wrap_ok(p: *P) -> &p !StackPoolErr StackSlot
where
    P: Type,
    requires P :- StackPool,
{
    p.as(StackPool).acquire_stack(4096usize)
}

fn use_two_slots() -> !StackPoolErr usize {
    var pool = GuardedStackPool.new(65536usize)!;
    let s1 = wrap_ok(pool.ref)!;
    let s2 = wrap_ok(pool.ref)!;
    let total = s1.size_bytes() + s2.size_bytes();
    unsafe {
        pool.ref.as(StackPool).release_stack(s2);
        pool.ref.as(StackPool).release_stack(s1);
    }
    total
}

fn main() -> i32 {
    let _ = use_two_slots();
    0
}
"#;
    let (errs, diags) = check_case(&dir, "good_pool_usage", good_pool_usage);
    assert_eq!(
        errs, 0,
        "DR-0018 positive: `&p` wrapper and acquiring/using/releasing two slots while pool lives must pass, got:\n{diags}"
    );
}

#[test]
fn trait_static_view_override_and_nested_kill_depth_soundness() {
    let dir = TempDir::new("luna_trait_view_and_nested_kill");

    let mk_alloc = |view_override: &str| {
        format!(
            r#"
use std.sync.atomics.{{AtomicU64, AtomicOrdering, static_atomic_u64}};
use std.mem.{{Allocator, AllocErr, DefaultAllocator, Layout, RawBlock}};

static DEALLOCS: AtomicU64 = static_atomic_u64(0u64);
static OTHER: AtomicU64 = static_atomic_u64(0u64);

struct TrackAlloc {{}}
unsafe impl Allocator for TrackAlloc {{
    {view_override}
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {{
        DefaultAllocator.default.allocate(layout)
    }}
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {{
        DefaultAllocator.default.allocate_zeroed(layout)
    }}
    unsafe fn deallocate(*self, block: RawBlock) {{
        let _ = DEALLOCS.fetch_add(1u64, AtomicOrdering.seq_cst);
        unsafe {{ DefaultAllocator.default.deallocate(block); }}
    }}
    unsafe fn reallocate(*self, block: RawBlock, layout: Layout) -> !AllocErr RawBlock {{
        unsafe {{ DefaultAllocator.default.reallocate(block, layout) }}
    }}
}}

fn main() -> i32 {{ 0 }}
"#
        )
    };

    // Positive 1: `spec fn alloc_state_view(*self) -> MemoryView { DEALLOCS'cell }` covers DEALLOCS.
    let (errs, diags) = check_case(
        &dir,
        "alloc_view_static_cell",
        &mk_alloc("spec fn alloc_state_view(*self) -> MemoryView { DEALLOCS'cell }"),
    );
    assert_eq!(
        errs, 0,
        "alloc_state_view returning DEALLOCS'cell must allow DEALLOCS.fetch_add, got:\n{diags}"
    );

    // Positive 2: `union_view(self, DEALLOCS'cell)` covers both `self` and `DEALLOCS`.
    let (errs, diags) = check_case(
        &dir,
        "alloc_view_union",
        &mk_alloc(
            "spec fn alloc_state_view(*self) -> MemoryView { union_view(self, DEALLOCS'cell) }",
        ),
    );
    assert_eq!(
        errs, 0,
        "alloc_state_view returning union_view(self, DEALLOCS'cell) must pass, got:\n{diags}"
    );

    // Positive 3: `.global` root view covers `DEALLOCS`.
    let (errs, diags) = check_case(
        &dir,
        "alloc_view_global_root",
        &mk_alloc("spec fn alloc_state_view(*self) -> MemoryView { .global }"),
    );
    assert_eq!(
        errs, 0,
        "alloc_state_view returning .global must allow DEALLOCS.fetch_add, got:\n{diags}"
    );

    // Negative 1: omitting `alloc_state_view` (defaults to `self`) must still emit E7308.
    let (errs, diags) = check_case(&dir, "alloc_view_missing", &mk_alloc(""));
    assert!(
        errs > 0 && diags.contains("E7308"),
        "omitting alloc_state_view while mutating DEALLOCS must fail E7308, got errs={errs}:\n{diags}"
    );

    // Negative 2: declaring a different static `OTHER'cell` must still emit E7308.
    let (errs, diags) = check_case(
        &dir,
        "alloc_view_wrong_static",
        &mk_alloc("spec fn alloc_state_view(*self) -> MemoryView { OTHER'cell }"),
    );
    assert!(
        errs > 0 && diags.contains("E7308"),
        "alloc_state_view returning OTHER'cell while mutating DEALLOCS must fail E7308, got errs={errs}:\n{diags}"
    );

    // Negative 3: element-value kill `Vec<Box<i32>>.clear()` (`kill(self.sub_view(..))`) destroys
    // the boxed element and must invalidate the depth-2 borrowed pointee -> E7302.
    let vec_clear_uaf = r#"
use std.collections.Vec;
use std.mem.Box;

fn main() -> i32 {
    var v = Vec<Box<i32>>.new();
    v.push(Box<i32>.new(42));
    let elem_p? = v.get_ref(0usize) else { return 1; };
    let inner_p: *i32 = elem_p.as_ptr();
    v.clear();
    inner_p.*
}
"#;
    let (errs, diags) = check_case(&dir, "vec_clear_nested_uaf", vec_clear_uaf);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "Vec<Box<i32>>.clear must invalidate depth-2 inner_p with E7302, got errs={errs}:\n{diags}"
    );

    // Positive 4: allocation-only kill `Vec.push` reallocation (`kill(self.buffer())`) moves
    // elements; a depth-2 pointee view into a boxed element survives
    // (`docs/resource-management/memory-effects.md`).
    let vec_push_keeps_nested = r#"
use std.collections.Vec;
use std.mem.Box;

fn main() -> i32 {
    var v = Vec<Box<i32>>.new();
    v.push(Box<i32>.new(42));
    let elem_p? = v.get_ref(0usize) else { return 1; };
    let inner_p: *i32 = elem_p.as_ptr();
    v.push(Box<i32>.new(7));
    inner_p.*
}
"#;
    let (errs, diags) = check_case(&dir, "vec_push_keeps_nested", vec_push_keeps_nested);
    assert_eq!(
        errs, 0,
        "Vec.push reallocation must not invalidate depth-2 boxed pointee views, got:\n{diags}"
    );
}

#[test]
fn dr_0016_issue_0182_static_purity_and_interprocedural_readonly_soundness() {
    let dir = TempDir::new("luna_dr0016_0182");

    // Negative 1: `pure fn` reading `static var G` (via `unsafe`) must fail E7501.
    let bad_pure_static_var = r#"
static var G: i32 = 10;

pure fn read_g_pure() -> i32 {
    unsafe { G }
}

fn main() -> i32 { read_g_pure() }
"#;
    let (errs, diags) = check_case(&dir, "bad_pure_static_var", bad_pure_static_var);
    assert!(
        errs > 0 && diags.contains("E7501"),
        "DR-0016 / #0182: pure fn reading static var must fail E7501, got errs={errs}:\n{diags}"
    );

    // Negative 2: `pure fn` calling helper reading `static var G` must fail E7501.
    let bad_pure_helper_static_var = r#"
static var G: i32 = 10;

fn read_g() -> i32 { unsafe { G } }

pure fn caller_pure() -> i32 { read_g() }

fn main() -> i32 { caller_pure() }
"#;
    let (errs, diags) = check_case(
        &dir,
        "bad_pure_helper_static_var",
        bad_pure_helper_static_var,
    );
    assert!(
        errs > 0 && diags.contains("E7501"),
        "DR-0016 / #0182: pure fn calling helper reading static var must fail E7501, got errs={errs}:\n{diags}"
    );

    // Negative 3: `pure fn` reading interior-mutable `static C: AtomicU64` must fail E7501.
    let bad_pure_atomic = r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static C: AtomicU64 = static_atomic_u64(1u64);

pure fn read_atomic_pure() -> u64 {
    C.load(AtomicOrdering.relaxed)
}

fn main() -> i32 { read_atomic_pure().as(i32) }
"#;
    let (errs, diags) = check_case(&dir, "bad_pure_atomic", bad_pure_atomic);
    assert!(
        errs > 0 && diags.contains("E7501"),
        "DR-0016 / #0182: pure fn reading interior-mutable AtomicU64 static must fail E7501, got errs={errs}:\n{diags}"
    );

    // Negative 4: interprocedural mutable write `smash(IMM.ref)` on immutable `static` -> E7305.
    let bad_interproc_write = r#"
static IMM: i32 = 10;

fn smash(p: *i32) {
    p.* = 42;
}

fn main() -> i32 {
    smash(IMM.ref);
    IMM
}
"#;
    let (errs, diags) = check_case(&dir, "bad_interproc_write", bad_interproc_write);
    assert!(
        errs > 0 && diags.contains("E7305"),
        "DR-0016 / #0182: interprocedural write via IMM.ref must fail E7305, got errs={errs}:\n{diags}"
    );

    // Negative 5: interprocedural element write on immutable `Array` `static` -> E7305.
    let bad_interproc_array_write = r#"
static ARR: Array<i32, 2> = [1, 2];

fn smash(p: *i32) {
    p.* = 99;
}

fn main() -> i32 {
    let q = ARR.ref[0usize];
    smash(q);
    ARR[0usize].*
}
"#;
    let (errs, diags) = check_case(&dir, "bad_interproc_array_write", bad_interproc_array_write);
    assert!(
        errs > 0 && diags.contains("E7305"),
        "DR-0016 / #0182: interprocedural element write on immutable array static must fail E7305, got errs={errs}:\n{diags}"
    );

    // Negative 6: laundering `IMM.ref` through a helper `get_imm()` into `smash(...)` -> E7305.
    let bad_laundered_write = r#"
static IMM: i32 = 10;

fn get_imm() -> *i32 { IMM.ref }

fn smash(p: *i32) { p.* = 42; }

fn main() -> i32 {
    smash(get_imm());
    IMM
}
"#;
    let (errs, diags) = check_case(&dir, "bad_laundered_write", bad_laundered_write);
    assert!(
        errs > 0 && diags.contains("E7305"),
        "DR-0016 / #0182: laundered immutable static write via helper must fail E7305, got errs={errs}:\n{diags}"
    );

    // Negative 7: without an interior-mutability marker, user nominals fail closed in `pure fn` -> E7501.
    let bad_pure_nominal = r#"
struct UserCell { val: i32 }
unsafe impl std.sync.Sync for UserCell {}

static CELL: UserCell = UserCell { val: 7 };

pure fn read_cell_pure() -> i32 {
    CELL.val
}

fn main() -> i32 { read_cell_pure() }
"#;
    let (errs, diags) = check_case(&dir, "bad_pure_nominal", bad_pure_nominal);
    assert!(
        errs > 0 && diags.contains("E7501"),
        "DR-0016 / #0182: pure fn reading nominal static must fail closed with E7501, got errs={errs}:\n{diags}"
    );

    // Positive + O0/O2 native run:
    // - `pure fn` reading pure immutable `static` (scalar + `Array` + `Tuple`) succeeds;
    // - interior-mutable `static C: AtomicU64` mutates safely in non-pure fn;
    // - `static var V` mutates inside `unsafe { ... }`.
    let good_dr0016 = r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static K: i32 = 12;
static LUT: Array<u8, 4> = [1u8, 2u8, 3u8, 4u8];
static P: Tuple<i32, i32> = (10, 20);
static C: AtomicU64 = static_atomic_u64(0u64);
static var V: i32 = 0;

pure fn pure_sum() -> i32 {
    let _lut = LUT;
    let (pa, pb) = P;
    K + pa + pb
}

fn smash(p: *i32) {
    p.* = p.* + 5;
}

fn main() -> i32 {
    let s = pure_sum();
    let _ = C.fetch_add(7u64, AtomicOrdering.seq_cst);
    let c = C.load(AtomicOrdering.seq_cst).as(i32);
    unsafe {
        V = 1;
        smash(V.ref);
    }
    let v = unsafe { V };
    if s == 42 and c == 7 and v == 6 {
        return 0;
    }
    1
}
"#;
    let (errs, diags) = check_case(&dir, "good_dr0016", good_dr0016);
    assert_eq!(
        errs, 0,
        "DR-0016 positive: pure immutable static reads + AtomicU64 + unsafe static var must pass, got:\n{diags}"
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let rc = build_and_run_case(&dir, "good_dr0016", good_dr0016, opt);
        assert_eq!(
            rc, 0,
            "DR-0016 positive runtime ({opt:?}) expected exit 0, got {rc}"
        );
    }
}

#[test]
fn dr_0016_ground_static_array_indexing_preserves_impl_readonly_outcomes() {
    let dir = TempDir::new("luna_dr0016_static_array_index");

    // Positive + O0/O2 native run:
    // Ground indexing `LUT[i]` and 2D `LUT2D[r][c]` on immutable `static Array`s resolves to
    // `impl Index<usize> for Array<T, N>::index` (`where outcomes read(self)`), so verification
    // must NOT downgrade it to the unannotated `Index.index` trait declaration or emit E7305.
    let good_static_index = r#"
static LUT: Array<i32, 4> = [10, 20, 30, 40];
static LUT2D: Array<Array<u8, 4>, 2> = [
    [1u8, 2u8, 3u8, 4u8],
    [5u8, 6u8, 7u8, 8u8],
];

fn lookup_1d(i: usize) -> i32 {
    LUT[i].*
}

fn lookup_2d(r: usize, c: usize) -> u8 {
    LUT2D[r][c].*
}

fn main() -> i32 {
    let a = lookup_1d(2usize);
    let b = lookup_2d(1usize, 3usize).as(i32);
    if a == 30 and b == 8 {
        return 0;
    }
    1
}
"#;
    let (errs, diags) = check_case(&dir, "good_static_index", good_static_index);
    assert_eq!(
        errs, 0,
        "DR-0016: ground 1D/2D indexing on immutable static Array must pass without E7305, got:\n{diags}"
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let rc = build_and_run_case(&dir, "good_static_index", good_static_index, opt);
        assert_eq!(
            rc, 0,
            "DR-0016 ground static array index runtime ({opt:?}) expected exit 0, got {rc}"
        );
    }

    // Negative 1: an unannotated generic trait impl method (lacking `where outcomes read(self)`)
    // called on an immutable `static` MUST still fail E7305 (interface-only contract, no private
    // body summary inlining).
    let bad_unannotated_impl = r#"
static LUT: Array<i32, 4> = [10, 20, 30, 40];

trait Probe {
    fn touch(*self) -> i32;
}

impl Probe for Array<T, N> where T, N: usize {
    fn touch(*self) -> i32 { 1 }
}

fn main() -> i32 {
    LUT.touch()
}
"#;
    let (errs, diags) = check_case(&dir, "bad_unannotated_impl", bad_unannotated_impl);
    assert!(
        errs > 0 && diags.contains("E7305"),
        "DR-0016: unannotated generic trait impl method on immutable static must still fail E7305, got errs={errs}:\n{diags}"
    );

    // Negative 2: writing through the pointer returned by `LUT[i]` on an immutable `static`
    // MUST still fail E7305 (return reachability still tracks back to `LUT`).
    let bad_write_via_index = r#"
static LUT: Array<i32, 4> = [10, 20, 30, 40];

fn main() -> i32 {
    let p = LUT[1usize];
    p.* = 99;
    LUT[1usize].*
}
"#;
    let (errs, diags) = check_case(&dir, "bad_write_via_index", bad_write_via_index);
    assert!(
        errs > 0 && diags.contains("E7305"),
        "DR-0016: mutating through pointer returned by LUT[i] must still fail E7305, got errs={errs}:\n{diags}"
    );
}

#[test]
fn issue_0423_empty_carried_record_and_noncapturing_closure_separation() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let dir = TempDir::new("luna_issue_0423_empty_carried");

    // Positive 1 (repro.fl + parameter forwarding + nested enum/phantom/array/tuple):
    let good_records = r#"
use std.collections.Vec;

struct Item {
    index: u32,
}

struct Idx where Tag {
    raw: u32,
}

struct DefTag {}

struct Meta {
    bits: u8,
    range: Tuple<u32, u32>,
}

enum Definition {
    empty,
    coded(Idx<DefTag>, ?Meta, Array<u8, 2>),
}

fn accept_item(p: *Vec<Item>, value: Item)
where
    requires separated(p.buffer(), value'reach),
{}

fn accept_def(p: *Vec<Definition>, value: Definition)
where
    requires separated(p.buffer(), value'reach),
{}

pub fn store_local(p: *Vec<Item>, n: u32) {
    let value = Item { index: n };
    accept_item(p, value);
}

pub fn store_param(p: *Vec<Item>, value: Item) {
    accept_item(p, value);
}

pub fn store_def(p: *Vec<Definition>, def: Definition) {
    accept_def(p, def);
}

fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "good_records", good_records);
    assert_eq!(
        errs, 0,
        "Issue 0423: non-carrying struct/enum/phantom/tuple/array records must satisfy separated(..., value'reach), got:\n{diags}"
    );

    // Positive 2 (closure.fl + plain fn item + let-bound non-capturing closure):
    let good_closure = r#"
fn accept(p: *i32, f: %c fn(i32) -> i32)
where
    c: Type.vars.Closure,
    requires separated(p, f'reach),
{}

fn inc(n: i32) -> i32 { n + 1i32 }

pub fn store(p: *i32) {
    accept(p, |n: i32| n + 1i32);
    let cb = |n: i32| n + 2i32;
    accept(p, cb);
    accept(p, inc);
}

fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "good_closure", good_closure);
    assert_eq!(
        errs, 0,
        "Issue 0423: non-capturing closure and plain fn must satisfy separated(p, f'reach), got:\n{diags}"
    );

    // Positive 3 (stm.fl O0 & O2 runtime -> exit 42):
    let good_stm = r#"
use std.sync.stm.{StmErr, TVar, Tx, atomically};

pub fn main() -> i32 {
    var cell = TVar<i32>.new(20i32);
    let p = cell.ref;
    atomically(
        |tx: *Tx| -> !StmErr i32 {
            p.modify(tx, |n: i32| n + 1i32)!;
            tx.modify(p, |n: i32| n * 2i32)!;
            p.read(tx)!
        },
    )
}
"#;
    let (errs, diags) = check_case(&dir, "good_stm", good_stm);
    assert_eq!(
        errs, 0,
        "Issue 0423 (stm.fl): TVar/Tx modify with non-capturing closure must pass, got:\n{diags}"
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let rc = build_and_run_case(&dir, "good_stm", good_stm, opt);
        assert_eq!(
            rc, 42,
            "Issue 0423 (stm.fl) runtime ({opt:?}) expected exit 42, got {rc}"
        );
    }

    // Negative 1 (alias.fl): closure capturing `p` MUST fail E7307.
    let bad_alias_closure = r#"
fn accept(p: *i32, f: %c fn(i32) -> i32)
where
    c: Type.vars.Closure,
    requires separated(p, f'reach),
{}

pub fn store(p: *i32) {
    accept(p, |n: i32| n + p.*);
}

fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_alias_closure", bad_alias_closure);
    assert!(
        errs > 0 && diags.contains("E7307"),
        "Issue 0423 (alias.fl): capturing closure aliasing `p` must fail E7307, got errs={errs}:\n{diags}"
    );

    // Negative 2: struct carrying a pointer field MUST still fail E7307.
    let bad_ptr_record = r#"
use std.collections.Vec;

struct Carrying {
    ptr: *i32,
}

fn accept(p: *Vec<Carrying>, value: Carrying)
where
    requires separated(p.buffer(), value'reach),
{}

pub fn store(p: *Vec<Carrying>, value: Carrying) {
    accept(p, value);
}

fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_ptr_record", bad_ptr_record);
    assert!(
        errs > 0 && diags.contains("E7307"),
        "Issue 0423: struct carrying pointer field must fail closed with E7307, got errs={errs}:\n{diags}"
    );

    // Negative 3: generic `T` and opaque closure parameter `%c fn(i32) -> i32` MUST still fail E7307.
    let bad_opaque_generic = r#"
fn accept(p: *i32, f: %c fn(i32) -> i32)
where
    c: Type.vars.Closure,
    requires separated(p, f'reach),
{}

pub fn forward(p: *i32, f: %c fn(i32) -> i32)
where
    c: Type.vars.Closure,
{
    accept(p, f);
}

fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_opaque_generic", bad_opaque_generic);
    assert!(
        errs > 0 && diags.contains("E7307"),
        "Issue 0423: opaque closure parameter must fail closed with E7307, got errs={errs}:\n{diags}"
    );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn absent_optional_has_no_carried_payload() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let dir = TempDir::new("luna_separate_optional");
            let source = r#"
fn accept(p: *u32, .link: ?*u32 = null)
where
    requires separated(p, link'reach),
{}

pub fn pass(p: *u32, q: ?*u32) {
    accept(p);
    accept(p, .link = null);
}

fn main() -> i32 { 0 }
"#;
            let (errs, diags) = check_case(&dir, "absent", source);
            assert_eq!(errs, 0, "missing payload acquired a dependency:\n{diags}");
            for (name, value) in [("alias", "p"), ("unknown", "q")] {
                let bad = source.replace(".link = null", &format!(".link = {value}"));
                let (errs, diags) = check_case(&dir, name, &bad);
                assert!(errs > 0 && diags.contains("E7307"), "{name}: {diags}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn integer_backed_views_keep_their_carried_provenance() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let dir = TempDir::new("luna_view_carried_provenance");
            let source = r#"
struct Input { rows: Slice<u32> }

fn accept(p: *u32, input: Input)
where requires separated(p, input'reach)
{}

fn run(p: *u32, f: %c fn() -> usize)
where c: Type.vars.Closure, requires separated(p, f'reach)
{}

pub fn pass(p: *u32, input: Input)
where requires separated(p, input'reach)
{
    accept(p, input);
}

fn main() -> i32 { 0 }
"#;
            let (errs, diags) = check_case(&dir, "forward", source);
            assert_eq!(errs, 0, "lost exact input separation:\n{diags}");
            let bad = source.replace(
                "pub fn pass(p: *u32, input: Input)\nwhere requires separated(p, input'reach)",
                "pub fn pass(p: *u32, input: Input)",
            );
            for (name, source) in [
                ("aggregate", bad.clone()),
                (
                    "closure",
                    bad.replace("accept(p, input);", "run(p, || input.rows.len());"),
                ),
            ] {
                let (errs, diags) = check_case(&dir, name, &source);
                assert!(errs > 0 && diags.contains("E7307"), "{name}: {diags}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn closure_separation_tracks_receiver_and_capture_coordinates() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let dir = TempDir::new("luna_closure_separation_coordinates");
            let nested = r#"
struct Anchor { n: u32 }
struct Worker where quote owner: *Anchor {
    count: u32,
}

impl Worker<owner> where quote owner: *Anchor {
    fn new() -> Self = Self { count: 0u32 }

    fn total(*self) -> u32 = owner.n.* + self.count.*;

    fn call(*self, f: %c fn(*Worker<owner>) -> u32) -> u32
    where
        c: Type.vars.Closure,
        requires separated(f'reach, self),
    {
        f(self)
    }
}

pub fn nested() -> u32 {
    var anchor = Anchor { n: 2u32 };
    var w = Worker<anchor.ref>.new();
    let offset = 4u32;
    w.call(|p| p.call(|q| q.total() + offset))
}

fn main() -> i32 { 0 }
"#;
            let (errs, diags) = check_case(&dir, "nested", nested);
            assert_eq!(errs, 0, "receiver and type witness got conflated:\n{diags}");

            let closed = r#"
use std.collections.Vec;

struct Item { x: u32 }
struct Owner { count: u32 }

fn accept(p: *Owner, f: %c fn() -> usize)
where
    c: Type.vars.Closure,
    requires separated(f'reach, p),
{}

pub fn pass(p: *Owner) {
    let inputs = Vec<Item>.new();
    accept(p, || inputs.len());
}

fn main() -> i32 { 0 }
"#;
            let (errs, diags) = check_case(&dir, "closed", closed);
            assert_eq!(errs, 0, "closed captures lost their proof:\n{diags}");

            let interior = closed
                .replace("fn accept(p: *Owner", "fn accept(p: *Item")
                .replace(
                    "let inputs = Vec<Item>.new();",
                    r#"
    var inputs = Vec<Item>.new();
    inputs.push(Item { x: 7u32 });
    let element? = inputs.get_ref(0usize) else { return; }
"#,
                )
                .replace("accept(p, ||", "accept(element, ||");
            for (name, bad, callee) in [
                ("interior", interior, "accept"),
                (
                    "unknown_element_alias",
                    closed
                        .replace("*Owner", "*Item")
                        .replace(
                            "pub fn pass(p: *Item)",
                            "pub fn pass(p: *Item, inputs: Vec<Item>)",
                        )
                        .replace("let inputs = Vec<Item>.new();", ""),
                    "accept",
                ),
                (
                    "same_receiver",
                    nested.replace("q.total() + offset", "q.total() + p.total() + offset"),
                    "call",
                ),
                (
                    "pointer_element",
                    closed.replace(
                        "let inputs = Vec<Item>.new();",
                        "var inputs = Vec<*Owner>.new(); inputs.push(p);",
                    ),
                    "accept",
                ),
            ] {
                let (errs, diags) = check_case(&dir, name, &bad);
                assert!(
                    errs > 0 && diags.contains("E7307") && diags.contains(callee),
                    "{name}: {diags}"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn issue_0422_drop_outcomes_projection_and_branch_soundness() {
    let dir = TempDir::new("luna_issue_0422_drop_outcomes");

    // Positive + O0/O2 native run:
    // - `discard(value: T) where outcomes value'drop_outcomes` and transitive forwarding;
    // - Copy/no-drop instantiation stays pure (`pure fn`);
    // - OptionalOps and ErrorResultOps both called and uncalled branches work cleanly at O0 & O2.
    let good_drop_outcomes = r#"
enum MyErr { Fail }

pub fn discard(value: T)
where
    T,
    outcomes value'drop_outcomes,
{}

pub fn forward_discard(value: T)
where
    T,
    outcomes value'drop_outcomes,
{
    discard(value);
}

pure fn pure_discard_copy() -> i32 {
    discard(42i32);
    forward_discard(10i32);
    42
}

pure fn pure_opt_map_both(x: ?i32) -> i32 {
    x.map(|n: i32| n + 1) match {
        v? => v,
        null => 0,
    }
}

fn check_both_branches() -> i32 {
    let some_v: ?i32 = 10;
    let none_v: ?i32 = null;
    let a = pure_opt_map_both(some_v);
    let b = pure_opt_map_both(none_v);
    let c = some_v.map_or(7, |n: i32| n + 2);
    let d = none_v.map_or(7, |n: i32| n + 2);
    let e = some_v.zip_with(none_v, |x: i32, y: i32| x + y) match {
        v? => v,
        null => 3,
    };
    let ok_r: !MyErr i32 = 5!;
    let err_r: !MyErr i32 = error MyErr.Fail;
    let f = if ok_r.is_ok_and(|n: i32| n == 5) { 1 } else { 0 };
    let g = if err_r.is_ok_and(|n: i32| n == 5) { 100 } else { 2 };
    if pure_discard_copy() == 42 and a == 11 and b == 0 and c == 12 and d == 7 and e == 3 and f == 1 and g == 2 {
        return 0;
    }
    1
}

fn main() -> i32 {
    check_both_branches()
}
"#;
    let (errs, diags) = check_case(&dir, "good_drop_outcomes", good_drop_outcomes);
    assert_eq!(
        errs, 0,
        "Issue 0422 positive: drop_outcomes + pure Copy caller + OptionalOps/ErrorResultOps must pass, got:\n{diags}"
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let rc = build_and_run_case(&dir, "good_drop_outcomes", good_drop_outcomes, opt);
        assert_eq!(
            rc, 0,
            "Issue 0422 positive runtime ({opt:?}) expected exit 0, got {rc}"
        );
    }

    // Negative 1: dropping generic `value: T` under `outcomes empty_effect()` -> E7308.
    let bad_discard_empty = r#"
pub fn discard_empty(value: T)
where
    T,
    outcomes empty_effect(),
{}
fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_discard_empty", bad_discard_empty);
    assert!(
        errs > 0 && diags.contains("E7301"),
        "Issue 0422: generic drop under empty_effect() must fail E7301, got errs={errs}:\n{diags}"
    );

    // Negative 2: `a'drop_outcomes` does NOT cover dropping unrelated parameter `b`.
    let bad_wrong_param = r#"
pub fn discard_wrong(a: T, b: U)
where
    T, U,
    outcomes a'drop_outcomes,
{}
fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_wrong_param", bad_wrong_param);
    assert!(
        errs > 0 && diags.contains("E7301"),
        "Issue 0422: a'drop_outcomes must not cover dropping b (expected E7301), got errs={errs}:\n{diags}"
    );

    // Negative 3: `f'drop_outcomes` MUST NOT authorize calling `f()`.
    let bad_call_under_drop = r#"
pub fn call_under_drop(f: %c fn() -> i32) -> i32
where
    c: Type.vars.Closure,
    outcomes f'drop_outcomes,
{
    f()
}
fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_call_under_drop", bad_call_under_drop);
    assert!(
        errs > 0 && diags.contains("E7301"),
        "Issue 0422: f'drop_outcomes must not authorize calling f() (expected E7301), got errs={errs}:\n{diags}"
    );

    // Negative 4: `value'drop_outcomes` MUST NOT authorize extra `system()` calls.
    let bad_system_under_drop = r#"
fn do_io() where outcomes system() {}

pub fn system_under_drop(value: T)
where
    T,
    outcomes value'drop_outcomes,
{
    do_io();
}
fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_system_under_drop", bad_system_under_drop);
    assert!(
        errs > 0 && diags.contains("E7301"),
        "Issue 0422: value'drop_outcomes must not authorize system() (expected E7301), got errs={errs}:\n{diags}"
    );

    // Negative 5: missing `f'drop_outcomes` on the uncalled `null` branch -> E7308.
    let bad_missing_null_drop = r#"
pub fn bad_map(opt: ?T, f: %c fn(T) -> i32) -> i32
where
    T,
    c: Type.vars.Closure,
    outcomes opt match {
        value? => f(value)'call_outcomes,
        null => empty_effect(),
    },
{
    opt match {
        value? => f(value),
        null => 0,
    }
}
fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_missing_null_drop", bad_missing_null_drop);
    assert!(
        errs > 0 && diags.contains("E7301"),
        "Issue 0422: uncalled null branch missing f'drop_outcomes must fail E7301, got errs={errs}:\n{diags}"
    );

    // Negative 6: missing `default_val'drop_outcomes` on the called `value?` branch -> E7308.
    let bad_missing_default_drop = r#"
pub fn bad_map_or(opt: ?T, default_val: U, f: %c fn(T) -> U) -> U
where
    T, U,
    c: Type.vars.Closure,
    outcomes opt match {
        value? => f(value)'call_outcomes,
        null => f'drop_outcomes,
    },
{
    opt match {
        value? => f(value),
        null => default_val,
    }
}
fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_missing_default_drop", bad_missing_default_drop);
    assert!(
        errs > 0 && diags.contains("E7301"),
        "Issue 0422: called value? branch missing default_val'drop_outcomes must fail E7301, got errs={errs}:\n{diags}"
    );

    // Negative 7: cannot infer purity from unknown generic destructor (`discard(value: T)` in `pure fn`) -> E7501.
    let bad_pure_generic_drop = r#"
pub fn discard(value: T)
where
    T,
    outcomes value'drop_outcomes,
{}

pure fn bad_pure(value: T) where T {
    discard(value);
}
fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_pure_generic_drop", bad_pure_generic_drop);
    assert!(
        errs > 0 && diags.contains("E7501"),
        "Issue 0422: pure fn calling discard(T) with unknown destructor must fail E7501, got errs={errs}:\n{diags}"
    );

    // Negative 8: concrete `Drop` with `outcomes system()` propagated via `discard(g)` and via
    // closure capture in `opt.map(...)` MUST fail `outcomes empty_effect()` (`E7308`) and `pure fn` (`E7501`).
    let bad_concrete_io_drop = r#"
fn do_io() where outcomes system() {}

struct IoDrop { id: i32 }
impl Drop for IoDrop {
    fn drop(*self) where outcomes system() {
        do_io();
    }
}

pub fn discard(value: T)
where
    T,
    outcomes value'drop_outcomes,
{}

fn bad_caller() where outcomes empty_effect() {
    let g = IoDrop { id: 1 };
    discard(g);
}
fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_concrete_io_drop", bad_concrete_io_drop);
    assert!(
        errs > 0 && diags.contains("E7301"),
        "Issue 0422: concrete Drop with system() through discard(g) must fail E7301 under empty_effect(), got errs={errs}:\n{diags}"
    );

    let bad_pure_capture_io_drop = r#"
fn do_io() where outcomes system() {}

struct IoDrop { id: i32 }
impl Drop for IoDrop {
    fn drop(*self) where outcomes system() {
        do_io();
    }
}

pure fn bad_pure_opt_map() -> i32 {
    let g = IoDrop { id: 1 };
    let opt: ?i32 = null;
    opt.map(|n: i32| { let _ = g; n + 1 }) match {
        v? => v,
        null => 0,
    }
}
fn main() -> i32 { 0 }
"#;
    let (errs, diags) = check_case(&dir, "bad_pure_capture_io_drop", bad_pure_capture_io_drop);
    assert!(
        errs > 0 && diags.contains("E7501"),
        "Issue 0422: pure fn passing closure capturing system()-Drop value to opt.map must fail E7501, got errs={errs}:\n{diags}"
    );
}
