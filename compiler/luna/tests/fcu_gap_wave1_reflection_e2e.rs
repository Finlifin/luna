//! Wave 1C (`vm-reflection`) End-to-End Verification:
//! 1. `SND-04-01`: `Type.type_id` cross-package canonical name/version independence from
//!    build-local `PackageId`, `__flurry_stable_since` version pinning & SemVer validation,
//!    generic struct/enum field instantiation, and pattern enum encoding hashing.
//! 2. `CMP-04-01`: All 7 `ReflectUnaryOp` reflection queries (`struct_field_spans`,
//!    `struct_field_attributes`, `record_field_spans`, `enum_variant_spans`,
//!    `enum_variant_attributes`, `enum_variant_field_spans`, `reflect_callable`).
//! 3. `docs/cmtt/quotation-and-stages.md` single-hole rule: mutually exclusive branches
//!    (`if`/`else`, `match`) share the enclosing quote's single-hole limit (dual-hole
//!    branches rejected with E2401 + first-hole note, single-hole branch accepted).

use std::fs;
use std::path::{Path, PathBuf};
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
            "luna_fcu_w1_reflection_cache_{}",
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
        "luna_fcu_w1_reflection_{}_{}_{}",
        std::process::id(),
        n,
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create case dir");
    dir
}

fn check_source(name: &str, src: &str) -> (usize, String) {
    let dir = temp_case_dir(name);
    let src_path = dir.join("main.fl");
    fs::write(&src_path, src).expect("write source");
    let report = check_path_fcu(&src_path, &sysroot_dir(), shared_cache_dir(), 2)
        .expect("check_path_fcu should not panic");
    (report.error_count, report.diagnostics.join("\n"))
}

fn build_and_run_path(name: &str, input: &Path, cache_dir: &Path) -> (i32, String) {
    let out_dir = temp_case_dir(&format!("{name}_out"));
    let exe_path = out_dir.join(name);
    let _report = build_path_fcu(
        input,
        &sysroot_dir(),
        cache_dir,
        &exe_path,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("build `{name}` failed: {e}"));
    let output = Command::new(&exe_path)
        .output()
        .unwrap_or_else(|e| panic!("failed to run `{name}` binary: {e}"));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let code = output.status.code().unwrap_or(-1);
    assert!(
        output.status.success(),
        "binary `{name}` exited with {code}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    (code, stdout)
}

fn build_and_run_src(name: &str, src: &str) -> (i32, String) {
    let dir = temp_case_dir(name);
    let src_path = dir.join("main.fl");
    fs::write(&src_path, src).expect("write source");
    build_and_run_path(name, &src_path, shared_cache_dir())
}

#[test]
fn type_id_generic_instantiation_and_stable_since_e2e() {
    let src = r#"
use attrs.layout;
use attrs.version;
use builtin.{Type, u8, u32, u64, u128};
use meta;

pub struct Pair
where
    T: Type,
{
    tag: u32,
    value: T,
}

pub enum Either
where
    T: Type,
{
    left(u32),
    right(T),
}

^layout.base_type(u8)
^layout.width(8)
^layout.discrete_tag
pub enum OpcodeA {
    nop = 0x00,
    halt = 0x01,
}

^layout.base_type(u8)
^layout.width(8)
^layout.discrete_tag
pub enum OpcodeB {
    nop = 0x00,
    halt = 0xFF,
}

^version.stable_since("1.0.0")
pub struct Versioned {
    x: u32,
}

const ID_PAIR_U32: u128 = meta.type_id(Pair<u32>);
const ID_PAIR_U64: u128 = meta.type_id(Pair<u64>);
const ID_EITHER_U32: u128 = meta.type_id(Either<u32>);
const ID_EITHER_U64: u128 = meta.type_id(Either<u64>);
const ID_OP_A: u128 = meta.type_id(OpcodeA);
const ID_OP_B: u128 = meta.type_id(OpcodeB);
const ID_VER: u128 = meta.type_id(Versioned);

pub fn main() -> i32 {
    if ID_PAIR_U32 == 0u128 { return 1i32; }
    if ID_PAIR_U64 == 0u128 { return 2i32; }
    if ID_PAIR_U32 == ID_PAIR_U64 { return 3i32; }
    if ID_EITHER_U32 == 0u128 { return 4i32; }
    if ID_EITHER_U64 == 0u128 { return 5i32; }
    if ID_EITHER_U32 == ID_EITHER_U64 { return 6i32; }
    if ID_OP_A == 0u128 or ID_OP_B == 0u128 or ID_OP_A == ID_OP_B { return 7i32; }
    if ID_VER == 0u128 { return 8i32; }
    0i32
}
"#;
    let (code, _) = build_and_run_src("type_id_generic_and_stable", src);
    assert_eq!(code, 0);
}

#[test]
fn type_id_invalid_stable_since_rejected_e2e() {
    let src = r#"
use attrs.version;
use builtin.{u32, u128};
use meta;

^version.stable_since("not-a-semver")
pub struct BrokenVersion {
    x: u32,
}

const BAD_ID: u128 = meta.type_id(BrokenVersion);

pub fn main() -> i32 {
    if BAD_ID == 0u128 { 1i32 } else { 0i32 }
}
"#;
    let (err_count, diags) = check_source("type_id_bad_stable_since", src);
    assert!(
        err_count > 0,
        "invalid SemVer in `^attrs.version.stable_since` must fail check"
    );
    assert!(
        diags.contains("invalid-stable-since") || diags.contains("SemVer"),
        "expected stable_since validation error, got:\n{diags}"
    );
}

#[test]
fn type_id_cross_package_order_and_version_pinning_e2e() {
    let root = temp_case_dir("cross_pkg_type_id");
    let dep_model = root.join("dep_model");
    let dep_extra = root.join("dep_extra");
    let app_a = root.join("app_a");
    let app_b = root.join("app_b");

    fs::create_dir_all(dep_model.join("src")).unwrap();
    fs::create_dir_all(dep_extra.join("src")).unwrap();
    fs::create_dir_all(app_a.join("src")).unwrap();
    fs::create_dir_all(app_b.join("src")).unwrap();

    let write_dep_model = |version: &str| {
        fs::write(
            dep_model.join("package.fl"),
            format!(
                r#"pub const PACKAGE = {{
    namespace: "test.reflection",
    name: "dep_model",
    version: "{version}",
    entry: "src/lib.fl",
    implicit_prelude: false,
}}
"#
            ),
        )
        .unwrap();
        fs::write(
            dep_model.join("src/lib.fl"),
            r#"
use attrs.version;
use builtin.u32;

pub struct Unpinned {
    value: u32,
}

^version.stable_since("1.0.0")
pub struct Pinned {
    value: u32,
}
"#,
        )
        .unwrap();
    };

    fs::write(
        dep_extra.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.reflection",
    name: "dep_extra",
    version: "0.5.0",
    entry: "src/lib.fl",
    implicit_prelude: false,
}
"#,
    )
    .unwrap();
    fs::write(
        dep_extra.join("src/lib.fl"),
        r#"
use builtin.u64;

pub struct ExtraSpacer {
    pad: u64,
}
"#,
    )
    .unwrap();

    fs::write(
        app_a.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.reflection",
    name: "app_a",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {
        std: {
            namespace: "lang.flurry",
        },
        dep_model: {
            namespace: "test.reflection",
            version: ">=1.0.0",
            path: "../dep_model",
        },
    },
}
"#,
    )
    .unwrap();
    let app_main = r#"
use std.prelude.*;
use builtin.u128;
use meta;
use dep_model.{Pinned, Unpinned};

const ID_UNPINNED: u128 = meta.type_id(Unpinned);
const ID_PINNED: u128 = meta.type_id(Pinned);

pub fn main() -> i32 {
    println("{} {}", ID_UNPINNED, ID_PINNED)! { _ => builtin.control.runtime_abort() };
    0i32
}
"#;
    fs::write(app_a.join("src/main.fl"), app_main).unwrap();

    // `app_b` adds `dep_extra` BEFORE `dep_model` so `dep_model` receives a different `PackageId`!
    fs::write(
        app_b.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.reflection",
    name: "app_b",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {
        std: {
            namespace: "lang.flurry",
        },
        dep_extra: {
            namespace: "test.reflection",
            version: ">=0.5.0",
            path: "../dep_extra",
        },
        dep_model: {
            namespace: "test.reflection",
            version: ">=1.0.0",
            path: "../dep_model",
        },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        app_b.join("src/main.fl"),
        r#"
use std.prelude.*;
use builtin.u128;
use meta;
use dep_extra.ExtraSpacer;
use dep_model.{Pinned, Unpinned};

const ID_SPACER: u128 = meta.type_id(ExtraSpacer);
const ID_UNPINNED: u128 = meta.type_id(Unpinned);
const ID_PINNED: u128 = meta.type_id(Pinned);

pub fn main() -> i32 {
    if ID_SPACER == 0u128 { return 1i32; }
    println("{} {}", ID_UNPINNED, ID_PINNED)! { _ => builtin.control.runtime_abort() };
    0i32
}
"#,
    )
    .unwrap();

    write_dep_model("1.0.0");
    let cache_v1_a = root.join("cache_v1_a");
    let cache_v1_b = root.join("cache_v1_b");
    let (_, out_a_v1) = build_and_run_path("app_a_v1", &app_a, &cache_v1_a);
    let (_, out_b_v1) = build_and_run_path("app_b_v1", &app_b, &cache_v1_b);
    let pair_a_v1: Vec<&str> = out_a_v1.split_whitespace().collect();
    let pair_b_v1: Vec<&str> = out_b_v1.split_whitespace().collect();
    assert_eq!(pair_a_v1.len(), 2, "unexpected stdout: {out_a_v1}");
    assert_eq!(
        pair_a_v1, pair_b_v1,
        "TypeId across packages must be independent of PackageId assignment order"
    );

    // Upgrade `dep_model` from 1.0.0 to 2.0.0:
    // - `Unpinned` MUST change its `type_id`.
    // - `Pinned` (`^version.stable_since("1.0.0")`) MUST preserve its exact `type_id`!
    write_dep_model("2.0.0");
    let cache_v2 = root.join("cache_v2");
    let (_, out_a_v2) = build_and_run_path("app_a_v2", &app_a, &cache_v2);
    let pair_a_v2: Vec<&str> = out_a_v2.split_whitespace().collect();
    assert_eq!(pair_a_v2.len(), 2, "unexpected stdout: {out_a_v2}");
    assert_ne!(
        pair_a_v1[0], pair_a_v2[0],
        "Unpinned struct TypeId must change when package version upgrades from 1.0.0 to 2.0.0"
    );
    assert_eq!(
        pair_a_v1[1], pair_a_v2[1],
        "Pinned struct (`stable_since = 1.0.0`) TypeId must remain identical across 1.0.0 -> 2.0.0"
    );
}

#[test]
fn reflection_seven_ops_e2e() {
    let src = r#"
use builtin.{Integer, Symbol, Type, bool, i32, i64, u32};
use meta;

pub struct Widget {
    ^{ role: .primary }
    id: u32,
    active: bool,
}

pub enum Event {
    ping,
    ^{ priority: 5 }
    message(u32, bool),
}

typealias CtFn = comptime fn(u32) -> bool;
typealias UnsafeFn = unsafe fn(u32) -> i32;
typealias PlainFn = fn(u32, bool) -> i64;

pure comptime fn verify_reflection() -> bool {
    let s_spans = meta.struct_field_spans(Widget);
    if s_spans.len() != 2 { return false; }

    let s_attrs = meta.struct_field_attributes(Widget);
    if s_attrs.len() != 2 { return false; }
    let f0_role = s_attrs[0].get(.role, Symbol) match {
        s? => s == .primary,
        null => false,
    };
    if not f0_role { return false; }

    let sample_rec = { x: 1u32, y: true };
    let r_spans = meta.record_field_spans(sample_rec'type);
    if r_spans.len() != 2 { return false; }

    let ev_spans = meta.enum_variant_spans(Event);
    if ev_spans.len() != 2 { return false; }

    let ev_attrs = meta.enum_variant_attributes(Event);
    if ev_attrs.len() != 2 { return false; }
    let v1_prio = ev_attrs[1].get(.priority, Integer) match {
        p? => p == 5,
        null => false,
    };
    if not v1_prio { return false; }

    let evf_spans = meta.enum_variant_field_spans(Event);
    if evf_spans.len() != 2 { return false; }
    if evf_spans[0].len() != 0 or evf_spans[1].len() != 2 { return false; }

    let ct_ref = meta.reflect_callable(CtFn);
    if not ct_ref.is_comptime() or ct_ref.is_unsafe() { return false; }

    let u_ref = meta.reflect_callable(UnsafeFn);
    if u_ref.is_comptime() or not u_ref.is_unsafe() { return false; }

    let p_obj = meta.reflect_callable_object(PlainFn);
    let is_call = p_obj.get(.is_callable, bool) match {
        b? => b,
        null => false,
    };
    let ret_ok = p_obj.get(.return_type, Type) match {
        t? => t == i64,
        null => false,
    };
    let abi_ok = p_obj.get(.abi, Symbol) match {
        a? => a == .flurry,
        null => false,
    };
    is_call and ret_ok and abi_ok
}

const OK: bool = verify_reflection();

pub fn main() -> i32 {
    if OK { 0i32 } else { 1i32 }
}
"#;
    let (code, _) = build_and_run_src("reflection_seven_ops", src);
    assert_eq!(code, 0);
}

#[test]
fn cmtt_single_hole_rule_rejects_dual_branch_holes_and_accepts_single_branch_hole() {
    // 1. Positive: single hole inside one branch of `if` or `match` is valid.
    let pos_src = r#"
quote fn q1() -> i32 { 40i32 }

pure comptime fn one_hole_if(c: < |- i32 >) -> < flag: bool |- i32 > {
    '(if flag { ~<c> } else { 1i32 })
}

pure comptime fn one_hole_match() -> < k: i32 |- i32 > {
    '(k match {
        0i32 => q1(),
        _ => 2i32,
    })
}

pub fn main() -> i32 {
    const c_if = one_hole_if('(42i32));
    const c_match = one_hole_match();
    let t_flag = true;
    let f_flag = false;
    let k0 = 0i32;
    let k9 = 9i32;
    let a = ~[flag = t_flag]<c_if>;
    let b = ~[flag = f_flag]<c_if>;
    let c = ~[k = k0]<c_match>;
    let d = ~[k = k9]<c_match>;
    if a == 42i32 and b == 1i32 and c == 40i32 and d == 2i32 { 0i32 } else { 1i32 }
}
"#;
    let (code, _) = build_and_run_src("cmtt_single_branch_hole_pos", pos_src);
    assert_eq!(code, 0);

    // 2. Negative: two implicit `quote fn` calls in mutually exclusive `if`/`else` branches -> E2401!
    let (errs_if, diags_if) = check_source(
        "cmtt_dual_hole_if_branches",
        r#"
quote fn q1() -> i32 { 10i32 }
quote fn q2() -> i32 { 20i32 }

pure comptime fn two_branch_holes() -> < flag: bool |- i32 > {
    '(if flag { q1() } else { q2() })
}

pub fn main() -> i32 {
    const c = two_branch_holes();
    let flag = true;
    ~[flag = flag]<c>
}
"#,
    );
    assert!(
        errs_if > 0,
        "dual holes across if/else branches must be rejected per docs/cmtt/quotation-and-stages.md"
    );
    assert!(
        diags_if.contains("E2401") && diags_if.contains("at most one"),
        "expected E2401 single-hole diagnostic for if/else branches, got:\n{diags_if}"
    );

    // 3. Negative: two implicit `quote fn` calls in mutually exclusive `match` arms -> E2401!
    let (errs_match, diags_match) = check_source(
        "cmtt_dual_hole_match_arms",
        r#"
quote fn q1() -> i32 { 10i32 }
quote fn q2() -> i32 { 20i32 }

pure comptime fn two_match_holes() -> < k: i32 |- i32 > {
    '(k match {
        0i32 => q1(),
        _ => q2(),
    })
}

pub fn main() -> i32 {
    const c = two_match_holes();
    let k = 0i32;
    ~[k = k]<c>
}
"#,
    );
    assert!(
        errs_match > 0,
        "dual holes across match arms must be rejected per docs/cmtt/quotation-and-stages.md"
    );
    assert!(
        diags_match.contains("E2401") && diags_match.contains("at most one"),
        "expected E2401 single-hole diagnostic for match arms, got:\n{diags_match}"
    );

    // 4. Negative: mixed implicit `quote fn` in `if` branch + explicit splice in `else` branch -> E2401!
    let (errs_mixed, diags_mixed) = check_source(
        "cmtt_dual_hole_mixed_branches",
        r#"
quote fn q1() -> i32 { 10i32 }

pure comptime fn mixed_branch_holes(x: < |- i32 >) -> < flag: bool |- i32 > {
    '(if flag { q1() } else { ~<x> })
}

pub fn main() -> i32 {
    const c = mixed_branch_holes('(20i32));
    let flag = false;
    ~[flag = flag]<c>
}
"#,
    );
    assert!(
        errs_mixed > 0,
        "mixed implicit quote fn + explicit splice across branches must be rejected"
    );
    assert!(
        diags_mixed.contains("E2401") && diags_mixed.contains("at most one"),
        "expected E2401 single-hole diagnostic for mixed branches, got:\n{diags_mixed}"
    );
}
