//! End-to-end regression suite for:
//! - Issue 0035 (S35-A): CMTT quoted code capturing an inner local must be rejected when spliced
//!   after that local leaves lexical scope (`E2403`), preventing use-after-drop, while preserving
//!   hygienic shadowing, same-scope splicing, and unused outer locals.
//! - Issue 0035 (S35-B): `^attrs.purity.{p0..p5}` (`__flurry_purity`) enforcement in `fcu_verify`:
//!   `p4` rejects external pointer mutation (`E7501`), and `p5` rejects unbounded loops, unbounded
//!   recursion, potentially trapping division, and struct/field-level `^attrs.volatile` accesses
//!   (`E7501`), while accepting valid P4/P5 functions.
//! - Issue 0051 (A & B): comptime ordered comparisons (`<`, `<=`, `>`, `>=`) on `f64`, `f32`
//!   (including `NaN`, `-0.0`, `Inf`), and `char` match runtime semantics without `E2503`;
//!   `BitVec` ordered comparisons are consistently rejected (`E2269`) at both comptime and runtime;
//!   non-`bool` conditions in `if`, `when`, `return ... while`, `match` guards, and `BitVec<1>`
//!   conditions (`if b[1]`, `if not b[0]`, `if b[1] and not b[0]`) are rejected with `E2202`.
//! - Issue 0045 (Defect B): `defer` parameter types depending on `comptime` arguments (e.g.
//!   `x: defer Pick(b)` resolving to a `Linear` type) enforce linearity (`E7409`) per specialized
//!   instance while accepting non-linear instantiations and properly consuming linear paths.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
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

fn shared_cache_dir() -> &'static PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        let cache = std::env::temp_dir().join(format!(
            "luna_fcu_cmtt_purity_cmp_defer_cache_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&cache);
        fs::create_dir_all(&cache).expect("create shared cache dir");
        cache
    })
}

fn temp_case_dir(name: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "luna_fcu_cmtt_purity_cmp_defer_case_{}_{}_{}",
        std::process::id(),
        n,
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create case dir");
    dir
}

fn check_source(label: &str, src: &str) -> luna::fcu_driver::FcuCheckReport {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    fs::write(&path, src).expect("write flurry case");
    check_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), 2).expect("run check_path_fcu")
}

fn build_and_run_exit_code(label: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let dir = temp_case_dir(label);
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
        .unwrap_or_else(|e| panic!("build failed for {label} ({opt_level:?}): {e}"));
    let out = Command::new(&bin)
        .output()
        .unwrap_or_else(|e| panic!("run failed for {label}: {e}"));
    out.status.code().unwrap_or(-1)
}

fn assert_has_error_code(report: &luna::fcu_driver::FcuCheckReport, code: u32, label: &str) {
    assert!(
        report.error_count > 0 && report.diagnostics.join("\n").contains(&code.to_string()),
        "expected error E{code} for {label}, got:\n{}",
        report.diagnostics.join("\n")
    );
}

// ── Issue 0035 S35-A: CMTT Scope Extrusion Rejection & Hygienic Controls ──────

#[test]
fn issue_0035_cmtt_scope_extrusion_and_hygiene() {
    // 1. S35-A exact UAD repro: `'(local.v)` escapes `do` block after `Boxed.drop`.
    let uad_repro = r#"
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }

fn main() -> i32 {
    const escaped = do {
        let local = Boxed { v: 7i32 };
        '(local.v)
    };
    ~<escaped>
}
"#;
    let r = check_source("s35a_uad_boxed", uad_repro);
    assert_has_error_code(&r, 2403, "S35-A Boxed scope extrusion");

    // 2. Direct copy local escape `'(local)` outside `do` block.
    let copy_escape = r#"
fn main() -> i32 {
    const escaped = do {
        let local = 42i32;
        '(local)
    };
    ~<escaped>
}
"#;
    let r = check_source("s35a_copy_escape", copy_escape);
    assert_has_error_code(&r, 2403, "S35-A i32 scope extrusion");

    // 3. Scope extrusion must NOT silently rebind to a coincidental same-named outer local.
    let coincidental_rebind = r#"
fn main() -> i32 {
    let local = 100i32;
    const escaped = do {
        let local = 7i32;
        '(local)
    };
    let _ = local;
    ~<escaped>
}
"#;
    let r = check_source("s35a_coincidental_rebind", coincidental_rebind);
    assert_has_error_code(&r, 2403, "S35-A coincidental outer name must not rebind");

    // 4. Positive controls: hygienic shadowing, same-scope splice, and unused inner local.
    let positive = r#"
fn selected(flag: bool) -> i32 {
    let value = 1i32;
    const keep_outer = '(value);
    if flag {
        let value = 2i32;
        let _ = value;
        ~<keep_outer>
    } else {
        let value = 2i32;
        value
    }
}

fn unused_inner() -> i32 {
    const ok_code = do {
        let unused = 99i32;
        let _ = unused;
        '(40i32)
    };
    ~<ok_code>
}

fn main() -> i32 {
    let a = selected(true);
    let b = selected(false);
    let c = unused_inner();
    a + b + c
}
"#;
    let r = check_source("s35a_positive", positive);
    assert_eq!(
        r.error_count, 0,
        "S35-A positive controls failed: {:?}",
        r.diagnostics
    );
    assert_eq!(
        build_and_run_exit_code("s35a_positive_o0", positive, OptimizationLevel::O0),
        43
    );
    assert_eq!(
        build_and_run_exit_code("s35a_positive_o2", positive, OptimizationLevel::O2),
        43
    );
}

// ── Issue 0035 S35-B: `^attrs.purity.{p4,p5}` Enforcement ────────────────────

#[test]
fn issue_0035_purity_attributes_enforced() {
    // 1. `^attrs.purity.p4` rejects external pointer write.
    let bad_p4 = r#"
^attrs.purity.p4
fn bad_p4(p: *i32) -> i32 {
    p.* = 1i32;
    0i32
}
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("s35b_bad_p4", bad_p4);
    assert_has_error_code(&r, 7501, "S35-B p4 external pointer write");

    // 2. `^attrs.purity.p5` rejects unbounded loop.
    let bad_p5_loop = r#"
^attrs.purity.p5
fn inf() -> i32 { while true {} 0i32 }
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("s35b_bad_p5_loop", bad_p5_loop);
    assert_has_error_code(&r, 7501, "S35-B p5 unbounded loop");

    // 3. `^attrs.purity.p5` rejects unbounded direct recursion.
    let bad_p5_rec = r#"
^attrs.purity.p5
fn rec(n: i32) -> i32 { rec(n + 1i32) }
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("s35b_bad_p5_rec", bad_p5_rec);
    assert_has_error_code(&r, 7501, "S35-B p5 unbounded recursion");

    // 4. `^attrs.purity.p5` rejects potentially trapping division `a / b`.
    let bad_p5_div = r#"
^attrs.purity.p5
fn div_fn(a: i32, b: i32) -> i32 { a / b }
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("s35b_bad_p5_div", bad_p5_div);
    assert_has_error_code(&r, 7501, "S35-B p5 trapping division");

    // 5. `^attrs.purity.p5` rejects struct-level `^attrs.volatile` read.
    let bad_p5_vol_struct = r#"
^attrs.volatile
struct Reg { raw: u32 }

^attrs.purity.p5
fn read_reg(r: *Reg) -> u32 { r.*.raw }

fn main() -> i32 { 0i32 }
"#;
    let r = check_source("s35b_bad_p5_vol_struct", bad_p5_vol_struct);
    assert_has_error_code(&r, 7501, "S35-B p5 struct-level volatile read");

    // 6. `^attrs.purity.p5` rejects field-level `^attrs.volatile` read.
    let bad_p5_vol_field = r#"
struct HasVol {
    ^attrs.volatile
    reg: u32,
}

^attrs.purity.p5
fn read_field(h: *HasVol) -> u32 { h.*.reg }

fn main() -> i32 { 0i32 }
"#;
    let r = check_source("s35b_bad_p5_vol_field", bad_p5_vol_field);
    assert_has_error_code(&r, 7501, "S35-B p5 field-level volatile read");

    // 7. Imported alias `use attrs.purity.p5; ^p5` is also enforced via general attr evaluation.
    let bad_p5_imported = r#"
use attrs.purity.p5;

^p5
fn imported_div(a: i32, b: i32) -> i32 { a / b }

fn main() -> i32 { 0i32 }
"#;
    let r = check_source("s35b_bad_p5_imported", bad_p5_imported);
    assert_has_error_code(&r, 7501, "S35-B imported ^p5 alias");

    // 8. Positive controls: valid P4 (local var + loop) and valid P5 (straight-line + safe div).
    let good_purity = r#"
use attrs.purity.p5;

^attrs.purity.p4
fn sum_to(n: i32) -> i32 {
    var acc = 0i32;
    var i = 1i32;
    while i <= n {
        acc = acc + i;
        i = i + 1i32;
    }
    acc
}

^p5
fn half_plus_one(a: i32) -> i32 {
    var v = a / 2i32;
    v = v + 1i32;
    v
}

fn main() -> i32 {
    sum_to(5i32) + half_plus_one(10i32)
}
"#;
    let r = check_source("s35b_good_purity", good_purity);
    assert_eq!(
        r.error_count, 0,
        "S35-B positive purity controls failed: {:?}",
        r.diagnostics
    );
    assert_eq!(
        build_and_run_exit_code("s35b_good_o0", good_purity, OptimizationLevel::O0),
        21
    );
    assert_eq!(
        build_and_run_exit_code("s35b_good_o2", good_purity, OptimizationLevel::O2),
        21
    );
}

// ── Issue 0051: Comptime Ordered Cmp & Condition Type Checking ───────────────

#[test]
fn issue_0051_comptime_ordered_cmp_and_if_condition_checking() {
    // 1. Comptime vs runtime parity for f64, f32 (incl. NaN, -0.0, Inf), char, BitVec ==.
    let cmp_parity = r#"
comptime fn check_ordered_ct() -> i32 {
    var score = 0i32;
    if 1.5f64 < 2.5f64 { score = score + 1i32; }
    if 1.5f32 <= 2.5f32 { score = score + 2i32; }
    if 2.5f64 > 1.5f64 { score = score + 4i32; }
    if 2.5f64 >= 2.5f64 { score = score + 8i32; }
    if 'a' < 'b' and 'b' <= 'b' and 'z' > 'a' and 'z' >= 'z' { score = score + 16i32; }
    let nan = 0.0f64 / 0.0f64;
    if not (nan < 1.0f64) and not (nan <= 1.0f64) and not (nan > 1.0f64) and not (nan >= 1.0f64) {
        score = score + 32i32;
    }
    let inf = 1.0f64 / 0.0f64;
    let ninf = -1.0f64 / 0.0f64;
    if ninf < -0.0f64 and -0.0f64 <= 0.0f64 and 0.0f64 >= -0.0f64 and inf > 1.0e300f64 {
        score = score + 64i32;
    }
    let b: BitVec<4> = 0b1010;
    if (b[1] and not b[0]) == 1 {
        score = score + 1i32;
    }
    score
}

const CT_SCORE: i32 = check_ordered_ct();

fn check_ordered_rt() -> i32 {
    var score = 0i32;
    if 1.5f64 < 2.5f64 { score = score + 1i32; }
    if 1.5f32 <= 2.5f32 { score = score + 2i32; }
    if 2.5f64 > 1.5f64 { score = score + 4i32; }
    if 2.5f64 >= 2.5f64 { score = score + 8i32; }
    if 'a' < 'b' and 'b' <= 'b' and 'z' > 'a' and 'z' >= 'z' { score = score + 16i32; }
    let nan = 0.0f64 / 0.0f64;
    if not (nan < 1.0f64) and not (nan <= 1.0f64) and not (nan > 1.0f64) and not (nan >= 1.0f64) {
        score = score + 32i32;
    }
    let inf = 1.0f64 / 0.0f64;
    let ninf = -1.0f64 / 0.0f64;
    if ninf < -0.0f64 and -0.0f64 <= 0.0f64 and 0.0f64 >= -0.0f64 and inf > 1.0e300f64 {
        score = score + 64i32;
    }
    let b: BitVec<4> = 0b1010;
    if (b[1] and not b[0]) == 1 {
        score = score + 1i32;
    }
    score
}

fn main() -> i32 {
    let rt = check_ordered_rt();
    if CT_SCORE == rt { CT_SCORE } else { 1i32 }
}
"#;
    let r = check_source("i51_cmp_parity", cmp_parity);
    assert_eq!(
        r.error_count, 0,
        "Issue 0051 ordered cmp parity failed: {:?}",
        r.diagnostics
    );
    assert_eq!(
        build_and_run_exit_code("i51_cmp_parity_o0", cmp_parity, OptimizationLevel::O0),
        128
    );
    assert_eq!(
        build_and_run_exit_code("i51_cmp_parity_o2", cmp_parity, OptimizationLevel::O2),
        128
    );

    // 2. `BitVec` ordered comparisons (`<`) consistently rejected (`E2269`) at comptime & runtime.
    let bv_lt_rt = r#"
fn main() -> i32 {
    let a: BitVec<4> = 0b0010;
    let b: BitVec<4> = 0b0100;
    if a < b { 1i32 } else { 0i32 }
}
"#;
    let r = check_source("i51_bv_lt_rt", bv_lt_rt);
    assert_has_error_code(&r, 2269, "BitVec < BitVec runtime");

    let bv_lt_ct = r#"
const R: i32 = do {
    let a: BitVec<4> = 0b0010;
    let b: BitVec<4> = 0b0100;
    if a < b { 1i32 } else { 0i32 }
};
fn main() -> i32 { R }
"#;
    let r = check_source("i51_bv_lt_ct", bv_lt_ct);
    assert_has_error_code(&r, 2269, "BitVec < BitVec comptime");

    // 3. Non-bool conditions rejected with `E2202` across `if`, `when`, `return while`, `match` guard, and `BitVec<1>`.
    let bad_conds: &[(&str, &str)] = &[
        (
            "if_i32",
            "fn main() -> i32 { if 42 { 10i32 } else { 20i32 } }",
        ),
        (
            "if_str",
            r#"fn main() -> i32 { if "hello" { 10i32 } else { 20i32 } }"#,
        ),
        (
            "if_ptr",
            "fn main() -> i32 { let x = 1i32; if x.ref { 10i32 } else { 20i32 } }",
        ),
        (
            "if_bitvec_and_not",
            "fn main() -> i32 { let b: BitVec<4> = 0b1010; if b[1] and not b[0] { 42i32 } else { 1i32 } }",
        ),
        (
            "if_bitvec_not",
            "fn main() -> i32 { let b: BitVec<4> = 0b1010; if not b[0] { 42i32 } else { 1i32 } }",
        ),
        (
            "if_bitvec_index",
            "fn main() -> i32 { let b: BitVec<4> = 0b1010; if b[1] { 42i32 } else { 1i32 } }",
        ),
        (
            "when_i32",
            "fn main() -> i32 { when { 42 => 10i32, else => 20i32 } }",
        ),
        (
            "return_while_i32",
            "fn f() -> i32 { return 10i32 while 42; 20i32 } fn main() -> i32 { f() }",
        ),
        (
            "match_guard_i32",
            "fn main() -> i32 { 1i32 match { x if 42 => x, _ => 0i32 } }",
        ),
    ];
    for (name, src) in bad_conds {
        let r = check_source(name, src);
        assert_has_error_code(&r, 2202, name);
    }
}

// ── Issue 0045 Defect B: `defer` Parameter Linearity Enforcement ─────────────

#[test]
fn issue_0045_defer_parameter_linearity() {
    // 1. Unconsumed `Linear` value passed through `x: defer Pick(b)` MUST fail with `E7409`.
    let bad_defer_linear = r#"
struct Tok { id: i32 }
impl Linear for Tok {}
comptime fn Pick(b: bool) -> Type { if b { Tok } else { i32 } }

fn sink_defer(comptime b: bool, x: defer Pick(b)) -> i32 { 42i32 }

fn main() -> i32 {
    sink_defer(true, Tok { id: 7i32 })
}
"#;
    let r = check_source("i45b_sink_defer_linear", bad_defer_linear);
    assert_has_error_code(&r, 7409, "Issue 0045B unconsumed defer Linear param");

    // 2. Positive control: non-linear instantiation `sink_defer(false, 7)` passes cleanly.
    let good_defer_copy = r#"
struct Tok { id: i32 }
impl Linear for Tok {}
comptime fn Pick(b: bool) -> Type { if b { Tok } else { i32 } }

fn sink_defer(comptime b: bool, x: defer Pick(b)) -> i32 { 42i32 }

fn main() -> i32 {
    sink_defer(false, 7i32)
}
"#;
    let r = check_source("i45b_sink_defer_copy", good_defer_copy);
    assert_eq!(
        r.error_count, 0,
        "Issue 0045B non-linear defer failed: {:?}",
        r.diagnostics
    );
    assert_eq!(
        build_and_run_exit_code(
            "i45b_sink_defer_copy_o0",
            good_defer_copy,
            OptimizationLevel::O0
        ),
        42
    );
    assert_eq!(
        build_and_run_exit_code(
            "i45b_sink_defer_copy_o2",
            good_defer_copy,
            OptimizationLevel::O2
        ),
        42
    );

    // 3. Positive control: consuming `Linear` via `inline if b` passes both instantiations.
    let good_defer_consume = r#"
struct Tok { id: i32 }
impl Linear for Tok {}
comptime fn Pick(b: bool) -> Type { if b { Tok } else { i32 } }

fn consume_defer(comptime b: bool, x: defer Pick(b)) -> i32 {
    inline if b {
        let Tok { id } = x;
        id
    } else {
        x
    }
}

fn main() -> i32 {
    consume_defer(true, Tok { id: 7i32 }) + consume_defer(false, 10i32)
}
"#;
    let r = check_source("i45b_consume_defer", good_defer_consume);
    assert_eq!(
        r.error_count, 0,
        "Issue 0045B consuming defer failed: {:?}",
        r.diagnostics
    );
    assert_eq!(
        build_and_run_exit_code(
            "i45b_consume_defer_o0",
            good_defer_consume,
            OptimizationLevel::O0
        ),
        17
    );
    assert_eq!(
        build_and_run_exit_code(
            "i45b_consume_defer_o2",
            good_defer_consume,
            OptimizationLevel::O2
        ),
        17
    );
}
