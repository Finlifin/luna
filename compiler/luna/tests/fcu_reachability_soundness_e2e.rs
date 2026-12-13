//! End-to-end soundness regression tests for Issue 0020 (error-payload reachability & escape)
//! and Issue 0021 (closure callee-deps validation & compound closure escape).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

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

fn fresh_temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "luna-fcu-reach-sound-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn check_case(dir: &PathBuf, name: &str, src: &str) -> (usize, String) {
    let sysroot = repo_root().join("library");
    let cache_dir = dir.join("cache");
    let path = dir.join(format!("{name}.fl"));
    fs::write(&path, src).unwrap();
    let rep = check_path_fcu(&path, &sysroot, &cache_dir, 2).unwrap();
    (rep.error_count, rep.diagnostics.join("\n"))
}

fn build_and_run_case(dir: &PathBuf, name: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let sysroot = repo_root().join("library");
    let cache_dir = dir.join("cache");
    let path = dir.join(format!("{name}.fl"));
    let bin = dir.join(format!("{name}_{opt_level:?}_bin"));
    fs::write(&path, src).unwrap();
    let opts = FcuBuildOptions {
        jobs: 2,
        opt_level,
        ..Default::default()
    };
    build_path_fcu(&path, &sysroot, &cache_dir, &bin, opts)
        .unwrap_or_else(|e| panic!("expected `{name}` ({opt_level:?}) to build cleanly, got: {e}"));
    let out = Command::new(&bin).output().unwrap();
    out.status.code().unwrap_or(-1)
}

#[test]
fn issue_0020_error_payload_reachability_and_escape_matrix() {
    let dir = fresh_temp_dir("issue0020");

    // 1. Control: success-branch local escape (`!DummyErr *i32`) -> E7306.
    let (n, out) = check_case(
        &dir,
        "e20_ctrl_ok_escape",
        r#"enum DummyErr { Boom }
fn escape() -> !DummyErr *i32 {
    let x = 42i32;
    x.ref
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 2. E20-A: single error-row pointer payload escaping local stack pointer -> E7306.
    let (n, out) = check_case(
        &dir,
        "e20_a_single_err_ptr",
        r#"enum PtrErr { Leaked(*i32) }
fn escape() -> !PtrErr i32 {
    let x = 42i32;
    error PtrErr.Leaked(x.ref)
}
fn main() -> i32 {
    escape()! { .Leaked(p) => p.* }
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 3. `return error` wrapping struct pointer -> E7306.
    let (n, out) = check_case(
        &dir,
        "e20_return_err_wrap_struct",
        r#"struct Wrap { p: *i32 }
enum WrapErr { Bad(Wrap) }
fn escape() -> !WrapErr i32 {
    let x = 42i32;
    return error WrapErr.Bad(Wrap { p: x.ref });
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 4. Multi-error row pointer payload -> E7306.
    let (n, out) = check_case(
        &dir,
        "e20_multi_err_row",
        r#"enum OtherErr { Empty }
enum PtrErr { Leaked(*i32) }
fn escape(flag: bool) -> ![OtherErr, PtrErr] i32 {
    let x = 42i32;
    if flag {
        error OtherErr.Empty
    } else {
        error PtrErr.Leaked(x.ref)
    }
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 5. Propagating pointer-carrying error payload via `!` -> E7306.
    let (n, out) = check_case(
        &dir,
        "e20_bang_propagate",
        r#"enum PtrErr { Leaked(*i32) }
fn id_err(r: !PtrErr i32) -> !PtrErr i32 { r }
fn escape() -> !PtrErr i32 {
    let x = 42i32;
    let r: !PtrErr i32 = error PtrErr.Leaked(x.ref);
    id_err(r)!
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 6. Error payload carrying closure capturing local pointer -> E7306.
    let (n, out) = check_case(
        &dir,
        "e20_closure_err_payload",
        r#"enum CbErr { Bad(%{p: *i32} fn() -> i32) }
fn escape() -> !CbErr i32 {
    let x = 42i32;
    let p = x.ref;
    error CbErr.Bad(|| p.*)
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 7. E20-B: dropped local object pointer escaping via error payload -> E7306.
    let (n, out) = check_case(
        &dir,
        "e20_b_dropped_local_ptr",
        r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }
enum PtrErr { Leaked(*Boxed) }
fn escape() -> !PtrErr i32 {
    let b = Boxed { v: 7i32 };
    error PtrErr.Leaked(b.ref)
}
fn main() -> i32 {
    escape()! { .Leaked(p) => p.*.v }
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 8. `pub fn` missing `&a` when returning `str` in error payload -> E7304.
    let (n, out) = check_case(
        &dir,
        "e20_pub_str_err_e7304",
        r#"enum StrErr { Bad(str) }
pub fn fail_view(a: str) -> !StrErr i32 {
    error StrErr.Bad(a)
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7304]"), "expected E7304:\n{out}");

    // 9. E20-C: `pub fn` missing `&p` returning `*Boxed` in error payload -> E7304.
    let (n, out) = check_case(
        &dir,
        "e20_c_pub_ptr_err_e7304",
        r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }
enum PtrErr { Bad(*Boxed) }
pub fn fail_with(p: *Boxed) -> !PtrErr i32 {
    error PtrErr.Bad(p)
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7304]"), "expected E7304:\n{out}");

    // 10. E20-C with explicit `&p`: `fail_with` passes, and caller dereferencing leaked `q`
    //     after `b` leaves scope MUST trigger E7302!
    let (n, out) = check_case(
        &dir,
        "e20_c_declared_reach_caller_uaf_e7302",
        r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }
enum PtrErr { Bad(*Boxed) }
pub fn fail_with(p: *Boxed) -> &p !PtrErr i32 {
    error PtrErr.Bad(p)
}
fn main() -> i32 {
    var init = Boxed { v: 1i32 };
    var leaked: *Boxed = init.ref;
    do {
        let b = Boxed { v: 7i32 };
        let _ = fail_with(b.ref)! {
            .Bad(q) => {
                leaked = q;
                0i32
            },
        };
    };
    leaked.*.v
}
"#,
    );
    assert!(
        n >= 1 && out.contains("[E7302]") && !out.contains("[E7304]"),
        "expected E7302 in caller (and no E7304 in fail_with):\n{out}"
    );

    // 11. Positive control: non-view error payloads (`CodeErr`) and valid in-scope
    //     `&p !PtrErr i32` use compile and run cleanly at both O0 and O2!
    let pos_src = r#"struct Boxed { v: i32 }
enum CodeErr { Bad(i32) }
enum PtrErr { Bad(*Boxed) }

pub fn fail_code(p: *Boxed) -> !CodeErr i32 {
    error CodeErr.Bad(p.*.v)
}

pub fn fail_with(p: *Boxed) -> &p !PtrErr i32 {
    error PtrErr.Bad(p)
}

pub fn handle_to_i32(p: *Boxed) -> i32 {
    fail_with(p)! { .Bad(_) => 10i32 }
}

pub fn handle_to_scalar_result(p: *Boxed) -> !PtrErr i32 {
    fail_with(p) match {
        ok! => ok,
        error .Bad(_) => 10i32,
    }
}

fn main() -> i32 {
    let b = Boxed { v: 7i32 };
    let a = fail_code(b.ref)! { .Bad(code) => code };
    let c = fail_with(b.ref)! { .Bad(q) => q.*.v };
    let d = handle_to_i32(b.ref);
    let e = handle_to_scalar_result(b.ref)! { .Bad(_) => 0i32 };
    if a == 7i32 and c == 7i32 and d == 10i32 and e == 10i32 { 0i32 } else { 1i32 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let exit_code = build_and_run_case(&dir, "e20_positive_ok", pos_src, opt);
        assert_eq!(
            exit_code, 0,
            "positive Issue 0020 program must exit 0 at {opt:?}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn issue_0021_closure_callee_deps_and_compound_escape_matrix() {
    let dir = fresh_temp_dir("issue0021");

    // 1. Control: `do` block returning raw `*i32` -> E7302.
    let (n, out) = check_case(
        &dir,
        "c21_ctrl_raw_ptr",
        r#"fn main() -> i32 {
    let p = do { let x = 42i32; x.ref };
    p.*
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7302]"), "expected E7302:\n{out}");

    // 2. Control: `do` block returning `dyn Reading` -> E7302.
    let (n, out) = check_case(
        &dir,
        "c21_ctrl_dyn_trait",
        r#"trait Reading { fn read(*self) -> i32; }
struct Gauge { v: i32 }
impl Reading for Gauge { fn read(*self) -> i32 { self.v.* } }
fn main() -> i32 {
    let r = do {
        let l = Gauge { v: 42i32 };
        l.ref.dyn(Reading)
    };
    r.read()
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7302]"), "expected E7302:\n{out}");

    // 3. Control: function directly returning closure capturing local pointer -> E7306.
    let (n, out) = check_case(
        &dir,
        "c21_ctrl_direct_closure_ret",
        r#"fn make_cb() -> %{p: *i32} fn() -> i32 {
    let local = 42i32;
    let p = local.ref;
    || p.*
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 4. Control: escaping closure passed as arg to higher-order fn -> E7302.
    let (n, out) = check_case(
        &dir,
        "c21_ctrl_arg_closure",
        r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }
fn run_cb(cb: %c fn() -> i32) -> i32 where c: Type.vars.Closure { cb() }
fn main() -> i32 {
    let f = do {
        let local = Boxed { v: 7i32 };
        let p = local.ref;
        || p.*.v
    };
    run_cb(f)
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7302]"), "expected E7302:\n{out}");

    // 5. Control: direct deref of overwritten enum payload pointer -> E7303.
    let (n, out) = check_case(
        &dir,
        "c21_ctrl_direct_enum_layout",
        r#"enum Val { num(i32), pair(Tuple<i64, i64>) }
fn main() -> i32 {
    var v = Val.num(42i32);
    let p: *i32 = v match {
        .num(n) => n.ref,
        .pair(_) => return 0i32,
    };
    v = Val.pair((1i64, 2i64));
    p.*
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7303]"), "expected E7303:\n{out}");

    // 6. C21-A: `do` block returning closure invoked directly (`f()`) -> E7302.
    let (n, out) = check_case(
        &dir,
        "c21_a_do_block_closure_call",
        r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }
fn main() -> i32 {
    let f = do {
        let local = Boxed { v: 7i32 };
        let p = local.ref;
        || p.*.v
    };
    f()
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7302]"), "expected E7302:\n{out}");

    // 7. Per `docs/functions/lambdas.md` (default capture-by-value), `|| local.ref.*` captures
    //    a `Copy` copy of `local` into the closure environment and takes `.ref` of that owned
    //    environment copy (no dangling pointer to the outer `do`-block slot), whereas taking
    //    `local.ref` BEFORE the lambda (`let p = local.ref; || p.*`) captures a pointer to the
    //    outer slot and MUST fail with E7302.
    let (n, out) = check_case(
        &dir,
        "c21_do_block_i32_ptr_capture",
        r#"fn main() -> i32 {
    let f = do {
        let local = 7i32;
        let p = local.ref;
        || p.*
    };
    f()
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7302]"), "expected E7302:\n{out}");

    // 8. `if` branch escaping closure -> E7302.
    let (n, out) = check_case(
        &dir,
        "c21_if_branch_escape",
        r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }
fn main() -> i32 {
    let outer = Boxed { v: 1i32 };
    let op = outer.ref;
    let f = if true {
        let local = Boxed { v: 7i32 };
        let p = local.ref;
        || p.*.v
    } else {
        || op.*.v
    };
    f()
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7302]"), "expected E7302:\n{out}");

    // 9. `do` block assigning closure to outer `var f` -> E7302.
    let (n, out) = check_case(
        &dir,
        "c21_var_reassign_escape",
        r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }
fn main() -> i32 {
    let outer = Boxed { v: 1i32 };
    let op = outer.ref;
    var f = || op.*.v;
    do {
        let dead = Boxed { v: 7i32 };
        let dp = dead.ref;
        f = || dp.*.v;
    };
    f()
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7302]"), "expected E7302:\n{out}");

    // 10. C21-B: enum overwrite followed by calling closure capturing payload ptr -> E7303.
    let (n, out) = check_case(
        &dir,
        "c21_b_enum_overwrite_closure_call",
        r#"enum Val { num(i32), pair(Tuple<i64, i64>) }
fn main() -> i32 {
    var v = Val.num(42i32);
    let p: *i32 = v match {
        .num(n) => n.ref,
        .pair(_) => return 0i32,
    };
    let f = || p.*;
    v = Val.pair((1i64, 2i64));
    f()
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7303]"), "expected E7303:\n{out}");

    // 11. C21-C: `struct` wrapping closure escaping function -> E7306.
    let (n, out) = check_case(
        &dir,
        "c21_c_struct_wrap_closure_escape",
        r#"struct Wrap { f: %{p: *i32} fn() -> i32 }
fn make_wrap() -> Wrap {
    let local = 42i32;
    let p = local.ref;
    Wrap { f: || p.* }
}
fn main() -> i32 {
    let w = make_wrap();
    (w.f)()
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 12. `enum` wrapping closure escaping function -> E7306.
    let (n, out) = check_case(
        &dir,
        "c21_enum_wrap_closure_escape",
        r#"enum Wrap { cb(%{p: *i32} fn() -> i32) }
fn make_wrap() -> Wrap {
    let local = 42i32;
    let p = local.ref;
    Wrap.cb(|| p.*)
}
fn main() -> i32 {
    make_wrap() match {
        .cb(f) => f(),
    }
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 13. Uncalled closure escaping `do` block whose captured `Drop` object dereferences a dead local -> E7302.
    let (n, out) = check_case(
        &dir,
        "c21_uncalled_closure_drop_deref",
        r#"struct Observer { p: *i32 }
impl Drop for Observer {
    fn drop(*self) {
        let _ = self.p.*.*;
    }
}
fn main() -> i32 {
    let _f = do {
        let x = 42i32;
        let obs = Observer { p: x.ref };
        || obs.p.*
    };
    0i32
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7302]"), "expected E7302:\n{out}");

    // 14. Positive: Copy-capturing escaping closure (including `|| local.ref.*` taking `.ref` of
    //     its own by-value captured `Copy` slot per `docs/functions/lambdas.md`), live
    //     pointer-capturing closure, and higher-order closure combinator compile & run cleanly at O0/O2!
    let pos_src = r#"fn run_cb(cb: %c fn() -> i32) -> i32
where
    c: Type.vars.Closure,
{
    cb()
}

fn main() -> i32 {
    let f = do {
        let local = 7i32;
        || local
    };
    let f_ref_own = do {
        let local = 7i32;
        || local.ref.*
    };
    let live = 28i32;
    let lp = live.ref;
    let g = || lp.*;
    let total = run_cb(f) + run_cb(f_ref_own) + g();
    if total == 42i32 { 0i32 } else { 1i32 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let exit_code = build_and_run_case(&dir, "c21_positive_ok", pos_src, opt);
        assert_eq!(
            exit_code, 0,
            "positive Issue 0021 program must exit 0 at {opt:?}"
        );
    }

    // 15. Positive check: `builtin.once_with` owning-closure iterator combinator passes verify cleanly.
    let (n, out) = check_case(
        &dir,
        "c21_once_with_check_ok",
        r#"use std.prelude.*;
fn main() -> i32 {
    let x = 42i32;
    var it = builtin.once_with(|| x);
    it.next() match {
        v? => v,
        null => 0i32,
    }
}
"#,
    );
    assert_eq!(
        n, 0,
        "builtin.once_with owning closure combinator must verify cleanly:\n{out}"
    );

    let _ = fs::remove_dir_all(&dir);
}
