//! Wave 8 Soundness E2E Regression Suite (elab + verify + backend + stdlib):
//! - `0135`: Diverging `EffectHandle` computation must not poison `state.diverged` across
//!   returning capturing handler arms (preserving `E7302`/`E7306`/`E7401`/`E7409`/`Drop`).
//! - `0136`: Unannotated `EffectHandle` with `null` body and typed handler arm must unify to `?T`
//!   and enforce `E7306` on local `*T` and escaped `Continuation`.
//! - `0138`: Parameterized non-blanket specialization (`Wrap<T>` vs `Wrap<u64>`) must not
//!   prematurely reduce overridable `assoc Out` during `luna check`.
//! - `0139`: Recursive and mutually recursive functions passed as `fn` pointers must verify
//!   without spurious `E9001` query-cycle crashes and run cleanly at `-O0` and `-O2`.
//! - `0140`: `verified fn` callers must statically discharge callee `requires` (`E7504`), while
//!   non-`verified` safe callers emit runtime precondition guards that trap on violation.
//! - `0141` (Defect B): `VecDeque.swap` must declare `outcomes ... and kill(self.buffer())`,
//!   invalidating live `dq.as_slices()` views (`E7302`).
//! - `0142`: Unannotated `pub fn` calling reallocating container mutators (`Vec.push`,
//!   `String.push_str`) must not hide `kill(param.buffer())` from callers (`E7301` / `E7302`).
//! - `0143`: `CowStr.ptr` must be `unsafe fn` (`E2262` in safe code) while `CowStr.as_bytes()`
//!   provides safe read-only byte inspection.

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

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

struct TempCase {
    root: PathBuf,
}

impl TempCase {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "luna_soundness_w8_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp case dir");
        Self { root }
    }

    fn cache_dir(&self) -> PathBuf {
        common::shared_cache_dir().clone()
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.root.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&p, content).expect("write test file");
        p
    }
}

impl Drop for TempCase {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn build_and_run_output(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) -> std::process::Output {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let exe = case.root.join("prog");
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache,
        &exe,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("[{tag} {opt_level:?}] build failed:\n{e}"));
    Command::new(&exe)
        .output()
        .unwrap_or_else(|e| panic!("[{tag}] execute failed: {e}"))
}

fn build_and_run_exit_code(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) -> i32 {
    let out = build_and_run_output(tag, src, opt_level, shared_cache);
    assert!(
        out.status.code().is_some(),
        "[{tag} {opt_level:?}] terminated by signal: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out.status.code().unwrap_or(-1)
}

// ============================================================================
// Wave 8 Runtime Soundness Suite at -O0 and -O2 (0139, 0140, 0143)
// ============================================================================

#[test]
fn wave8_runtime_soundness_o0_and_o2() {
    let cache_holder = TempCase::new("shared_rt_cache");
    let shared_cache = cache_holder.cache_dir();

    let combined_src = r#"
use std.prelude.*;
use std.string.CowStr;

-- ── Issue 0139: Recursive & mutually recursive functions passed as fn pointers ──
fn apply(f: fn(i32) -> i32, x: i32) -> i32 { f(x) }

fn fact(n: i32) -> i32 {
    if n <= 1 { 1 } else { n * apply(fact, n - 1) }
}

fn fa(n: i32) -> i32 { if n <= 0 { 0 } else { apply(fb, n - 1) } }
fn fb(n: i32) -> i32 { if n <= 0 { 0 } else { apply(fa, n - 1) } }

-- ── Issue 0140: Proven verified calls & valid safe calls to requires-guarded callees ──
verified fn need_pos(x: i32) -> result: i32
where
    requires x > 0,
    ensures result > 0,
{
    x
}

verified fn div_pos(x: i32) -> i32 where requires x > 0 {
    100 / x
}

verified fn ok_verified_caller(x: i32) -> i32 where requires x > 0 {
    need_pos(x) + div_pos(x)
}

fn ok_safe_caller(x: i32) -> i32 {
    need_pos(x)
}

pub fn main() -> i32 {
    -- 0139 checks
    if fact(5) != 120 { return 1; }
    if fa(4) != 0 { return 2; }

    -- 0140 valid verified & safe calls
    if ok_verified_caller(4) != 29 { return 3; }
    var dyn_pos: i32 = 17;
    if ok_safe_caller(dyn_pos) != 17 { return 4; }
    if need_pos(10) != 10 { return 5; }

    -- 0143 safe read-only CowStr.as_bytes()
    let c_owned = CowStr.from_string(String.from_str("ABCD"));
    let b_owned = c_owned.as_bytes();
    if b_owned.len() != 4usize or b_owned[0usize].* != 65u8 or b_owned[3usize].* != 68u8 {
        return 6;
    }
    let c_empty = CowStr.empty();
    if c_empty.as_bytes().len() != 0usize {
        return 7;
    }

    42
}
"#;

    let trap_src = r#"
verified fn need_pos(x: i32) -> result: i32
where
    requires x > 0,
    ensures result > 0,
{
    x
}

fn call_safe(x: i32) -> i32 {
    need_pos(x)
}

pub fn main() -> i32 {
    var bad: i32 = -5;
    call_safe(bad)
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let rc = build_and_run_exit_code("w8_combined", combined_src, opt, &shared_cache);
        assert_eq!(rc, 42, "wave8 combined suite failed at {opt:?} (rc={rc})");

        let trap_out = build_and_run_output("w8_0140_runtime_trap", trap_src, opt, &shared_cache);
        assert!(
            !trap_out.status.success() && trap_out.status.code().is_none(),
            "[0140 runtime trap {opt:?}] expected runtime trap signal for violated callee requires in safe caller, got status={:?}",
            trap_out.status
        );
    }
}

// ============================================================================
// Wave 8 Compile-Time Soundness Rejections (0135, 0136, 0138, 0140, 0141B, 0142, 0143)
// ============================================================================

#[test]
fn wave8_compile_time_rejections() {
    let cases: &[(&str, &str)] = &[
        // 0135 A: Diverging EffectHandle computation must not disable post-handle E7302/E7401
        (
            "0135_a_diverging_handle_uaf_double_move",
            r#"
use std.prelude.*;
effect escape_op(catch k: builtin.Continuation) -> i32;

pub fn main() -> i32 {
    let _ = do {
        let _ = escape_op()#;
        let d: i32 = builtin.control.runtime_abort();
        d
    }# {
        escape_op(k) => {
            let _ = k;
            0
        },
    };
    let b = Box<i32>.new(10);
    let p = b.as_ptr();
    let b1 = b;
    let b2 = b;
    builtin.mem.drop(b1);
    let got = p.*;
    let _ = b2.as_ptr().*;
    got
}
"#,
        ),
        // 0135 B: Diverging EffectHandle computation must not disable post-handle E7306
        (
            "0135_b_diverging_handle_stack_escape",
            r#"
effect escape_op(catch k: builtin.Continuation) -> i32;

fn dangling() -> *i32 {
    let _ = do {
        let _ = escape_op()#;
        let d: i32 = builtin.control.runtime_abort();
        d
    }# {
        escape_op(k) => {
            let _ = k;
            0
        },
    };
    var local: i32 = 42;
    local.ref
}

pub fn main() -> i32 {
    let p = dangling();
    p.*
}
"#,
        ),
        // 0135 C: Diverging EffectHandle computation must not disable post-handle E7409 Linear leak
        (
            "0135_c_diverging_handle_linear_leak",
            r#"
effect escape_op(catch k: builtin.Continuation) -> i32;

struct Ticket { v: i32 }
impl Linear for Ticket {}

pub fn main() -> i32 {
    let _ = do {
        let _ = escape_op()#;
        let d: i32 = builtin.control.runtime_abort();
        d
    }# {
        escape_op(k) => {
            let _ = k;
            0
        },
    };
    let t = Ticket { v: 1 };
    0
}
"#,
        ),
        // 0135 D: Diverging EffectHandle computation returning escaped dead-frame Continuation
        (
            "0135_d_diverging_handle_cont_escape",
            r#"
effect get_local() -> i32;
effect pause(catch k: builtin.Continuation) -> i32;

fn worker() -> #[pause, get_local] i32 {
    let x = pause()#;
    x + get_local()#
}

fn steal() -> builtin.Continuation {
    var local: i32 = 42;
    do {
        do {
            let _ = worker();
            let d: builtin.Continuation = builtin.control.runtime_abort();
            d
        }# {
            pause(k) => k,
        }
    }# {
        get_local() => local,
    }
}

pub fn main() -> i32 {
    let _ = steal();
    0
}
"#,
        ),
        // 0136 A: Unannotated EffectHandle with null body + local.ref arm -> E7306
        (
            "0136_a_unannotated_null_handle_ptr_escape",
            r#"
effect ping(catch k: builtin.Continuation) -> i32;

fn dangling_opt() -> ?*i32 {
    var local: i32 = 42;
    let res = do {
        let _ = ping()#;
        null
    }# {
        ping(k) => {
            let _ = k;
            local.ref
        },
    };
    res
}

pub fn main() -> i32 {
    dangling_opt() match {
        p? => p.*,
        null => 0,
    }
}
"#,
        ),
        // 0136 B: Unannotated EffectHandle with null body + Continuation arm -> E7306
        (
            "0136_b_unannotated_null_handle_cont_escape",
            r#"
effect get_local() -> i32;
effect pause(catch k: builtin.Continuation) -> i32;

fn worker() -> #[pause, get_local] i32 {
    let x = pause()#;
    x + get_local()#
}

fn steal_ret_res() -> ?builtin.Continuation {
    var local: i32 = 42;
    let res = do {
        do {
            let _ = worker();
            null
        }# {
            pause(k) => k,
        }
    }# {
        get_local() => local,
    };
    return res;
}

pub fn main() -> i32 {
    let _ = steal_ret_res();
    0
}
"#,
        ),
        // 0138: Parameterized non-blanket specialization Wrap<T> vs Wrap<u64> -> E2202
        (
            "0138_parameterized_specialization_assoc_type",
            r#"
struct Wrap where T { x: T }

trait OutTy {
    assoc Out: Type;
    fn make(*self) -> Self.Out;
}

impl OutTy for Wrap<T> where T {
    assoc Out: Type = i32;
    fn make(*self) -> i32 = 10;
}

impl OutTy for Wrap<u64> {
    assoc Out: Type = u64;
    fn make(*self) -> u64 = 42u64;
}

fn bad(w: Wrap<T>) -> i32 where T {
    var ww = w;
    let v: i32 = ww.as(OutTy).make();
    v
}

pub fn main() -> i32 {
    bad<u64>(Wrap<u64> { x: 0u64 })
}
"#,
        ),
        // 0140 A: verified fn calling verified fn with violated constant precondition -> E7504
        (
            "0140_a_verified_callee_requires_const_false",
            r#"
verified fn need_pos(x: i32) -> result: i32
where
    requires x > 0,
    ensures result > 0,
{
    x
}

verified fn bad_caller() -> i32 {
    need_pos(-5)
}

pub fn main() -> i32 { bad_caller() }
"#,
        ),
        // 0140 B: verified fn calling div_pos(0) -> E7504
        (
            "0140_b_verified_callee_div_pos_zero",
            r#"
verified fn div_pos(x: i32) -> i32 where requires x > 0 {
    100 / x
}

verified fn caller() -> i32 {
    div_pos(0)
}

pub fn main() -> i32 {
    let _ = caller();
    42
}
"#,
        ),
        // 0140 C: verified fn calling need_pos(x) with unproven caller parameter -> E7504
        (
            "0140_c_verified_callee_unproven_param",
            r#"
verified fn need_pos(x: i32) -> result: i32
where
    requires x > 0,
    ensures result > 0,
{
    x
}

verified fn bad_unproven(x: i32) -> i32 {
    need_pos(x)
}

pub fn main() -> i32 { bad_unproven(1) }
"#,
        ),
        // 0141 B: VecDeque.swap invalidates live VecDequeSlice -> E7302
        (
            "0141_b_vecdeque_swap_invalidates_as_slices",
            r#"
use std.prelude.*;
use std.collections.VecDeque;

pub fn main() -> i32 {
    var dq = VecDeque<i32>.new();
    dq.push_back(10);
    dq.push_back(20);
    let sl = dq.as_slices();
    let _ = dq.swap(0usize, 1usize);
    sl.get(0usize) match {
        v? => v,
        null => 0,
    }
}
"#,
        ),
        // 0142 A: Unannotated pub fn calling Vec.push hides kill(v.buffer()) -> E7301/E7302
        (
            "0142_a_pub_fn_grow_vec_hides_kill",
            r#"
use std.prelude.*;

pub fn grow_vec(v: *Vec<i32>) {
    var i: i32 = 0;
    while i < 64 { v.push(i); i = i + 1; }
}

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10);
    v.push(20);
    let sl = v.as_slice();
    grow_vec(v.ref);
    sl[0usize].*
}
"#,
        ),
        // 0142 B: Unannotated pub fn calling String.push_str hides kill(s.buffer()) -> E7301/E7302
        (
            "0142_b_pub_fn_grow_str_hides_kill",
            r#"
use std.prelude.*;

pub fn grow_str(s: *String) {
    s.push_str("0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ");
}

pub fn main() -> i32 {
    var s = String.from_str("ABCD");
    let view = s.as_str();
    grow_str(s.ref);
    let copy = String.from_str(view);
    copy.as_bytes()[0usize].*.as(i32)
}
"#,
        ),
        // 0143: CowStr.ptr requires unsafe -> E2262 in safe code
        (
            "0143_cowstr_ptr_requires_unsafe",
            r#"
use std.prelude.*;
use std.string.CowStr;

pub fn main() -> i32 {
    let c = CowStr.from_string(String.from_str("ABCD"));
    c.ptr().* = 0xFFu8;
    let s: str = c.as_str();
    let owned = String.from_str(s);
    owned.as_bytes()[0usize].*.as(i32)
}
"#,
        ),
    ];

    let shared_cache_holder = TempCase::new("shared_reject_cache");
    let shared_cache = shared_cache_holder.cache_dir();
    let warm_entry = shared_cache_holder.write("warm.fl", "pub fn main() -> i32 { 0 }\n");
    let warm_report = check_path_fcu(&warm_entry, &sysroot_dir(), &shared_cache, 2)
        .unwrap_or_else(|e| panic!("[warm] check_path_fcu failed unexpectedly: {e}"));
    assert_eq!(
        warm_report.error_count,
        0,
        "warm sysroot baseline had errors:\n{}",
        warm_report.diagnostics.join("\n")
    );

    let mut missed = Vec::new();
    let mut sysroot_errors = Vec::new();
    for (tag, src) in cases {
        let case = TempCase::new(tag);
        let entry = case.write("main.fl", src);
        let report = check_path_fcu(&entry, &sysroot_dir(), &shared_cache, 2)
            .unwrap_or_else(|e| panic!("[{tag}] check_path_fcu failed unexpectedly: {e}"));
        let entry_str = entry.to_string_lossy();
        let has_entry_error = report
            .diagnostics
            .iter()
            .any(|d| d.contains(entry_str.as_ref()) || d.contains("main.fl"));
        let has_sysroot_error = report
            .diagnostics
            .iter()
            .any(|d| d.contains("/library/") && !d.contains("main.fl"));
        if has_sysroot_error {
            sysroot_errors.push((tag, report.diagnostics.join("\n")));
        }
        if report.error_count == 0 || !has_entry_error {
            missed.push((tag, report.diagnostics.join("\n")));
        }
    }
    assert!(
        sysroot_errors.is_empty(),
        "unexpected sysroot errors during Wave 8 rejection tests:\n{sysroot_errors:#?}"
    );
    assert!(
        missed.is_empty(),
        "expected compile-time rejections in main.fl for all Wave 8 cases, but these passed or lacked main.fl errors:\n{missed:#?}"
    );
}
