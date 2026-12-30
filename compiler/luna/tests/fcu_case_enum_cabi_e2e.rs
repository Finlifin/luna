//! End-to-end regression suite for:
//! - Issue 0041: `case` pattern-functions enforce exhaustiveness (`E2301`) and pairwise
//!   disjointness / overlap rejection (`E2303`) independent of declaration order.
//! - Issue 0046: `^attrs.layout.discrete_tag` evaluates comptime encodings for overlap/duplicate
//!   checking (`E2105`) and registers `^attrs.layout.width(W)` fixed-bit enums in `pattern_enums`
//!   for use in `^attrs.packed.bit`.
//! - Issue 0042 (frontend): `^attrs.abi(.c)` rejects non-C-ABI types (`!E T`, non-pointer-niche
//!   `?T`, `str`, `packed.bit`, closures, plain Flurry `fn`, enums, tuples, ZSTs, multi-field
//!   aggregates) and implicit `quote` runtime environments while accepting valid C ABI signatures.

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

fn temp_case_dir(name: &str) -> TempDir {
    TempDir::new(name)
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

// ── Issue 0041: `case` pattern-functions exhaustiveness & overlap ─────────────

#[test]
fn issue_0041_case_pattern_fn_exhaustiveness_and_overlap() {
    // 1. Non-exhaustive single-param enum `case` fn (missing `.blue`).
    let non_exh_enum = r#"
enum Color { red, green, blue }

fn code(c: Color) -> i32;
fn code(case .red) -> i32 { 1i32 }
fn code(case .green) -> i32 { 2i32 }

fn main() -> i32 { code(Color.red) }
"#;
    let rep = check_source("0041_non_exh_enum", non_exh_enum);
    assert!(rep.error_count > 0, "missing `.blue` must fail check");
    assert!(
        rep.diagnostics.join("\n").contains("2301"),
        "expected E2301 non-exhaustive diagnostic, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 2. Non-exhaustive 2D `case` fn (missing `(case first?, case second?)`).
    let non_exh_2d = r#"
fn smaller(a: ?i32, b: ?i32) -> i32;
fn smaller(case null, case null) -> i32 { 10i32 }
fn smaller(case x?, case null) -> i32 { x }
fn smaller(case null, case y?) -> i32 { y }

fn main() -> i32 { smaller(7i32, null) }
"#;
    let rep2 = check_source("0041_non_exh_2d", non_exh_2d);
    assert!(rep2.error_count > 0, "missing `(x?, y?)` must fail check");
    assert!(
        rep2.diagnostics.join("\n").contains("2301"),
        "expected E2301 non-exhaustive diagnostic, got:\n{}",
        rep2.diagnostics.join("\n")
    );

    // 3a. Overlapping `case _` before `case v?` -> rejected with E2303.
    let overlap_wild_first = r#"
fn pick(x: ?i32) -> i32;
fn pick(case _) -> i32 { 99i32 }
fn pick(case v?) -> i32 { v }

fn main() -> i32 { pick(7i32) }
"#;
    let rep3a = check_source("0041_overlap_wild_first", overlap_wild_first);
    assert!(
        rep3a.error_count > 0,
        "overlapping `case _` + `case v?` must fail check"
    );
    assert!(
        rep3a.diagnostics.join("\n").contains("2303"),
        "expected E2303 overlap diagnostic, got:\n{}",
        rep3a.diagnostics.join("\n")
    );

    // 3b. Reverse order (`case v?` before `case _`) ALSO overlaps -> rejected with E2303!
    let overlap_wild_second = r#"
fn pick(x: ?i32) -> i32;
fn pick(case v?) -> i32 { v }
fn pick(case _) -> i32 { 99i32 }

fn main() -> i32 { pick(7i32) }
"#;
    let rep3b = check_source("0041_overlap_wild_second", overlap_wild_second);
    assert!(
        rep3b.error_count > 0,
        "overlapping `case v?` + `case _` must also fail check (order-independent)"
    );
    assert!(
        rep3b.diagnostics.join("\n").contains("2303"),
        "expected E2303 overlap diagnostic, got:\n{}",
        rep3b.diagnostics.join("\n")
    );

    // 3c. Partial 2D overlap `(case x?, case _)` with `(case _, case y?)` -> rejected E2303.
    let overlap_2d = r#"
fn combine(a: ?i32, b: ?i32) -> i32;
fn combine(case null, case null) -> i32 { 0i32 }
fn combine(case x?, case _) -> i32 { x }
fn combine(case _, case y?) -> i32 { y }

fn main() -> i32 { combine(1i32, 2i32) }
"#;
    let rep3c = check_source("0041_overlap_2d", overlap_2d);
    assert!(rep3c.error_count > 0, "partial 2D overlap must fail check");
    assert!(
        rep3c.diagnostics.join("\n").contains("2303"),
        "expected E2303 overlap diagnostic, got:\n{}",
        rep3c.diagnostics.join("\n")
    );

    // 4. Positive control: disjoint exhaustive single- and multi-param `case` fns at O0 and O2.
    let positive_src = r#"
enum Color { red, green, blue }

fn code(c: Color) -> i32;
fn code(case .red) -> i32 { 1i32 }
fn code(case .green) -> i32 { 2i32 }
fn code(case .blue) -> i32 { 4i32 }

fn smaller_present(first: ?i32, second: ?i32) -> i32;
fn smaller_present(case null, case null) -> i32 { 0i32 }
fn smaller_present(case first?, case null) -> i32 { first }
fn smaller_present(case null, case second?) -> i32 { second }
fn smaller_present(case first?, case second?) -> i32 {
    if first < second { first } else { second }
}

fn main() -> i32 {
    code(Color.red)
        + code(Color.green)
        + code(Color.blue)
        + smaller_present(null, null)
        + smaller_present(10i32, null)
        + smaller_present(null, 20i32)
        + smaller_present(7i32, 9i32)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let exit = build_and_run_exit_code("0041_positive", positive_src, opt);
        assert_eq!(exit, 44, "0041 positive control at {opt:?}");
    }
}

// ── Issue 0046: `discrete_tag` comptime encodings & width-only `packed.bit` ──

#[test]
fn issue_0046_enum_comptime_encoding_overlap_and_width_only_packed_bit() {
    // A1: Comptime integer encoding overlapping a bitvec pattern variant -> E2105.
    let p7_2 = r#"
comptime fn bad_code() -> u8 { 0xA5u8 }

^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum Packet {
    empty = bad_code(),
    data: 0xA (payload: BitVec<4>),
}

fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0046_p7_2_comptime_int_overlap", p7_2);
    assert!(r.error_count > 0, "p7_2 comptime int overlap must fail");
    assert!(
        r.diagnostics.join("\n").contains("2105"),
        "expected E2105 on p7_2, got:\n{}",
        r.diagnostics.join("\n")
    );

    // A2: Comptime Symbol encoding duplicate -> E2105.
    let p7_3 = r#"
comptime fn ready_code() -> Symbol { .wire_ready }

^attrs.layout.base_type(Symbol)
^attrs.layout.discrete_tag
enum Msg {
    ready = ready_code(),
    dup = .wire_ready,
}

fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0046_p7_3_comptime_sym_dup", p7_3);
    assert!(r.error_count > 0, "p7_3 comptime Symbol dup must fail");
    assert!(
        r.diagnostics.join("\n").contains("2105"),
        "expected E2105 on p7_3, got:\n{}",
        r.diagnostics.join("\n")
    );

    // A3: Comptime Symbol encoding colliding with pattern Symbol variant -> E2105.
    let p7_3b = r#"
comptime fn ready_code() -> Symbol { .wire_ready }

^attrs.layout.base_type(Symbol)
^attrs.layout.discrete_tag
enum Msg {
    ready = ready_code(),
    waiting: .wire_ready,
}

fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0046_p7_3b_sym_pattern_dup", p7_3b);
    assert!(
        r.error_count > 0,
        "comptime Symbol vs pattern Symbol dup must fail"
    );
    assert!(
        r.diagnostics.join("\n").contains("2105"),
        "expected E2105 on p7_3b, got:\n{}",
        r.diagnostics.join("\n")
    );

    // A4: Comptime integer encoding out of range for `width(2)` -> E2105.
    let out_of_range = r#"
comptime fn too_big() -> u8 { 4u8 }

^attrs.layout.width(2)
^attrs.layout.discrete_tag
enum Tag {
    a = 0,
    b = too_big(),
}

fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0046_width2_out_of_range", out_of_range);
    assert!(
        r.error_count > 0,
        "out-of-range comptime encoding for width(2) must fail"
    );
    assert!(
        r.diagnostics.join("\n").contains("2105"),
        "expected E2105 on width(2) out-of-range, got:\n{}",
        r.diagnostics.join("\n")
    );

    // B: `^attrs.layout.width(2) ^attrs.layout.discrete_tag` enum inside `^attrs.packed.bit`!
    let p7_5_pos = r#"
^attrs.layout.width(2)
^attrs.layout.discrete_tag
enum Tag {
    a = 0,
    b = 2,
}

^attrs.packed.bit
struct HasTag {
    t: Tag,
    pad: BitVec<6>,
}

comptime fn ok_code() -> u8 { 0x00u8 }

^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum Packet {
    empty = ok_code(),
    data: 0xA (payload: BitVec<4>),
}

fn main() -> i32 {
    if Type.size_of(HasTag) != 1usize {
        return 1i32;
    }
    let h = HasTag { t: Tag.b, pad: 0b000101 };
    let is_b = h.t match {
        .b => 40i32,
        .a => 10i32,
    };
    let p = Packet.empty;
    let pk = p match {
        .empty => 2i32,
        .data { payload } => payload.as(u8).as(i32),
    };
    is_b + pk
}
"#;
    let rep_pos = check_source("0046_p7_5_positive", p7_5_pos);
    assert_eq!(
        rep_pos.error_count,
        0,
        "p7_5 width-only discrete_tag enum in packed.bit must pass, got:\n{}",
        rep_pos.diagnostics.join("\n")
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let exit = build_and_run_exit_code("0046_p7_5_run", p7_5_pos, opt);
        assert_eq!(exit, 42, "0046 positive control at {opt:?}");
    }
}

// ── Issue 0042: `^attrs.abi(.c)` frontend FFI signature validation ───────────

#[test]
fn issue_0042_c_abi_rejects_non_ffi_types_and_quote_env() {
    let invalid_cases: &[(&str, &str)] = &[
        (
            "0042_err_result",
            r#"
enum MyErr { Fail }
^attrs.abi(.c)
pub fn c_err(x: i32) -> !MyErr i32 {
    if x == 0i32 { error MyErr.Fail } else { x }
}
fn main() -> i32 { 0i32 }
"#,
        ),
        (
            "0042_opt_i32",
            r#"
^attrs.abi(.c)
pub fn c_opt(x: ?i32) -> ?i32 { x }
fn main() -> i32 { 0i32 }
"#,
        ),
        (
            "0042_str",
            r#"
^attrs.abi(.c)
pub fn c_str(s: str) -> &s str { s }
fn main() -> i32 { 0i32 }
"#,
        ),
        (
            "0042_packed_bit",
            r#"
^attrs.packed.bit
struct Bits { a: bool, b: u3 }
^attrs.abi(.c)
pub fn c_bits(x: Bits) -> Bits { x }
fn main() -> i32 { 0i32 }
"#,
        ),
        (
            "0042_closure",
            r#"
^attrs.abi(.c)
pub fn c_closure(f: %c fn() -> i32) -> i32 where c: Type.vars.Closure { f() }
fn main() -> i32 { 0i32 }
"#,
        ),
        (
            "0042_plain_flurry_fn",
            r#"
^attrs.abi(.c)
pub fn c_fn(f: fn(i32) -> i32) -> i32 { f(1i32) }
fn main() -> i32 { 0i32 }
"#,
        ),
        (
            "0042_quote_env",
            r#"
struct Env { v: i32 }
^attrs.abi(.c)
pub fn with_env(x: i32) -> i32 where quote env: lift *Env {
    x + env.v.*
}
fn main() -> i32 { 0i32 }
"#,
        ),
        (
            "0042_zst_struct",
            r#"
struct Empty {}
^attrs.abi(.c)
pub fn take_empty(e: Empty) -> Empty { e }
fn main() -> i32 { 0i32 }
"#,
        ),
        (
            "0042_multi_field_aggregate",
            r#"
struct Big { a: i64, b: i64, c: i64 }
^attrs.abi(.c)
pub fn take_big(b: Big) -> Big { b }
fn main() -> i32 { 0i32 }
"#,
        ),
        (
            "0042_flurry_enum",
            r#"
enum Color { red, green }
^attrs.abi(.c)
pub fn take_color(c: Color) -> i32 { 0i32 }
fn main() -> i32 { 0i32 }
"#,
        ),
        (
            "0042_fn_ptr_type_opt_i32",
            r#"
pub fn take_cb(cb: ^attrs.abi(.c) fn(?i32) -> i32) -> i32 { 0i32 }
fn main() -> i32 { 0i32 }
"#,
        ),
    ];

    for (label, src) in invalid_cases {
        let rep = check_source(label, src);
        assert!(
            rep.error_count > 0,
            "Issue 0042 case `{label}` must be rejected, but passed with 0 errors"
        );
    }

    // Positive control: C primitives, raw pointers (including `*Big`), `void`, C fn ptr,
    // `c.ConstPtr<u8>` and nullable `?c.ConstPtr<u8>` must all pass and run cleanly.
    let valid_src = r#"
use std.ffi.c;

struct Big { a: i64, b: i64, c: i64 }

^attrs.abi(.c)
pub fn add_scalars(a: i32, b: i32) -> i32 { a + b }

^attrs.abi(.c)
pub fn read_big_ptr(p: *Big) -> i64 { p.a.* + p.b.* + p.c.* }

^attrs.abi(.c)
pub fn call_cb(cb: ^attrs.abi(.c) fn(i32, i32) -> i32, x: i32, y: i32) -> i32 {
    cb(x, y)
}

^attrs.abi(.c)
pub fn passthrough_cptr(p: ?c.ConstPtr<u8>) -> ?c.ConstPtr<u8> { p }

^attrs.abi(.c)
pub fn noop_void(_x: i32) -> void {}

fn main() -> i32 {
    let b = Big { a: 10i64, b: 12i64, c: 20i64 };
    noop_void(1i32);
    let _p = passthrough_cptr(null);
    let s1 = call_cb(add_scalars, 1i32, 2i32);
    let s2 = read_big_ptr(b.ref).as(i32);
    s2 + s1 - 3i32
}
"#;
    let rep_ok = check_source("0042_valid_c_abi", valid_src);
    assert_eq!(
        rep_ok.error_count,
        0,
        "valid C ABI signatures must pass, got:\n{}",
        rep_ok.diagnostics.join("\n")
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let exit = build_and_run_exit_code("0042_valid_c_abi_run", valid_src, opt);
        assert_eq!(exit, 42, "0042 valid C ABI at {opt:?}");
    }
}

#[test]
fn abi_objects_flow_through_wrappers_into_types_layout_and_reflection() {
    let valid = r#"
pure comptime fn foreign() -> meta.Object {
    meta.Object.empty().concat(attrs.abi(.c))
}
const layout = foreign();
^layout
struct Pair { a: i32, b: i32 }
^layout
union Word { u: u32, f: f32 }

^foreign()
pub fn sum(p: Pair) -> i32 { p.a + p.b }
^layout
pub fn invoke(cb: ^layout fn(Pair) -> i32, p: Pair) -> i32 { cb(p) }

pure comptime fn abi(s: Symbol) -> meta.Object { { note: s } }
fn ordinary(cb: ^abi(.c) fn(?i32) -> i32) -> i32 { cb(null) }

pure comptime fn check_layout() -> bool {
    meta.reflect_union(Word) match {
        info! => info.is_c_abi(),
        error _ => false,
    }
}
const layout_verified: bool = check_layout();
fn main() -> i32 {
    if layout_verified { invoke(sum, Pair { a: 40i32, b: 2i32 }) } else { 1i32 }
}
"#;
    let report = check_source("abi_object_forwarding", valid);
    assert_eq!(report.error_count, 0, "{}", report.diagnostics.join("\n"));
    assert_eq!(
        build_and_run_exit_code("abi_object_forwarding_run", valid, OptimizationLevel::O0),
        42
    );
    for (label, bad_type) in [
        ("abi_forwarded_invalid_input", "^foreign fn(?i32) -> i32"),
        (
            "abi_duplicate_type",
            "^foreign ^attrs.abi(.c) fn(i32) -> i32",
        ),
        ("abi_comptime_type", "^foreign comptime fn(i32) -> i32"),
        (
            "abi_invalid_convention",
            "^attrs.abi(.missing) fn(i32) -> i32",
        ),
    ] {
        let source = format!(
            "const foreign = attrs.abi(.c);\nfn f(cb: {bad_type}) {{}}\nfn main() -> i32 {{ 0i32 }}"
        );
        let report = check_source(label, &source);
        assert!(report.error_count > 0, "{label} unexpectedly accepted");
    }
}

#[test]
fn contextual_grouped_variants_keep_the_complete_path() {
    let src = r#"
enum Event { a.{ ready, inner.{ data(i32) } }, ab.{ ready }, stop }
fn read(e: Event) -> i32 = e match {
    .a.inner.data(n) => n,
    .a.ready => 1,
    .ab => 2,
    .stop => 0,
}
fn main() -> i32 = read(.a.inner.data(39)) + read(.a.ready) + read(.ab.ready);
"#;
    assert_eq!(
        build_and_run_exit_code("contextual_group", src, OptimizationLevel::O0),
        42
    );
}

#[test]
fn intrinsic_marker_checks_the_evaluated_object_and_attachment() {
    let good = check_source(
        "intrinsic_alias",
        "use attrs.compilation.intrinsic_enum as tags; ^tags enum Ops { a, b }",
    );
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
    for (src, reason) in [
        (
            "^attrs.compilation.intrinsic_enum struct Bad { x: i32 }",
            "only valid on enum",
        ),
        (
            "use attrs.compilation.intrinsic_enum as tags; ^tags fn bad() {}",
            "only valid on enum",
        ),
        (
            "^{ __flurry_intrinsic_enum: 1 } enum Bad { a, b }",
            "reserved attribute key",
        ),
    ] {
        let report = check_source("invalid_marker", src);
        assert!(
            report.diagnostics.join("\n").contains(reason),
            "{src}: {:?}",
            report.diagnostics
        );
    }
}

#[test]
fn issue_0382_and_0383_pattern_enum_niche_and_constant_encoding() {
    let src = r#"
use std.prelude.*;

^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
enum Ticket {
    at: 0b0 (index: BitVec<31>),
}

derive Clone, Copy, Eq for Ticket;

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
enum FullByte {
    lo: 0b0 (v: BitVec<7>),
    hi: 0b1 (v: BitVec<7>),
}

derive Clone, Copy, Eq for FullByte;

^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
enum Label {
    active = 47,
    other: 0b10 (value: BitVec<30>),
}

derive Clone, Copy, Eq for Label;

struct Boxed {
    label: Label,
    opt_ticket: ?Ticket,
}

impl Boxed {
    const ACTIVE: Self = Self { label: Label.active, opt_ticket: null }
    const OTHER: Self = Self { label: Label.other { value: 5 }, opt_ticket: Ticket.at { index: 0 } }
}

const CONST_NONE: ?Ticket = null;
const CONST_ZERO: ?Ticket = Ticket.at { index: 0 };

fn main() -> i32 {
    -- 0382: unused prefix serves as zero-cost optional niche, while exhaustive enum stays tagged.
    if Type.size_of(Ticket) != 4usize or Type.size_of(?Ticket) != 4usize {
        return 1i32;
    }
    if Type.size_of(FullByte) != 1usize or Type.size_of(?FullByte) != 2usize {
        return 2i32;
    }
    if Ticket.try_from(0x8000_0000u32).is_some() {
        return 3i32;
    }
    let none_rt: ?Ticket = null;
    let zero_rt: ?Ticket = Ticket.at { index: 0 };
    if none_rt.is_some() or zero_rt.is_none() {
        return 4i32;
    }
    if CONST_NONE.is_some() or CONST_ZERO.is_none() {
        return 5i32;
    }
    let z = zero_rt match {
        t? => t'bitvec.as(u32),
        null => 99u32,
    };
    if z != 0u32 {
        return 6i32;
    }
    if none_rt == zero_rt or zero_rt != CONST_ZERO or none_rt != CONST_NONE {
        return 7i32;
    }

    -- 0383: constant struct members preserve discrete pattern-enum encodings (unit and payload).
    let direct_active = Boxed { label: Label.active, opt_ticket: null }
    let stored_active = Boxed.ACTIVE;
    if direct_active.label'bitvec.as(u32) != 47u32 or stored_active.label'bitvec.as(u32) != 47u32 {
        return 8i32;
    }
    if stored_active.opt_ticket.is_some() {
        return 9i32;
    }
    let stored_other = Boxed.OTHER;
    if stored_other.label'bitvec.as(u32) != 0x8000_0005u32 {
        return 10i32;
    }
    if stored_other.opt_ticket.is_none() {
        return 11i32;
    }
    42i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let exit = build_and_run_exit_code("0382_0383_pattern_enum", src, opt);
        assert_eq!(exit, 42, "issue 0382/0383 failed at {opt:?}");
    }
}

#[test]
fn issue_0384_wrapped_enum_niche_propagation_and_boundaries() {
    let src = r#"
use std.prelude.*;

^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
enum Ticket {
    empty = 0,
    at: 0b01 (index: BitVec<30>),
}

derive Clone, Copy, Eq for Ticket;

struct Domain {}

struct Wrapper where D {
    raw: Ticket,
}

derive Clone, Copy, Eq for Wrapper<D> where D;

newtype Key = Ticket;

derive Clone, Copy for Key;

struct Outer {
    w: Wrapper<Domain>,
}

struct Pair {
    tag: u32,
    key: Key,
}

derive Clone, Copy for Pair;

struct HoldsOpt {
    inner: ?Ticket,
}

derive Clone, Copy for HoldsOpt;

struct DropGuard {
    ticket: Ticket,
    counter: *u32,
}

impl Drop for DropGuard {
    fn drop(*self) {
        self.counter.*.* = self.counter.*.* + 1u32;
    }
}

const CONST_W_NONE: ?Wrapper<Domain> = null;
const CONST_W_EMPTY: ?Wrapper<Domain> = Wrapper<Domain> { raw: Ticket.empty };

fn main() -> i32 {
    -- Direct, struct wrapper, newtype, nested struct, and multi-field struct all reuse Ticket's niche.
    if Type.size_of(?Ticket) != 4usize {
        return 1i32;
    }
    if Type.size_of(Wrapper<Domain>) != 4usize or Type.size_of(?Wrapper<Domain>) != 4usize {
        return 2i32;
    }
    if Type.size_of(Key) != 4usize or Type.size_of(?Key) != 4usize {
        return 3i32;
    }
    if Type.size_of(Outer) != 4usize or Type.size_of(?Outer) != 4usize {
        return 4i32;
    }
    if Type.size_of(Pair) != 8usize or Type.size_of(?Pair) != 8usize {
        return 5i32;
    }

    -- Soundness boundaries: outer absence must stay distinct from inner absence.
    if Type.size_of(??Wrapper<Domain>) != 8usize {
        return 6i32;
    }
    if Type.size_of(HoldsOpt) != 4usize or Type.size_of(?HoldsOpt) != 8usize {
        return 7i32;
    }

    -- Runtime construction, matching, extraction, and equality on ?Wrapper<Domain>.
    let w_none: ?Wrapper<Domain> = null;
    let w_empty: ?Wrapper<Domain> = Wrapper<Domain> { raw: Ticket.empty };
    let w_at: ?Wrapper<Domain> = Wrapper<Domain> { raw: Ticket.at { index: 19 } };
    if w_none.is_some() or w_empty.is_none() or w_at.is_none() {
        return 8i32;
    }
    if CONST_W_NONE.is_some() or CONST_W_EMPTY.is_none() {
        return 9i32;
    }
    if w_none != CONST_W_NONE or w_empty != CONST_W_EMPTY or w_none == w_empty {
        return 10i32;
    }
    let got_empty = w_empty match {
        w? => w.raw'bitvec.as(u32),
        null => 99u32,
    };
    let got_at = w_at match {
        w? => w.raw'bitvec.as(u32),
        null => 99u32,
    };
    if got_empty != 0u32 or got_at != 0x4000_0013u32 {
        return 11i32;
    }

    -- Runtime construction and extraction on ?Key and ?Pair.
    let k_none: ?Key = null;
    let k_some: ?Key = Key(Ticket.at { index: 7 });
    if k_none.is_some() or k_some.is_none() {
        return 12i32;
    }
    let p_none: ?Pair = null;
    let p_some: ?Pair = Pair { tag: 11u32, key: Key(Ticket.empty) };
    if p_none.is_some() or p_some.is_none() {
        return 13i32;
    }
    let p_tag = p_some match {
        p? => p.tag,
        null => 0u32,
    };
    if p_tag != 11u32 {
        return 14i32;
    }

    -- Outer vs inner absence on ?HoldsOpt and ??Wrapper<Domain>.
    let h_none: ?HoldsOpt = null;
    let h_some_null: ?HoldsOpt = HoldsOpt { inner: null };
    if h_none.is_some() or h_some_null.is_none() {
        return 15i32;
    }
    let inner_absent = h_some_null match {
        h? => h.inner.is_none(),
        null => false,
    };
    if not inner_absent {
        return 16i32;
    }

    -- Drop glue soundness for a Drop-bearing struct with structural pattern-enum niche.
    if Type.size_of(?DropGuard) != Type.size_of(DropGuard) {
        return 17i32;
    }
    var drops = 0u32;
    do {
        let g_none: ?DropGuard = null;
        let _ = g_none;
    }
    if drops != 0u32 {
        return 18i32;
    }
    do {
        let g_some: ?DropGuard = DropGuard { ticket: Ticket.empty, counter: drops.ref };
        let _ = g_some;
    }
    if drops != 1u32 {
        return 19i32;
    }
    42i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let exit = build_and_run_exit_code("0384_wrapped_enum_niche", src, opt);
        assert_eq!(exit, 42, "issue 0384 failed at {opt:?}");
    }
}

#[test]
fn integer_range_pattern_enum_abi_niche_and_runtime_checks() {
    // 1. Positive end-to-end runtime + comptime + niche + ABI verification at -O0 and -O2.
    let ok_src = r#"^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
pub enum TermId {
    a: 1,
    b: 2,
    other: 3 .. <u32.MAX>,
}
derive Clone, Copy for TermId;

pub struct WrappedTerm {
    id: TermId,
}

^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
pub enum NamedRange {
    zero: 0,
    rest: (1 .. <u32.MAX>) as raw,
}
derive Clone, Copy for NamedRange;

^attrs.layout.base_type(i8)
^attrs.layout.discrete_tag
pub enum SignedBand {
    neg: -10 ..= -1,
    zero: 0,
    pos: 1 ..= 10,
}
derive Clone, Copy for SignedBand;

^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
pub enum MixedByte {
    hi_a: 0xA (lo: BitVec<4>),
    low_or_mid: 0..0x20 or 0x40..0xA0,
    top: 0xB0..=0xFE,
}
derive Clone, Copy for MixedByte;

const C_A: TermId = TermId.a;
const C_OTHER: TermId = TermId.other(100u32);
const C_NONE: ?TermId = null;
const C_SOME: ?TermId = TermId.other(4294967294u32);

fn decode_term(id: TermId) -> u32 {
    id match {
        .a => 10u32,
        .b => 20u32,
        .other(raw) => raw,
    }
}

fn main() -> i32 {
    -- Zero-overhead single-u32 ABI and automatic ?TermId / ?WrappedTerm niche at u32.MAX.
    if Type.size_of(TermId) != 4usize or Type.size_of(?TermId) != 4usize {
        return 1i32;
    }
    if Type.size_of(?WrappedTerm) != 4usize {
        return 2i32;
    }
    if Type.size_of(NamedRange) != 4usize or Type.size_of(?NamedRange) != 4usize {
        return 3i32;
    }
    if Type.size_of(SignedBand) != 1usize or Type.size_of(?SignedBand) != 1usize {
        return 4i32;
    }
    if Type.size_of(MixedByte) != 1usize or Type.size_of(?MixedByte) != 1usize {
        return 5i32;
    }

    -- Constant encodings & optional constants.
    if C_A.as(u32) != 1u32 or C_OTHER.as(u32) != 100u32 {
        return 6i32;
    }
    if C_NONE.is_some() or C_SOME.is_none() {
        return 7i32;
    }
    let some_raw = C_SOME match {
        t? => decode_term(t),
        null => 0u32,
    };
    if some_raw != 4294967294u32 {
        return 8i32;
    }

    -- Runtime construction, matching, and .as(u32).
    let t_a = TermId.a;
    let t_b = TermId.b;
    let t_min = TermId.other(3u32);
    let t_max = TermId.other(u32.MAX - 1u32);
    if decode_term(t_a) != 10u32 or decode_term(t_b) != 20u32 {
        return 9i32;
    }
    if decode_term(t_min) != 3u32 or decode_term(t_max) != 4294967294u32 {
        return 10i32;
    }
    if t_min.as(u32) != 3u32 or t_max.as(u32) != 4294967294u32 {
        return 11i32;
    }

    -- Checked try_from accepts valid encodings and rejects uncovered holes (0 and u32.MAX).
    if TermId.try_from(0u32).is_some() or TermId.try_from(u32.MAX).is_some() {
        return 12i32;
    }
    let tf_a = TermId.try_from(1u32) match {
        t? => decode_term(t),
        null => 0u32,
    };
    let tf_o = TermId.try_from(777u32) match {
        t? => decode_term(t),
        null => 0u32,
    };
    if tf_a != 10u32 or tf_o != 777u32 {
        return 13i32;
    }

    -- Named `as` binding payload.
    let nr = NamedRange.rest { raw: 55u32 };
    let nr_val = nr match {
        .zero => 0u32,
        .rest { raw } => raw,
    };
    if nr_val != 55u32 or nr.as(u32) != 55u32 {
        return 14i32;
    }

    -- Signed i8 range crossing negative/zero/positive.
    let sn = SignedBand.neg(-7i8);
    let sp = SignedBand.pos(9i8);
    let s_sum = (sn match { .neg(v) => v, .zero => 0i8, .pos(v) => v })
        + (sp match { .neg(v) => v, .zero => 0i8, .pos(v) => v });
    if s_sum != 2i8 {
        return 15i32;
    }

    -- Mixed BitVec + or-range + range enum.
    let mb1 = MixedByte.hi_a { lo: 5 };
    let mb2 = MixedByte.low_or_mid(0x55u8);
    let mb3 = MixedByte.top(0xFEu8);
    if mb1.as(u8) != 0xA5u8 or mb2.as(u8) != 0x55u8 or mb3.as(u8) != 0xFEu8 {
        return 16i32;
    }
    if MixedByte.try_from(0x30u8).is_some() or MixedByte.try_from(0xFFu8).is_some() {
        return 17i32;
    }
    let mb2_out = mb2 match {
        .hi_a { lo } => lo.as(u8),
        .low_or_mid(v) => v,
        .top(v) => v,
    };
    if mb2_out != 0x55u8 {
        return 18i32;
    }

    42i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let exit = build_and_run_exit_code("range_pattern_enum_ok", ok_src, opt);
        assert_eq!(exit, 42, "range pattern enum failed at {opt:?}");
    }

    // 2. Runtime out-of-range construction MUST trap (not return 0).
    let trap_src = r#"^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
pub enum TermId {
    a: 1,
    b: 2,
    other: 3 .. <u32.MAX>,
}

fn make_other(x: u32) -> TermId {
    TermId.other(x)
}

fn main() -> i32 {
    var bad = 2u32;
    let t = make_other(bad);
    t.as(u32).as(i32)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let dir = temp_case_dir("range_pattern_enum_trap");
        let path = dir.join("case.fl");
        let bin = dir.join("case_bin");
        fs::write(&path, trap_src).unwrap();
        let opts = FcuBuildOptions {
            opt_level: opt,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        };
        build_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), &bin, opts)
            .unwrap_or_else(|e| panic!("trap case build failed ({opt:?}): {e}"));
        let out = Command::new(&bin).output().expect("run trap case");
        assert!(
            !out.status.success(),
            "out-of-range TermId.other(2) MUST trap at runtime ({opt:?}), got status {:?}",
            out.status
        );
    }

    // 3. Compile-time overlap / empty / out-of-bounds rejections (`E2105`).
    let reject_cases: &[(&str, &str)] = &[
        (
            "overlap_const_range",
            r#"^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum E { a: 5, other: 3..10 }
"#,
        ),
        (
            "overlap_range_range",
            r#"^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum E { r1: 1..=10, r2: 10..20 }
"#,
        ),
        (
            "overlap_bitvec_range",
            r#"^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum E { hi: 0xA (lo: BitVec<4>), other: 0x90..=0xA0 }
"#,
        ),
        (
            "empty_range",
            r#"^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum E { empty: 10..10 }
"#,
        ),
        (
            "oob_endpoint",
            r#"^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum E { bad: 0..256 }
"#,
        ),
    ];
    for (label, src) in reject_cases {
        let rep = check_source(label, src);
        let diag = rep.diagnostics.join("\n");
        assert!(
            rep.error_count > 0 && diag.contains("E2105"),
            "expected E2105 for `{label}`, got (errors={}):\n{diag}",
            rep.error_count
        );
    }

    // 4. Comptime out-of-range construction MUST be rejected at compile time.
    let comptime_oob = r#"^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum TermId {
    a: 1,
    b: 2,
    other: 3 .. <u32.MAX>,
}
const BAD: TermId = TermId.other(2u32);
"#;
    let rep_oob = check_source("comptime_range_oob", comptime_oob);
    assert!(
        rep_oob.error_count > 0,
        "expected compile error for out-of-range comptime TermId.other(2), got 0 errors"
    );
}
