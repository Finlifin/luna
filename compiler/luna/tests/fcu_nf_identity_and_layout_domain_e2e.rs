//! End-to-end regression tests for:
//! - Issue 0017 (NF1 `typealias` transparency, NF2 generic error dispatch identity at O0/O2,
//!   NF3 named/positional variadic normal-form argument validation and canonical collection
//!   across `Pack`, `TaggedPack`, and `Tuple`).
//! - Issue 0018 Q1 & Q2 (`Type.*` layout query argument domain checking at `check` stage,
//!   rejecting ordinary values and value-tuples of types with E2202 while preserving `v'type`,
//!   `Type.of(v)`, grouping `(u8)`, and legal `Type` variables).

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

fn check_source(name: &str, src: &str) -> (usize, String) {
    let dir = temp_case_dir(name);
    let src_path = dir.join("main.fl");
    fs::write(&src_path, src).expect("write source");
    match check_path_fcu(&src_path, &sysroot_dir(), shared_cache_dir(), 2) {
        Ok(report) => (report.error_count, report.diagnostics.join("\n")),
        Err(err) => (1, err),
    }
}

fn assert_check_rejects(name: &str, src: &str, expected_substrings: &[&str]) {
    let (err_count, diags) = check_source(name, src);
    assert!(
        err_count > 0,
        "case `{name}` was expected to be rejected at check stage, but succeeded!\nsource:\n{src}"
    );
    for forbidden in ["TermId(", "DeclId(", "Primitive(", "Rigid {"] {
        assert!(
            !diags.contains(forbidden),
            "case `{name}` diagnostic leaked internal representation `{forbidden}`:\n{diags}"
        );
    }
    for sub in expected_substrings {
        assert!(
            diags.contains(sub),
            "case `{name}` diagnostics missing `{sub}`:\n{diags}"
        );
    }
}

fn build_and_run_opt(name: &str, src: &str, opt: OptimizationLevel) -> i32 {
    let tag = match opt {
        OptimizationLevel::O0 => "o0",
        OptimizationLevel::O2 => "o2",
        _ => "ox",
    };
    let dir = temp_case_dir(&format!("{name}_{tag}"));
    let src_path = dir.join("main.fl");
    let out_bin = dir.join("app");
    fs::write(&src_path, src).expect("write source");
    let opts = FcuBuildOptions {
        opt_level: opt,
        lto_mode: LtoMode::None,
        jobs: 2,
        ..FcuBuildOptions::default()
    };
    let _report = build_path_fcu(
        &src_path,
        &sysroot_dir(),
        shared_cache_dir(),
        &out_bin,
        opts,
    )
    .unwrap_or_else(|e| panic!("case `{name}` ({tag}) failed to build: {e}\nsource:\n{src}"));
    let status = Command::new(&out_bin)
        .status()
        .expect("execute built binary");
    status.code().unwrap_or(-1)
}

fn assert_runs_same_at_o0_and_o2(name: &str, src: &str, expected_exit: i32) {
    let o0 = build_and_run_opt(name, src, OptimizationLevel::O0);
    assert_eq!(
        o0, expected_exit,
        "case `{name}` O0 exit mismatch (expected {expected_exit}, got {o0})"
    );
    let o2 = build_and_run_opt(name, src, OptimizationLevel::O2);
    assert_eq!(
        o2, expected_exit,
        "case `{name}` O2 exit mismatch (expected {expected_exit}, got {o2})"
    );
}

// ── Issue 0017 · NF1: typealias transparency & list value canonicalization ───

#[test]
fn nf1_typealias_transparency_for_pack_tuple_and_tagged_pack() {
    let src = r#"
pure comptime fn Pack<...Es: meta.List<Type>> -> Type { i32 }
pure comptime fn TaggedPack<T, value: T, ...Es: meta.List<Type>> -> Type { T }
pure comptime fn same(x: Type, y: Type) -> bool = x == y;

const items: meta.List<Type> = [u8, u64];
const reversed: meta.List<Type> = [u64, u8];
const empty_list: meta.List<Type> = [];

typealias P_Lit = Pack<.Es = [u8, u64]>;
typealias P_Rev = Pack<.Es = [u64, u8]>;
typealias P_Short = Pack<.Es = [u8]>;
typealias P_Pos = Pack<u8, u64>;
typealias P_Items = Pack<.Es = items>;
typealias P_EmptyPos = Pack<>;
typealias P_EmptyLit = Pack<.Es = []>;
typealias P_EmptyConst = Pack<.Es = empty_list>;

typealias T_Lit = Tuple<.Es = [u8, u64]>;
typealias T_Rev = Tuple<.Es = [u64, u8]>;
typealias T_Pos = Tuple<u8, u64>;
typealias T_Items = Tuple<.Es = items>;
typealias T_EmptyPos = Tuple<>;
typealias T_EmptyLit = Tuple<.Es = []>;

typealias TP_Pos = TaggedPack<u8, 9u8, u8, u64>;
typealias TP_Lit = TaggedPack<u8, 9u8, .Es = [u8, u64]>;
typealias TP_Items = TaggedPack<u8, 9u8, .Es = items>;
typealias TP_NamedFirst = TaggedPack<.Es = [u8, u64], u8, 9u8>;
typealias TP_Rev = TaggedPack<u8, 9u8, .Es = reversed>;
typealias TP_DiffVal = TaggedPack<u8, 10u8, .Es = [u8, u64]>;

const ok_pack_neq_direct = not same(Pack<.Es = [u8, u64]>, Pack<.Es = [u64, u8]>);
const ok_pack_neq_alias = not same(P_Lit, P_Rev);
const ok_pack_len_alias = not same(P_Lit, P_Short);
const ok_pack_eq_lit_items_direct = same(Pack<.Es = [u8, u64]>, Pack<.Es = items>);
const ok_pack_eq_lit_items_alias = same(P_Lit, P_Items);
const ok_pack_eq_pos_lit_direct = same(Pack<u8, u64>, Pack<.Es = [u8, u64]>);
const ok_pack_eq_pos_lit_alias = same(P_Pos, P_Lit);
const ok_pack_eq_pos_items = same(P_Pos, P_Items);
const ok_pack_eq_direct_vs_alias = same(Pack<u8, u64>, P_Lit) and same(Pack<.Es = items>, P_Pos);
const ok_pack_empty = same(P_EmptyPos, P_EmptyLit) and same(P_EmptyLit, P_EmptyConst) and same(Pack<>, P_EmptyPos);
const ok_pack_no_unfold = not same(P_Lit, i32);

const ok_tuple_neq = not same(T_Lit, T_Rev) and not same(Tuple<.Es = [u8, u64]>, Tuple<.Es = [u64, u8]>);
const ok_tuple_eq = same(T_Pos, T_Lit) and same(T_Lit, T_Items) and same(Tuple<u8, u64>, T_Items) and same(T_EmptyPos, T_EmptyLit);

const ok_tagged_eq = same(TP_Pos, TP_Lit) and same(TP_Lit, TP_Items) and same(TP_Items, TP_NamedFirst) and same(TaggedPack<u8, 9u8, u8, u64>, TP_Lit);
const ok_tagged_neq = not same(TP_Lit, TP_Rev) and not same(TP_Lit, TP_DiffVal);

fn main() -> i32 {
    if ok_pack_neq_direct
        and ok_pack_neq_alias
        and ok_pack_len_alias
        and ok_pack_eq_lit_items_direct
        and ok_pack_eq_lit_items_alias
        and ok_pack_eq_pos_lit_direct
        and ok_pack_eq_pos_lit_alias
        and ok_pack_eq_pos_items
        and ok_pack_eq_direct_vs_alias
        and ok_pack_empty
        and ok_pack_no_unfold
        and ok_tuple_neq
        and ok_tuple_eq
        and ok_tagged_eq
        and ok_tagged_neq
    {
        1i32
    } else {
        0i32
    }
}
"#;
    assert_runs_same_at_o0_and_o2("nf1_transparency", src, 1);
}

// ── Issue 0017 · NF2: generic error dispatch identity (O0 & O2) ──────────────

fn make_nf2_case(head: &str, left_args: &str, right_args: &str) -> String {
    format!(
        r#"
pure comptime fn Pack<...Es: meta.List<Type>> -> Type {{ i32 }}
pure comptime fn TaggedPack<T, value: T, ...Es: meta.List<Type>> -> Type {{ T }}
const items: meta.List<Type> = [u8, u64];
const reversed: meta.List<Type> = [u64, u8];
typealias Left = {head}<{left_args}>;
typealias Right = {head}<{right_args}>;
enum LabelErr
where T: Type
{{
    Hit,
}}
fn make(b: bool) -> ![LabelErr<Left>, LabelErr<Right>] i32 {{
    if b {{ return error LabelErr<Left>.Hit; }}
    error LabelErr<Right>.Hit
}}
fn tag(b: bool) -> i32 {{
    make(b)! {{
        LabelErr<Right>.Hit => 2i32,
        _ => 1i32,
    }}
}}
fn main() -> i32 {{ tag(true) * 10i32 + tag(false) }}
"#
    )
}

#[test]
fn nf2_generic_error_dispatch_identity_pack_tuple_and_tagged_pack() {
    let cases: &[(&str, &str, &str, &str, i32)] = &[
        // All 7 table rows for Pack
        (
            "pack_rev_lit",
            "Pack",
            ".Es = [u8, u64]",
            ".Es = [u64, u8]",
            12,
        ),
        ("pack_len_lit", "Pack", ".Es = [u8, u64]", ".Es = [u8]", 12),
        ("pack_pos_vs_lit", "Pack", "u8, u64", ".Es = [u8, u64]", 22),
        ("pack_pos_vs_items", "Pack", "u8, u64", ".Es = items", 22),
        (
            "pack_lit_vs_items",
            "Pack",
            ".Es = [u8, u64]",
            ".Es = items",
            22,
        ),
        ("pack_pos_rev", "Pack", "u8, u64", "u64, u8", 12),
        (
            "pack_items_vs_rev",
            "Pack",
            ".Es = items",
            ".Es = reversed",
            12,
        ),
        // Mirror key rows for Tuple
        (
            "tuple_rev_lit",
            "Tuple",
            ".Es = [u8, u64]",
            ".Es = [u64, u8]",
            12,
        ),
        (
            "tuple_pos_vs_lit",
            "Tuple",
            "u8, u64",
            ".Es = [u8, u64]",
            22,
        ),
        (
            "tuple_lit_vs_items",
            "Tuple",
            ".Es = [u8, u64]",
            ".Es = items",
            22,
        ),
        // Prefixed user TaggedPack
        (
            "tagged_pos_vs_lit",
            "TaggedPack",
            "u8, 9u8, u8, u64",
            "u8, 9u8, .Es = [u8, u64]",
            22,
        ),
        (
            "tagged_lit_vs_rev",
            "TaggedPack",
            "u8, 9u8, .Es = [u8, u64]",
            "u8, 9u8, .Es = [u64, u8]",
            12,
        ),
    ];

    for &(label, head, left, right, expected) in cases {
        let src = make_nf2_case(head, left, right);
        assert_runs_same_at_o0_and_o2(&format!("nf2_{label}"), &src, expected);
    }
}

// ── Issue 0017 · NF3: named/positional validation & direct positional collect ─

#[test]
fn nf3_rejects_invalid_named_and_variadic_args_in_alias_and_direct_expr() {
    let invalid_args: &[(&str, &str)] = &[
        ("unknown_name", ".Other = [u8, u64]"),
        ("duplicate_named", ".Es = [u8], .Es = [u64]"),
        ("mix_pos_then_named", "u8, .Es = [u64]"),
        ("mix_named_then_pos", ".Es = [u64], u8"),
        ("non_type_list_elem", ".Es = [3i32]"),
        ("non_list_full_pack", ".Es = u8"),
        ("non_type_positional", "3i32"),
    ];

    for head in ["Pack", "Tuple"] {
        for &(tag, bad_args) in invalid_args {
            let alias_src = format!(
                r#"
pure comptime fn Pack<...Es: meta.List<Type>> -> Type {{ i32 }}
typealias A = {head}<{bad_args}>;
pure comptime fn same(x: Type, y: Type) -> bool = x == y;
const eq = same(A, A);
fn main() -> i32 {{ if eq {{ 1i32 }} else {{ 0i32 }} }}
"#
            );
            assert_check_rejects(&format!("nf3_alias_{head}_{tag}"), &alias_src, &[]);

            let direct_src = format!(
                r#"
pure comptime fn Pack<...Es: meta.List<Type>> -> Type {{ i32 }}
pure comptime fn same(x: Type, y: Type) -> bool = x == y;
const eq = same({head}<{bad_args}>, {head}<.Es = [u8, u64]>);
fn main() -> i32 {{ if eq {{ 1i32 }} else {{ 0i32 }} }}
"#
            );
            assert_check_rejects(&format!("nf3_direct_{head}_{tag}"), &direct_src, &[]);
        }
    }
}

#[test]
fn nf3_accepts_direct_positional_variadic_collection_for_user_heads() {
    let src = r#"
pure comptime fn Pack<...Es: meta.List<Type>> -> Type { i32 }
pure comptime fn TaggedPack<T, value: T, ...Es: meta.List<Type>> -> Type { T }
pure comptime fn same(x: Type, y: Type) -> bool = x == y;

const eq_pack = same(Pack<u8, u64>, Pack<u8, u64>);
const eq_pack_named = same(Pack<u8, u64>, Pack<.Es = [u8, u64]>);
const eq_tagged = same(TaggedPack<u8, 9u8, bool, u32>, TaggedPack<u8, 9u8, .Es = [bool, u32]>);

fn main() -> i32 {
    if eq_pack and eq_pack_named and eq_tagged { 1i32 } else { 0i32 }
}
"#;
    assert_runs_same_at_o0_and_o2("nf3_direct_positional", src, 1);
}

// ── Issue 0018 · Q1 & Q2: Type.* layout query argument domain checks ─────────

#[test]
fn q1_and_q2_reject_non_type_values_and_type_value_tuples_at_check_stage() {
    let bad_cases: &[(&str, &str)] = &[
        // Q1: ordinary literals and locals
        (
            "lit_i32_size",
            "fn main() -> i32 { Type.size_of(9i32).as(i32) }",
        ),
        (
            "lit_i32_align",
            "fn main() -> i32 { Type.align_of(9i32).as(i32) }",
        ),
        (
            "lit_i32_stride",
            "fn main() -> i32 { Type.stride_of(9i32).as(i32) }",
        ),
        (
            "lit_i32_bit_width",
            "fn main() -> i32 { Type.bit_width_of(9i32).as(i32) }",
        ),
        (
            "lit_bool_size",
            "fn main() -> i32 { Type.size_of(true).as(i32) }",
        ),
        (
            "lit_str_size",
            r#"fn main() -> i32 { Type.size_of("abc").as(i32) }"#,
        ),
        (
            "local_val_size",
            "fn main() -> i32 { let v = 9i32; Type.size_of(v).as(i32) }",
        ),
        (
            "local_val_align",
            "fn main() -> i32 { let v = 9i32; Type.align_of(v).as(i32) }",
        ),
        (
            "local_val_stride",
            "fn main() -> i32 { let v = 9i32; Type.stride_of(v).as(i32) }",
        ),
        (
            "local_val_bit_width",
            "fn main() -> i32 { let v = 9i32; Type.bit_width_of(v).as(i32) }",
        ),
        (
            "const_lit_i32_size",
            "const n = Type.size_of(9i32);\nfn main() -> i32 { n.as(i32) }",
        ),
        // Q2: tuple values of types and empty unit value
        (
            "tuple_of_types",
            "fn main() -> i32 { Type.size_of((u8, u64)).as(i32) }",
        ),
        (
            "single_tuple_of_type",
            "fn main() -> i32 { Type.size_of((u8,)).as(i32) }",
        ),
        (
            "unit_value",
            "fn main() -> i32 { Type.size_of(()).as(i32) }",
        ),
        (
            "tuple_of_values",
            "fn main() -> i32 { Type.size_of((1u8, 2u64)).as(i32) }",
        ),
        // field_offset_of domain check on subject
        (
            "field_offset_val_subject",
            "fn main() -> i32 { Type.field_offset_of(9i32, .a).as(i32) }",
        ),
    ];

    for &(name, src) in bad_cases {
        assert_check_rejects(&format!("q12_{name}"), src, &["E2202", "expected `Type`"]);
    }

    assert_check_rejects(
        "q12_field_offset_non_sym_field",
        "struct P { a: u8 }\nfn main() -> i32 { Type.field_offset_of(P, 1i32).as(i32) }",
        &["E2202", "expected `Symbol`"],
    );
}

#[test]
fn q1_and_q2_preserve_valid_type_queries_grouping_type_of_and_type_params() {
    let src = r#"
pure comptime fn measure(t: Type) -> usize = Type.size_of(t);

const c_group = Type.size_of((u8));
const c_via_fn = measure((u8));
const c_i32 = Type.size_of(i32);

fn main() -> i32 {
    let v = 9i32;
    let s_v_type = Type.size_of(v'type);
    let a_v_type = Type.align_of(v'type);
    let st_v_type = Type.stride_of(v'type);
    let bw_v_type = Type.bit_width_of(v'type);
    let s_group = Type.size_of((u8));
    let s_type_of = Type.size_of(Type.of(v));
    if c_group == 1usize
        and c_via_fn == 1usize
        and c_i32 == 4usize
        and s_v_type == 4usize
        and a_v_type == 4usize
        and st_v_type == 4usize
        and bw_v_type == 32usize
        and s_group == 1usize
        and s_type_of == 4usize
    {
        1i32
    } else {
        0i32
    }
}
"#;
    assert_runs_same_at_o0_and_o2("q12_valid_controls", src, 1);
}

// Issue 0225. Nominal identity is determined by the declaration and its bound inputs.
#[test]
fn nominal_application_orders_explicit_inputs_before_dependent_defaults() {
    let src = r#"
struct Pair where A: Type, B: Type { a: A, b: B }
struct Repeated where A: Type, .B: Type = A { a: A, b: B }
struct FixedBuf where T: Type, .N: usize = 4usize { data: Array<T, N> }

pure comptime fn NamedPair(a: Type, b: Type) -> Type {
    Pair<.B = b, .A = a>
}
pure comptime fn Repeat(a: Type) -> Type {
    Repeated<a>
}
pure comptime fn InOrder() -> Type {
    var i = 0usize;
    Pair<.B = do { i = i + 1usize; if i == 1usize { u64 } else { u16 } },
         .A = do { i = i + 1usize; if i == 2usize { u8 } else { u32 } }>
}
const RIGHT = NamedPair(u8, u64) == Pair<u8, u64>;
const WRONG = NamedPair(u8, u64) == Pair<u64, u8>;
const ORDERED = InOrder() == Pair<u8, u64>;
const REPEATED = Repeat(u16) == Repeated<u16, .B = u16>;
pure comptime fn Buffer(t: Type) -> Type { FixedBuf<t> }
const SIZE: usize = Type.size_of(FixedBuf<u32>);
const COMPUTED: usize = Type.size_of(Buffer(u32));
pure comptime fn measure(t: Type) -> usize { Type.size_of(FixedBuf<t, .N = 2usize>) }
const SMALL: usize = measure(u16);
struct NeedCopy where T: Type, requires T :- Copy { val: T }
pure comptime fn Checked(t: Type) -> Type { NeedCopy<t> }
const ACCEPTED = Checked(u16) == NeedCopy<u16>;
newtype Tagged<T, value: T> = T;
pure comptime fn Selected(t: Type, flag: bool) -> Type { Tagged<.value = flag, .T = t> }
const TAG = Selected(bool, true) == Tagged<bool, true>;
newtype Flags<a: bool, b: bool> = bool;
pure comptime fn Pack(a: bool) -> Type {
    var seen = false;
    let result = Flags<...do { seen = not seen; (a, seen) }>;
    if seen { result } else { bool }
}
const SPREAD = Pack(false) == Flags<false, true>;
pure comptime fn Pick(t: Type, early: bool) -> Type {
    Pair<.B = do { if early { return t; } u16 }, .A = t>
}
const EXIT = Pick(u32, true) == u32 and Pick(u32, false) == Pair<u32, u16>;

pub fn main() -> i32 {
    if not RIGHT or WRONG { return 1; }
    if not ORDERED { return 2; }
    if not REPEATED { return 3; }
    if SIZE != 16usize or COMPUTED != 16usize or SMALL != 4usize { return 4; }
    if not ACCEPTED or not TAG { return 5; }
    if not SPREAD or not EXIT { return 6; }
    0
}
"#;
    assert_runs_same_at_o0_and_o2("nominal_inputs", src, 0);
}

#[test]
fn nominal_application_keeps_quoted_defaults_across_comptime_and_runtime() {
    let src = r#"
use std.collections.Vec;
use std.mem.{Box, DefaultAllocator};

pure comptime fn PickVec(b: bool) -> Type {
    if b { Vec<u64> } else { i32 }
}

const V = Vec<u64> == Vec<u64, .A = DefaultAllocator, .allocator = DefaultAllocator.default>;
const B = Box<u32> == Box<u32, .allocator = DefaultAllocator.default, .A = DefaultAllocator>;
const PICKED = PickVec(true) == Vec<u64, .A = DefaultAllocator, .allocator = DefaultAllocator.default>;

fn length(v: PickVec(true)) -> usize { v.len() }
fn deferred(comptime b: bool, v: defer PickVec(b)) -> usize {
    inline if b { v.len() } else { v.as(usize) }
}
pub fn main() -> i32 {
    if not V or not B or not PICKED { return 1; }
    var v = Vec<u64>.new();
    v.push(10u64);
    if length(v) != 1usize { return 2; }
    var w = Vec<u64>.new();
    w.push(1u64);
    if deferred(true, w) != 1usize { return 3; }
    0
}
"#;
    assert_runs_same_at_o0_and_o2("nominal_allocator", src, 0);
}

#[test]
fn nominal_application_rejects_invalid_arguments_and_transposed_values() {
    for (name, args, diag) in [
        ("few", "u8", "E2267"),
        ("many", "u8, u16, u32", "E2267"),
        ("duplicate", "u8, .A = u16, .B = u32", "E2266"),
        ("unknown", "u8, .C = u16", "E2266"),
        ("wrong_domain", "u8, 9u64", "E2202"),
    ] {
        let src = format!(
            "struct Pair where A: Type, B: Type {{ a: A, b: B }}\n\
             pure comptime fn Make() -> Type {{ Pair<{args}> }}\n\
             const SIZE: usize = Type.size_of(Make());\n\
             pub fn main() -> i32 {{ SIZE.as(i32) }}"
        );
        assert_check_rejects(name, &src, &[diag]);
    }
    assert_check_rejects(
        "explicit_arguments",
        r#"
struct Wrapper where T: Type { value: T }
pub fn main() -> i32 {
    let x: Wrapper<u8> = Wrapper<u64> { value: 7u64 };
    x.value.as(i32)
}
"#,
        &["E2202", "Wrapper"],
    );
    assert_check_rejects(
        "transposed",
        r#"
struct Pair where A: Type, B: Type { a: A, b: B }
pure comptime fn NamedPair() -> Type { Pair<.B = u64, .A = u8> }
pub fn main() -> i32 {
    let p: NamedPair() = Pair<u64, u8> { a: 9u64, b: 5u8 };
    p.b.as(i32)
}
"#,
        &["E2202"],
    );
}

#[test]
fn nominal_application_checks_formation_after_evaluating_inputs() {
    assert_check_rejects(
        "missing_copy",
        r#"
use std.collections.Vec;
struct NeedCopy where T: Type, requires T :- Copy { val: T }
pure comptime fn Make(t: Type) -> Type { NeedCopy<t> }
const BAD = Make(Vec<u64>);
pub fn main() -> i32 { Type.size_of(BAD).as(i32) }
"#,
        &["Copy"],
    );
    assert_check_rejects(
        "static_missing_copy",
        r#"
use std.collections.Vec;
struct NeedCopy where T: Type, requires T :- Copy { val: T }
const SIZE = Type.size_of(NeedCopy<Vec<u64>>);
pub fn main() -> i32 { SIZE.as(i32) }
"#,
        &["Copy"],
    );
    assert_check_rejects(
        "dependent_domain",
        r#"
newtype Tagged<T, value: T> = T;
pure comptime fn Build(t: Type, n: u16) -> Type { Tagged<.value = n, .T = t> }
const BAD = Build(u8, 1u16);
pub fn main() -> i32 { Type.size_of(BAD).as(i32) }
"#,
        &["u16", "u8"],
    );
    assert_check_rejects(
        "quoted_domain",
        r#"
static GLOBAL: u16 = 0u16;
struct Handle where quote p: lift *u8 { data: u8 }
const BAD = Handle<GLOBAL.ref>;
pub fn main() -> i32 { Type.size_of(BAD).as(i32) }
"#,
        &["u16", "u8"],
    );
    assert_check_rejects(
        "value_in_field_type",
        r#"
struct BadBuf where T: Type, .N: usize = 4usize { data: [T, N] }
pub fn main() -> i32 { Type.size_of(BadBuf<u32>).as(i32) }
"#,
        &["E2202", "expected a type"],
    );
    assert_check_rejects(
        "failed_predicate",
        r#"
pure comptime fn enabled(b: bool) -> bool { b }
struct Enabled where flag: bool, requires enabled(flag) { data: u8 }
pure comptime fn Make(b: bool) -> Type { Enabled<b> }
const BAD = Make(false);
pub fn main() -> i32 { Type.size_of(BAD).as(i32) }
"#,
        &["formation predicate"],
    );
    assert_check_rejects(
        "mismatched_inputs",
        r#"
struct Same where A: Type, B: Type, requires A == B { a: A, b: B }
pure comptime fn Make(t: Type) -> Type { Same<t, u64> }
const BAD = Make(u8);
pub fn main() -> i32 { Type.size_of(BAD).as(i32) }
"#,
        &["formation constraint"],
    );
}

#[test]
fn nominal_application_checks_direct_signature_and_constructor_slots() {
    assert_check_rejects(
        "missing_trailing",
        "struct Pair where A, B { a: A, b: B } fn ignore(x: Pair<i32>) {}",
        &["E2267"],
    );
    for (name, args, code) in [
        ("empty", "", "E2267"),
        ("many", "i32, bool", "E2267"),
        ("duplicate", "i32, .T = bool", "E2266"),
        ("unknown", ".Other = i32", "E2266"),
    ] {
        let decl = "struct Wrap where T: Type { item: T }";
        let signature =
            format!("{decl}\nfn get(x: Wrap<{args}>) -> i32 = 0;\npub fn main() -> i32 = 0;");
        assert_check_rejects(name, &signature, &[code]);
        let constructor =
            format!("{decl}\npub fn main() -> i32 = Wrap<{args}> {{ item: 42 }}.item;");
        assert_check_rejects(name, &constructor, &[code]);
    }
}

#[test]
fn comptime_result_predicates_classify_concrete_heads() {
    for (name, ty) in [
        ("is_bool", "bool"),
        ("is_signed_integer", "i32"),
        ("is_unsigned_integer", "usize"),
        ("is_integer", "u8"),
        ("is_fn", "fn(i32) -> i32"),
        ("is_tuple", "Tuple<i32, bool>"),
    ] {
        let src = format!(
            "pure comptime fn Select() -> R: Type where ensures Type.predicates.{name}(R), {{ {ty} }}\n\
             fn consume(v: Select()) {{}}"
        );
        let (errors, diagnostics) = check_source(name, &src);
        assert_eq!(errors, 0, "{name}: {diagnostics}");
    }
    assert_check_rejects(
        "false_ensures",
        "pure comptime fn Select() -> R: Type where ensures Type.predicates.is_bool(R), { i32 } fn consume(v: Select()) {}",
        &["postcondition violated"],
    );
}

#[test]
fn comptime_calls_check_global_quote_carriers() {
    for (signature, call) in [
        ("(quote x: lift *bool) -> Type", "Pick(P)"),
        ("(quote x: lift *T) -> Type where T", "Pick<bool>(P)"),
    ] {
        let src = format!(
            "const N: i32 = 42; const P: *i32 = N.ref;\n\
             pure comptime fn Pick{signature} {{ i32 }}\n\
             fn get(v: {call}) -> i32 {{ v }}"
        );
        assert_check_rejects("quote_domain", &src, &["E2202", "*bool", "*i32"]);
    }
}

#[test]
fn deferred_calls_reject_incompatible_symbolic_domains_before_use() {
    for (formal, input) in [("bool", "i32"), ("u32", "bool"), ("str", "char")] {
        let src = format!(
            "pure comptime fn Select(flag: {formal}) -> Type {{ i32 }}\n\
             fn keep(v: defer Select(x)) where x: {input} {{}}"
        );
        assert_check_rejects("symbolic_domain", &src, &["E2202"]);
    }
}

#[test]
fn named_variadic_packs_use_instantiated_parameter_types() {
    for (case, args) in [
        ("wrong_pack", ".args = true"),
        ("wrong_following", ".args = Pack { n: 42 }, .extra = true"),
    ] {
        let src = format!(
            "struct Pack {{ n: i32 }}\n\
             fn read(...args: Pack, .extra: i32 = 0) -> i32 {{ args.n + extra }}\n\
             fn main() -> i32 {{ read({args}) }}"
        );
        assert_check_rejects(case, &src, &["E2202"]);
    }
}

#[test]
fn enum_payloads_require_instantiated_field_types_and_exact_arity() {
    for (case, value) in [
        ("context", ".some(false)"),
        ("qualified", "Item<i32>.some(false)"),
        ("missing", ".some"),
        ("qualified_missing", "Item<i32>.some"),
        ("empty", ".some()"),
        ("extra", ".some(1, 2)"),
        ("unit", "Item<i32>.empty(1)"),
    ] {
        let src =
            format!("enum Item where T {{ empty, some(T) }} fn make() -> Item<i32> = {value};");
        assert_check_rejects(case, &src, &[]);
    }
    let (errors, diagnostics) = check_source(
        "lift",
        "enum Item where T { empty, some(T) } fn make() -> Item<?i32> = .some(42);",
    );
    assert_eq!(errors, 0, "{diagnostics}");
}

#[test]
fn nominal_value_arguments_respect_integer_domains() {
    for (domain, valid, invalid) in [
        ("u8", "255", "256"),
        ("u8", "0", "-1"),
        ("i8", "-128", "-129"),
        ("i8", "127", "128"),
        ("i64", "-9223372036854775808", "-9223372036854775809"),
        (
            "u128",
            "340282366920938463463374607431768211455",
            "340282366920938463463374607431768211456",
        ),
    ] {
        let source = |n: &str| {
            format!(
                "struct Key where N: {domain} {{ n: i32 }} fn read(x: Key<{n}>) -> i32 = x.n; fn main() -> i32 = 0;"
            )
        };
        let (count, diagnostics) = check_source("index_valid", &source(valid));
        assert_eq!(count, 0, "{domain} {valid}: {diagnostics}");
        assert_check_rejects("index_invalid", &source(invalid), &["E2202", domain]);
    }
}

#[test]
fn alias_application_binds_before_substitution() {
    let decl = "typealias First<A: Type, B: Type> = A;";
    for (args, code) in [
        ("bool, i32, u8", "E2267"),
        ("bool", "E2267"),
        ("bool, .A = i32", "E2266"),
        (".C = i32, bool", "E2266"),
        ("bool, 1", "E2202"),
    ] {
        let source = format!("{decl} fn read(x: First<{args}>) -> bool = x;");
        assert_check_rejects("invalid_alias", &source, &[code]);
    }
    let source = format!("{decl} fn read(x: First<.B = i32, .A = bool>) -> bool = x;");
    let (errors, diagnostics) = check_source("named_alias", &source);
    assert_eq!(errors, 0, "{diagnostics}");
}

#[test]
fn function_value_clauses_respect_their_integer_domain() {
    for (domain, valid, invalid) in [
        ("u8", "255", "256"),
        ("i8", "-128", "-129"),
        ("usize", "0", "-1"),
    ] {
        let source = |arg: &str| {
            format!(
                "fn value() -> {domain} where N: {domain} = N; fn main() -> i32 = value<{arg}>().as(i32);"
            )
        };
        let (count, diagnostics) = check_source("clause_valid", &source(valid));
        assert_eq!(count, 0, "{domain} {valid}: {diagnostics}");
        for arg in [invalid.to_owned(), format!(".N = {invalid}")] {
            assert_check_rejects("clause_invalid", &source(&arg), &["E2202", domain]);
        }
    }
}

#[test]
fn closed_nominal_formation_in_declarations() {
    let header = "trait Tag {} struct Cell where T, requires T :- Tag { value: T }";
    for (case, item) in [
        ("signature", "fn read(c: Cell<i32>) -> i32 = c.value;"),
        ("field", "struct Bad { c: Cell<i32> }"),
        ("alias", "typealias Bad = Cell<i32>;"),
    ] {
        assert_check_rejects(
            case,
            &format!("{header} {item} fn main() -> i32 = 42;"),
            &["Tag", "i32"],
        );
    }
    let (errors, diagnostics) = check_source(
        "closed_forward_evidence",
        &format!(
            "{header} struct Leaf {{ n: i32 }} struct Good {{ c: Cell<Leaf> }}
            fn read(c: Cell<Leaf>) -> i32 = c.value.n;
            impl Tag for Leaf {{}}
            fn main() -> i32 = 42;"
        ),
    );
    assert_eq!(errors, 0, "{diagnostics}");
}

#[test]
fn local_quote_checks_the_substituted_nominal_carrier() {
    for (name, input) in [("address", "a.ref"), ("snapshot", "ptr")] {
        let src = format!(
            r#"
struct Ticket where T, quote owner: lift *T {{ bias: i32 }}
fn main() -> i32 {{
    let a = 1i32;
    let ptr = a.ref;
    let token = Ticket<u32, {input}> {{ bias: 42 }}
    token.bias
}}
"#
        );
        assert_check_rejects(name, &src, &["quoted argument", "u32", "i32"]);
        let (errors, diagnostics) = check_source(name, &src.replace("Ticket<u32", "Ticket<i32"));
        assert_eq!(errors, 0, "{diagnostics}");
    }
}

#[test]
fn fixed_array_literals_check_length_and_declaration_identity() {
    for (name, src) in [
        (
            "array_short",
            "fn main() -> i32 { let a: Array<i32, 2> = [42]; 42 }",
        ),
        (
            "array_long",
            "typealias Empty = Array<i32, 0>; fn main() -> i32 { let a: Empty = [42]; 42 }",
        ),
        (
            "array_nested",
            "fn main() -> i32 { let a: Array<Array<i32, 2>, 1> = [[42]]; 42 }",
        ),
    ] {
        assert_check_rejects(name, src, &["array length mismatch"]);
    }
    assert_check_rejects(
        "array_mixed",
        "fn main() -> i32 { let a = [42, false]; 42 }",
        &["type mismatch"],
    );
    assert_check_rejects(
        "array_shadow",
        "pure comptime fn Array<T, N: usize> -> Type { T } fn main() -> i32 { let a: Array<i32, 2> = [40, 2]; 42 }",
        &["type mismatch"],
    );
    assert_runs_same_at_o0_and_o2(
        "array_exact",
        "fn main() -> i32 { let a: Array<i32, 2> = [40, 2]; a[0].* + a[1].* }",
        42,
    );
}

#[test]
fn closed_type_disjunctions_preserve_nominal_identity() {
    let src = r#"
newtype Token = i32;
typealias Scalar = i32;
fn accept(x: T) -> i32 where T, requires T == Scalar or T == bool and T != i32 { 42 }
fn main() -> i32 { accept(0) }
"#;
    for (name, input) in [("left", "0"), ("right", "true")] {
        let (errors, diagnostics) =
            check_source(name, &src.replace("accept(0)", &format!("accept({input})")));
        assert_eq!(errors, 0, "{diagnostics}");
    }
    for (name, input) in [("unsigned", "0u64"), ("wrapped", "0.as(Token)")] {
        assert_check_rejects(
            name,
            &src.replace("accept(0)", &format!("accept({input})")),
            &["[E2237]"],
        );
    }
}

// ── Stage 1: Builtin NF heads (`Pointer`, `Optional`, `ErrorQualified`),
//    generic named variadic-pack NF patterns, `Tuple.append`/`concat`,
//    and removal of `TypePatternView` / `TupleAppend` ─────────────────────────

#[test]
fn stage1_builtin_nf_heads_pointer_optional_error_qualified_e2e() {
    let src = r#"
enum ErrA { FailA }
enum ErrB { FailB }

effect tick() -> i32;

pure comptime fn make_ptr(T: Type) -> Type = Pointer<T>;
pure comptime fn make_opt(T: Type) -> Type = Optional<T>;
pure comptime fn make_err(Es: meta.List<Type>, V: Type) -> Type = ErrorQualified<Es, V>;

pure comptime fn peel_ptr(ty: Type) -> Type {
    ty match {
        Pointer<Pointee> => Pointee,
        _ => void,
    }
}

pure comptime fn peel_ptr_named(ty: Type) -> Type {
    ty match {
        Pointer<.T = Pointee> => Pointee,
        _ => void,
    }
}

pure comptime fn peel_ptr2(ty: Type) -> Type {
    ty match {
        Pointer<Pointer<Leaf>> => Leaf,
        _ => void,
    }
}

pure comptime fn peel_opt(ty: Type) -> Type {
    ty match {
        Optional<Inner> => Inner,
        _ => void,
    }
}

pure comptime fn peel_opt_named(ty: Type) -> Type {
    ty match {
        Optional<.T = Inner> => Inner,
        _ => void,
    }
}

pure comptime fn peel_opt2(ty: Type) -> Type {
    ty match {
        Optional<Optional<Leaf>> => Leaf,
        _ => void,
    }
}

pure comptime fn classify_err(ty: Type) -> Integer {
    ty match {
        ErrorQualified<[Only], V> => {
            if Only == ErrA and V == i32 { 10 } else { 11 }
        },
        ErrorQualified<.Errors = Es, .Value = V> => {
            Es.len() * 100 + if V == u64 { 1 } else { 0 }
        },
        _ => 0,
    }
}

pure comptime fn matches_any_builtin_nf(ty: Type) -> bool {
    ty match {
        Pointer<_> => true,
        Optional<_> => true,
        ErrorQualified<_, _> => true,
        _ => false,
    }
}

const ok_ptr_id = (Pointer<i32> == *i32)
    and (Pointer<*i32> == **i32)
    and (Pointer<Pointer<u8>> == **u8)
    and (make_ptr(i64) == *i64);

const ok_ptr_peel = (peel_ptr(*i32) == i32)
    and (peel_ptr(**i32) == *i32)
    and (peel_ptr_named(*u16) == u16)
    and (peel_ptr2(**u32) == u32)
    and (peel_ptr2(*u32) == void)
    and (peel_ptr(i32) == void)
    and (peel_ptr(?i32) == void);

const ok_opt_id = (Optional<i32> == ?i32)
    and (Optional<?i32> == ??i32)
    and (Optional<Optional<u8>> == ??u8)
    and (make_opt(bool) == ?bool);

const ok_opt_peel = (peel_opt(?i32) == i32)
    and (peel_opt(??i32) == ?i32)
    and (peel_opt_named(?u16) == u16)
    and (peel_opt2(??u32) == u32)
    and (peel_opt2(?u32) == void)
    and (peel_opt(i32) == void)
    and (peel_opt(*i32) == void);

const ok_err_id = (ErrorQualified<[ErrA], i32> == !ErrA i32)
    and (ErrorQualified<[ErrB, ErrA, ErrA], u64> == ![ErrA, ErrB] u64)
    and (ErrorQualified<[], i32> == i32)
    and (make_err([], i32) == i32)
    and (make_err([ErrA], i32) == !ErrA i32);

const ok_err_peel = (classify_err(!ErrA i32) == 10)
    and (classify_err(![ErrB, ErrA] u64) == 201)
    and (classify_err(![ErrA, ErrB, ErrA] u64) == 201)
    and (classify_err(![] i32) == 0)
    and (classify_err(ErrorQualified<[], i32>) == 0)
    and (classify_err(i32) == 0);

-- Non-destructured compound types (`#Eff T`, `fn(...) -> ...`, `%c ...`, runtime-dependent structs)
-- must NOT match `Pointer`/`Optional`/`ErrorQualified`.
struct DepBox where T, quote owner: lift *T {
    val: T,
}

fn inline_classify(x: T) -> i32 where T {
    let _ = x;
    comptime {
        T match {
            Pointer<P> => Type.size_of(P).as(i32) + 100i32,
            Optional<Inner> => Type.size_of(Inner).as(i32) + 200i32,
            ErrorQualified<Es, V> => Type.size_of(V).as(i32) + Es.len().as(i32) * 300i32,
            _ => 0i32,
        }
    }
}

const ok_non_match = (not matches_any_builtin_nf(#tick i32))
    and (not matches_any_builtin_nf(fn(i32) -> i32))
    and (not matches_any_builtin_nf(Tuple<i32, bool>))
    and (not matches_any_builtin_nf(i32));

fn main() -> i32 {
    if not (ok_ptr_id
        and ok_ptr_peel
        and ok_opt_id
        and ok_opt_peel
        and ok_err_id
        and ok_err_peel
        and ok_non_match)
    {
        return 1i32;
    }
    let v = 7i32;
    let dep = DepBox<i32, v.ref> { val: 7i32 };
    if inline_classify(dep) != 0i32 { return 2i32; }
    let clos = |a: i32| -> i32 { a + v };
    if inline_classify(clos) != 0i32 { return 3i32; }
    if inline_classify(v.ref) != 104i32 { return 4i32; }
    let o: ?u16 = null;
    if inline_classify(o) != 202i32 { return 5i32; }
    42i32
}
"#;
    assert_runs_same_at_o0_and_o2("stage1_builtin_nf_heads", src, 42);
}

#[test]
fn stage1_generic_named_variadic_pack_nf_pattern_and_tuple_ops_e2e() {
    let src = r#"
pure comptime fn TaggedPack<Tag: Symbol, ...Items: meta.List<Type>> -> Type { i32 }

pure comptime fn pack_info(ty: Type) -> Integer {
    ty match {
        TaggedPack<T, .Items = Xs> => {
            let tag_bias = if T == .alpha { 1000 } else { 2000 };
            tag_bias + Xs.len()
        },
        _ => -1,
    }
}

pure comptime fn pack_arity_pos(ty: Type) -> Integer {
    ty match {
        TaggedPack<.alpha> => 10,
        TaggedPack<.alpha, A> => if A == i32 { 20 } else { 21 },
        TaggedPack<.alpha, A, B> => if A == i32 and B == bool { 30 } else { 31 },
        _ => 0,
    }
}

pure comptime fn pack_append_ty(ty: Type, Extra: Type) -> Type {
    ty match {
        TaggedPack<.Tag = T, .Items = Xs> => TaggedPack<T, .Items = Xs ++ [Extra]>,
        _ => ty,
    }
}

pure comptime fn tuple_pack_len(ty: Type) -> Integer {
    ty match {
        Tuple<.Es = OriginEs> => OriginEs.len(),
        _ => -1,
    }
}

pure comptime fn tuple_pos_distinction(ty: Type) -> Integer {
    ty match {
        Tuple<> => 0,
        Tuple<A> => if A == i32 { 1 } else { 11 },
        Tuple<A, B> => if A == i32 and B == bool { 2 } else { 12 },
        Tuple<.Es = OriginEs> => 100 + OriginEs.len(),
        _ => -1,
    }
}

pure comptime fn tuple_append_ty(ty: Type, Extra: Type) -> Type {
    ty match {
        Tuple<.Es = OriginEs> => Tuple<.Es = OriginEs ++ [Extra]>,
        _ => ty,
    }
}

const ok_user_nf_named = (pack_info(TaggedPack<.alpha>) == 1000)
    and (pack_info(TaggedPack<.alpha, i32>) == 1001)
    and (pack_info(TaggedPack<.alpha, i32, bool>) == 1002)
    and (pack_info(TaggedPack<.beta, u8, u16, u32>) == 2003)
    and (pack_info(i32) == -1);

const ok_user_nf_pos = (pack_arity_pos(TaggedPack<.alpha>) == 10)
    and (pack_arity_pos(TaggedPack<.alpha, i32>) == 20)
    and (pack_arity_pos(TaggedPack<.alpha, i32, bool>) == 30)
    and (pack_arity_pos(TaggedPack<.alpha, i32, bool, u8>) == 0);

const ok_user_nf_reconstruct =
    pack_append_ty(TaggedPack<.alpha, i32>, bool) == TaggedPack<.alpha, i32, bool>;

const ok_tuple_named = (tuple_pack_len(Tuple<>) == 0)
    and (tuple_pack_len(Tuple<i32>) == 1)
    and (tuple_pack_len(Tuple<i32, bool>) == 2)
    and (tuple_pack_len(Tuple<u8, u16, u32>) == 3)
    and (tuple_pack_len(i32) == -1);

const ok_tuple_pos = (tuple_pos_distinction(Tuple<>) == 0)
    and (tuple_pos_distinction(Tuple<i32>) == 1)
    and (tuple_pos_distinction(Tuple<i32, bool>) == 2)
    and (tuple_pos_distinction(Tuple<u8, u16, u32>) == 103);

const ok_tuple_reconstruct =
    tuple_append_ty(Tuple<i32>, bool) == Tuple<i32, bool>;

-- Comptime tuple append & concat via `Tuple` inherent methods
const ct_t0: Tuple<> = ();
const ct_t1 = ct_t0.comptime_append(10i32);
const ct_t2 = ct_t1.comptime_append(20i32);
const ct_t3 = ct_t2.comptime_concat((12i32,));

fn main() -> i32 {
    if not (ok_user_nf_named
        and ok_user_nf_pos
        and ok_user_nf_reconstruct
        and ok_tuple_named
        and ok_tuple_pos
        and ok_tuple_reconstruct)
    {
        return 1i32;
    }

    let (ca, cb, cc) = ct_t3;
    if ca + cb + cc != 42i32 {
        return 2i32;
    }

    -- Runtime tuple append & concat via `Tuple` inherent methods
    let empty: Tuple<> = ();
    let r1 = empty.append(7i32);
    let r2 = r1.append(true);
    let r3 = r2.concat((35i32,));
    let (x, flag, y) = r3;
    if flag and (x + y == 42i32) {
        42i32
    } else {
        3i32
    }
}
"#;
    assert_runs_same_at_o0_and_o2("stage1_variadic_pack_nf_and_tuple_ops", src, 42);
}

#[test]
fn stage1_removed_type_pattern_view_and_tuple_append_rejected() {
    assert_check_rejects(
        "reject_type_pattern_view_import",
        r#"
use meta.patterns.TypePatternView;
fn main() -> i32 = 0i32;
"#,
        &["meta.patterns"],
    );
    assert_check_rejects(
        "reject_meta_structs_tuple_append_type",
        r#"
typealias Bad = meta.structs.TupleAppend(Tuple<i32>, bool);
fn main() -> i32 = 0i32;
"#,
        &["TupleAppend"],
    );
    assert_check_rejects(
        "reject_meta_structs_tuple_append_fn",
        r#"
fn main() -> i32 {
    let _ = meta.structs.tuple_append((), 1i32);
    0i32
}
"#,
        &["tuple_append"],
    );
    assert_check_rejects(
        "reject_meta_structs_comptime_tuple_append_fn",
        r#"
const bad = meta.structs.comptime_tuple_append((), 1i32);
fn main() -> i32 = 0i32;
"#,
        &["comptime_tuple_append"],
    );
    assert_check_rejects(
        "reject_pointer_nf_wrong_arity",
        r#"
pure comptime fn bad(ty: Type) -> Integer {
    ty match {
        Pointer<A, B> => 1,
        _ => 0,
    }
}
const r = bad(*i32);
fn main() -> i32 = 0i32;
"#,
        &["Pointer"],
    );
    assert_check_rejects(
        "reject_pointer_nf_unknown_named_arg",
        r#"
pure comptime fn bad(ty: Type) -> Integer {
    ty match {
        Pointer<.NoSuch = A> => 1,
        _ => 0,
    }
}
const r = bad(*i32);
fn main() -> i32 = 0i32;
"#,
        &["NoSuch"],
    );
}

#[test]
fn tuple_queries_respect_the_registered_normal_form_head() {
    let source = r#"
pure comptime fn Other<...Items: meta.List<Type>> -> Type { i32 }
typealias Pair = Tuple<u32, ?i16>;

pure comptime fn inspect() -> i32 {
    if builtin.compiler.tuple_len(Tuple<>).unwrap_or(99usize) != 0usize { return 1i32; }
    if builtin.compiler.tuple_len(Pair).unwrap_or(99usize) != 2usize { return 2i32; }
    let first? = builtin.compiler.tuple_elem(Pair, 0usize) else { return 3i32; }
    let second? = builtin.compiler.tuple_elem(Pair, 1usize) else { return 4i32; }
    if first != u32 or second != ?i16 { return 5i32; }
    if builtin.compiler.tuple_elem(Pair, 2usize) matches _? { return 6i32; }
    if builtin.compiler.tuple_elem(Pair, usize.MAX) matches _? { return 7i32; }
    if builtin.compiler.tuple_len(Other<u32, ?i16>) matches _? { return 8i32; }
    if builtin.compiler.tuple_elem(Other<u32, ?i16>, 0usize) matches _? { return 9i32; }
    if builtin.compiler.tuple_len(bool) matches _? { return 10i32; }
    42i32
}

pub fn main() -> i32 { inspect() }
"#;
    assert_eq!(
        build_and_run_opt("tuple_queries", source, OptimizationLevel::O0),
        42
    );
}

#[test]
fn ordinary_generic_inputs_preserve_distinct_local_identities() {
    let src = r#"
struct Packet where quote origin: lift *u32 {
    value: u32,
}

fn compare(a: T, b: U) -> bool where T, U {
    T == U
}

fn forward(a: T, b: U) -> bool where T, U {
    compare(b, a)
}

fn main() -> i32 {
    let x = 7u32;
    let y = 7u32;
    let a = Packet<x.ref> { value: 1u32 }
    let b = Packet<y.ref> { value: 1u32 }
    let c = Packet<x.ref> { value: 2u32 }
    if not compare(a, c) { return 1i32; }
    if compare(Packet<x.ref> { value: 1u32 }, b) { return 2i32; }
    if forward(Packet<y.ref> { value: 3u32 }, Packet<x.ref> { value: 4u32 }) {
        return 3i32;
    }
    0i32
}
"#;
    assert_runs_same_at_o0_and_o2("ordinary_generic_input_identity", src, 0);
}

#[test]
fn local_type_values_preserve_quoted_identities() {
    let src = r#"
struct Packet where quote origin: lift *u32 {
    value: u32,
}

fn main() -> i32 {
    let x = 7u32;
    let y = 7u32;
    if Packet<x.ref> == Packet<y.ref> { return 1i32; }
    if Packet<x.ref> != Packet<x.ref> { return 2i32; }
    if ?Packet<x.ref> == ?Packet<y.ref> { return 3i32; }
    if *Packet<x.ref> != *Packet<x.ref> { return 4i32; }
    0i32
}
"#;
    assert_runs_same_at_o0_and_o2("local_type_value_identity", src, 0);
}

#[test]
fn inline_type_comparisons_use_lexical_quote_identities() {
    let src = r#"
struct Packet where quote origin: lift *u32 {
    value: u32,
}

fn same_parameter_storage(a: u32, b: u32) -> bool {
    inline if Packet<a.ref> == Packet<b.ref> { true } else { false }
}

fn main() -> i32 {
    let x = 7u32;
    let y = 7u32;
    inline if Packet<x.ref> == Packet<y.ref> { return 1i32; }
    inline if Packet<x.ref> != Packet<x.ref> { return 2i32; }
    inline if ?Packet<x.ref> == ?Packet<y.ref> { return 3i32; }
    inline if *Packet<x.ref> != *Packet<x.ref> { return 4i32; }
    let a = Packet<x.ref> { value: 0u32 }
    let b = Packet<y.ref> { value: 0u32 }
    inline if a'type == b'type { return 5i32; }
    inline if Packet<x.ref> != a'type { return 6i32; }
    if same_parameter_storage(x, y) { return 7i32; }
    0i32
}
"#;
    assert_runs_same_at_o0_and_o2("inline_type_value_identity", src, 0);
}
