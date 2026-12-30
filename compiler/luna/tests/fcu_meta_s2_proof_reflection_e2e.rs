//! Stage 2 Core End-to-End Verification:
//! 1. Proof-carrying `FieldOf<S>` metadata, `comptime self -> defer self.Type()`, `get`, `ptr`,
//!    `read_unaligned`, `write_unaligned`, `with_ref`, and unforgeable `Seal`.
//! 2. Cross-package visibility iron law: `.include_private = true` allows metadata inspection,
//!    while `ptr`/`get`/`with_ref`/`read_unaligned`/`StructInit.put` are statically rejected (`E2271`).
//! 3. `^attrs.packed.byte` & `^attrs.packed.bit` alignment safety (`E2211` on misaligned `ptr` & bit-packed,
//!    safe `with_ref` & `read_unaligned` on `packed.byte`, `byte_offset() == null` on `packed.bit`).
//! 4. `StructInit<S>` exception-safe incremental initialization & exact reverse-order `Drop` on early `!`.
//! 5. `VariantOf<E>`, `VariantFieldOf<E>`, unified `reflect_enum` (`ordinary`, `symbol_enum`, `fixed_bits`),
//!    wired VM intrinsics (`field_value`, `construct_struct`, `construct_enum`, `comptime_enum_variant_*`),
//!    and real `reflect_union`.
//! 6. `Object.decode_attrs` declarative schema decoding with defaults + static rejection of misspelled
//!    keys and type mismatches with exact `SourceSpan`.
//! 7. 4 Wave-1 compiler fixes: `ComptimeIndex` range slicing (`xs[1..3]`, `xs[1..]`, `xs[..2]`, `xs[..]`),
//!    `PostLambdaBody` (`xs.map do { _0 + 1 }`), cross-package `VariantSpec.named(.rec) { ok: bool }`,
//!    and nested `List<List<T>>` `list_concat` non-flattening.

mod common;

use common::{TempDir, shared_cache_dir};
use std::fs;
use std::path::{Path, PathBuf};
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

fn check_source(name: &str, src: &str) -> (usize, String) {
    let dir = TempDir::new(name);
    let src_path = dir.join("main.fl");
    fs::write(&src_path, src).expect("write source");
    let report = check_path_fcu(&src_path, &sysroot_dir(), shared_cache_dir(), 2)
        .expect("check_path_fcu should not panic");
    (report.error_count, report.diagnostics.join("\n"))
}

fn build_and_run(name: &str, src: &str) -> i32 {
    let dir = TempDir::new(name);
    let src_path = dir.join("main.fl");
    let out_bin = dir.join("app");
    fs::write(&src_path, src).expect("write source");
    let _report = build_path_fcu(
        &src_path,
        &sysroot_dir(),
        shared_cache_dir(),
        &out_bin,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("expected build success for `{name}`, got:\n{e}"));
    let status = Command::new(&out_bin)
        .status()
        .expect("run compiled binary");
    status.code().unwrap_or(-1)
}

fn write_two_pkg_workspace(dir: &Path, provider_lib: &str, consumer_main: &str) -> PathBuf {
    let prov = dir.join("provider");
    let cons = dir.join("consumer");
    fs::create_dir_all(prov.join("src")).expect("mkdir provider");
    fs::create_dir_all(cons.join("src")).expect("mkdir consumer");

    fs::write(
        prov.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.s2",
    name: "provider",
    version: "0.1.0",
    entry: "src/lib.fl",
}
"#,
    )
    .expect("write provider package.fl");
    fs::write(prov.join("src/lib.fl"), provider_lib).expect("write provider lib.fl");

    fs::write(
        cons.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.s2",
    name: "consumer",
    version: "0.1.0",
    entry: "src/main.fl",
    dependencies: {
        provider: { namespace: "test.s2", version: "^0.1.0", path: "../provider" },
    },
}
"#,
    )
    .expect("write consumer package.fl");
    fs::write(cons.join("src/main.fl"), consumer_main).expect("write consumer main.fl");
    cons
}

#[test]
fn stage2_field_of_metadata_projection_and_unforgeability() {
    let src = r#"
struct Point {
    ^{ my_tag: "coord_x" }
    pub x: i64,
    ^{ my_tag: "coord_y" }
    y: i64,
    private flag: bool,
}

pure comptime fn check_comptime() -> i64 {
    const FS = Point.fields(.include_private = true);
    if FS.len() != 3 {
        return 10i64;
    }
    const FX = Point.field(.x) match {
        f? => f,
        null => meta.compilation.err("missing x"),
    }
    if FX.Owner() != Point or FX.Type() != i64 or FX.name() != .x or FX.index() != 0usize {
        return 11i64;
    }
    if FX.attr(.my_tag, str) != "coord_x" {
        return 12i64;
    }
    const OFF_X = FX.byte_offset() match {
        o? => o,
        null => 999usize,
    }
    if OFF_X != 0usize {
        return 13i64;
    }
    const P = Point { x: 17i64, y: 25i64, flag: true }
    const VX: i64 = FX.get(P);
    if VX != 17i64 {
        return 14i64;
    }
    const FY = Point.field(.y, .include_private = true) match {
        f? => f,
        null => meta.compilation.err("missing y"),
    }
    const VY: i64 = FY.get(P);
    VX + VY
}

fn main() -> i32 {
    const CT: i64 = check_comptime();
    if CT != 42i64 {
        return 1i32;
    }
    var p = Point { x: 10i64, y: 20i64, flag: false }
    const FX = Point.field(.x) match {
        f? => f,
        null => meta.compilation.err("missing x"),
    }
    const FY = Point.field(.y) match {
        f? => f,
        null => meta.compilation.err("missing y"),
    }
    const FF = Point.field(.flag, .include_private = true) match {
        f? => f,
        null => meta.compilation.err("missing flag"),
    }
    let px: *i64 = FX.ptr(p.ref);
    px.* = 30i64;
    let y_read: i64 = FY.read_unaligned(p.ref);
    FY.write_unaligned(p.ref, y_read + 5i64);
    let via_ref: i64 = FX.with_ref(p.ref) do |r| r.* + 7i64;
    FF.ptr(p.ref).* = true;
    if p.x == 30i64 and p.y == 25i64 and p.flag and via_ref == 37i64 {
        0i32
    } else {
        2i32
    }
}
"#;
    assert_eq!(build_and_run("s2_field_of_e2e", src), 0);

    // Unforgeable Seal check: user code must not be able to construct FieldOf<S>.
    let forge_src = r#"
struct S { pub a: i64 }
comptime fn forge() -> meta.FieldOf<S> {
    meta.FieldOf<S> {
        raw_name: .a,
        raw_index: 0usize,
        raw_field_type: i64,
        raw_vis: meta.Visibility.public,
        raw_span: meta.SourceSpan.synthetic(),
        raw_byte_offset: 0usize,
        raw_attrs: {},
        seal: {},
    }
}
fn main() -> i32 {
    let _ = forge();
    0i32
}
"#;
    let (errs, diag) = check_source("s2_field_of_unforgeable", forge_src);
    assert!(
        errs > 0,
        "forging FieldOf<S> must fail statically, got 0 errors:\n{diag}"
    );
}

#[test]
fn stage2_cross_package_visibility_iron_law() {
    let provider_lib = r#"
pub struct Secret {
    ^{ tag: "public_field" }
    pub open: i64,
    ^{ tag: "pkg_field" }
    hidden_pkg: i64,
    ^{ tag: "mod_field" }
    private hidden_mod: i64,
}

impl Secret {
    pub fn make(a: i64, b: i64, c: i64) -> Secret {
        Secret { open: a, hidden_pkg: b, hidden_mod: c }
    }

    pub pure comptime fn make_ct(a: i64, b: i64, c: i64) -> Secret {
        Secret { open: a, hidden_pkg: b, hidden_mod: c }
    }
}
"#;

    // 1. Positive: metadata inspection via `.include_private = true` + public field projection SUCCEED.
    {
        let dir = TempDir::new("s2_vis_ok");
        let cons = write_two_pkg_workspace(
            dir.as_path(),
            provider_lib,
            r#"
use provider.Secret;

pure comptime fn inspect_secret() -> i64 {
    const PUB_FIELDS = Secret.fields();
    if PUB_FIELDS.len() != 1 {
        return 1i64;
    }
    if PUB_FIELDS[0].name() != .open {
        return 2i64;
    }
    const ALL_FIELDS = Secret.fields(.include_private = true);
    if ALL_FIELDS.len() != 3 {
        return 3i64;
    }
    if ALL_FIELDS[1].name() != .hidden_pkg or ALL_FIELDS[2].name() != .hidden_mod {
        return 4i64;
    }
    if ALL_FIELDS[1].attr(.tag, str) != "pkg_field" or ALL_FIELDS[2].attr(.tag, str) != "mod_field" {
        return 5i64;
    }
    0i64
}

fn main() -> i32 {
    const OK: i64 = inspect_secret();
    if OK != 0i64 {
        return 1i32;
    }
    var s = Secret.make(11i64, 22i64, 33i64);
    const F_OPEN = Secret.field(.open) match {
        f? => f,
        null => meta.compilation.err("missing open"),
    }
    let v = F_OPEN.with_ref(s.ref) do |p| p.*;
    F_OPEN.ptr(s.ref).* = v + 1i64;
    if s.open == 12i64 { 0i32 } else { 2i32 }
}
"#,
        );
        let report = check_path_fcu(&cons, &sysroot_dir(), shared_cache_dir(), 2)
            .expect("check_path_fcu should not panic");
        assert_eq!(
            report.error_count,
            0,
            "metadata inspection + public field projection should pass:\n{}",
            report.diagnostics.join("\n")
        );
    }

    // 2. Negative: every projection / construction path on a cross-package private field MUST fail!
    let neg_cases: &[(&str, &str)] = &[
        (
            "ptr_pkg_private",
            r#"
use provider.Secret;
fn main() -> i32 {
    var s = Secret.make(1i64, 2i64, 3i64);
    const F = Secret.fields(.include_private = true)[1];
    let _ = F.ptr(s.ref).*;
    0i32
}
"#,
        ),
        (
            "ptr_mod_private",
            r#"
use provider.Secret;
fn main() -> i32 {
    var s = Secret.make(1i64, 2i64, 3i64);
    const F = Secret.fields(.include_private = true)[2];
    let _ = F.ptr(s.ref).*;
    0i32
}
"#,
        ),
        (
            "with_ref_private",
            r#"
use provider.Secret;
fn main() -> i32 {
    var s = Secret.make(1i64, 2i64, 3i64);
    const F = Secret.fields(.include_private = true)[1];
    let _ = F.with_ref(s.ref) do |p| p.*;
    0i32
}
"#,
        ),
        (
            "read_unaligned_private",
            r#"
use provider.Secret;
fn main() -> i32 {
    var s = Secret.make(1i64, 2i64, 3i64);
    const F = Secret.fields(.include_private = true)[1];
    let _ = F.read_unaligned(s.ref);
    0i32
}
"#,
        ),
        (
            "get_private",
            r#"
use provider.Secret;
pure comptime fn leak() -> i64 {
    const S_VAL = Secret.make_ct(1i64, 2i64, 3i64);
    const F = Secret.fields(.include_private = true)[1];
    F.get(S_VAL)
}
fn main() -> i32 {
    const X = leak();
    if X == 2i64 { 0i32 } else { 1i32 }
}
"#,
        ),
        (
            "struct_init_private",
            r#"
use provider.Secret;
fn main() -> i32 {
    var b = meta.StructInit<Secret>.new();
    const F = Secret.fields(.include_private = true)[1];
    b.put(F, 99i64);
    0i32
}
"#,
        ),
    ];

    for &(case_name, consumer_src) in neg_cases {
        let dir = TempDir::new(&format!("s2_vis_neg_{case_name}"));
        let cons = write_two_pkg_workspace(dir.as_path(), provider_lib, consumer_src);
        let report = check_path_fcu(&cons, &sysroot_dir(), shared_cache_dir(), 2)
            .expect("check_path_fcu should not panic");
        let diags = report.diagnostics.join("\n");
        assert!(
            report.error_count > 0 && diags.contains("2271"),
            "case `{case_name}` must fail with E2271 visibility error, got {} errors:\n{diags}",
            report.error_count
        );
    }
}

#[test]
fn stage2_packed_byte_and_bit_safety_e2e() {
    // Positive: byte-packed struct allows `with_ref` / `read_unaligned` / `write_unaligned` on
    // misaligned fields and `ptr` on 1-byte aligned fields; bit-packed `byte_offset() == null`.
    let pos_src = r#"
^attrs.packed.byte
struct Wire {
    pub tag: u8,
    pub id: u64,
    pub flag: u8,
}

^attrs.packed.bit
struct Bits {
    pub a: u8,
    pub b: bool,
}

pure comptime fn check_packed_meta() -> bool {
    if not Wire.is_byte_packed() or Wire.is_bit_packed() {
        return false;
    }
    if not Bits.is_bit_packed() or Bits.is_byte_packed() {
        return false;
    }
    const F_ID = Wire.field(.id) match {
        f? => f,
        null => meta.compilation.err("missing id"),
    }
    const ID_OFF = F_ID.byte_offset() match {
        o? => o,
        null => 999usize,
    }
    if ID_OFF != 1usize {
        return false;
    }
    const F_A = Bits.field(.a) match {
        f? => f,
        null => meta.compilation.err("missing a"),
    }
    F_A.byte_offset() match {
        _? => false,
        null => true,
    }
}

fn main() -> i32 {
    const META_OK: bool = check_packed_meta();
    if not META_OK {
        return 1i32;
    }
    var w = Wire { tag: 7u8, id: 1000u64, flag: 1u8 }
    const F_TAG = Wire.field(.tag) match {
        f? => f,
        null => meta.compilation.err("missing tag"),
    }
    const F_ID = Wire.field(.id) match {
        f? => f,
        null => meta.compilation.err("missing id"),
    }
    F_TAG.ptr(w.ref).* = 9u8;
    let before = F_ID.read_unaligned(w.ref);
    F_ID.write_unaligned(w.ref, before + 42u64);
    let observed = F_ID.with_ref(w.ref) do |p| p.*;
    if w.tag == 9u8 and observed == 1042u64 { 0i32 } else { 2i32 }
}
"#;
    assert_eq!(build_and_run("s2_packed_pos", pos_src), 0);

    // The callback can read the aligned temporary but cannot return its address.
    let escaped = r#"
^attrs.packed.byte
struct Wire { pub tag: u8, pub id: u64 }
fn main() -> i32 {
    var w = Wire { tag: 1u8, id: 2u64 }
    const field = Wire.field(.id) match { f? => f, null => meta.compilation.err("missing") }
    let pointer = field.with_ref(w.ref) do |p| p;
    pointer.*.as(i32)
}
"#;
    let (errors, diagnostics) = check_source("s2_packed_ref_escape", escaped);
    assert!(
        errors > 0 && diagnostics.contains("7306") && diagnostics.contains("nonescaping_args"),
        "{diagnostics}"
    );

    // Negative 1: `FieldOf.ptr` on misaligned `packed.byte` field rejected with E2211.
    let neg_byte_ptr = r#"
^attrs.packed.byte
struct Wire { pub tag: u8, pub id: u64 }
fn main() -> i32 {
    var w = Wire { tag: 1u8, id: 2u64 }
    const F_ID = Wire.field(.id) match { f? => f, null => meta.compilation.err("missing") }
    let _ = F_ID.ptr(w.ref);
    0i32
}
"#;
    let (e1, d1) = check_source("s2_packed_byte_ptr_neg", neg_byte_ptr);
    assert!(e1 > 0 && d1.contains("2211"), "expected E2211:\n{d1}");

    // Negative 2: `FieldOf.ptr` on `packed.bit` field rejected with E2211.
    let neg_bit_ptr = r#"
^attrs.packed.bit
struct Bits { pub a: u8, pub b: bool }
fn main() -> i32 {
    var b = Bits { a: 1u8, b: true }
    const F_A = Bits.field(.a) match { f? => f, null => meta.compilation.err("missing") }
    let _ = F_A.ptr(b.ref);
    0i32
}
"#;
    let (e2, d2) = check_source("s2_packed_bit_ptr_neg", neg_bit_ptr);
    assert!(e2 > 0 && d2.contains("2211"), "expected E2211:\n{d2}");

    // Negative 3: `FieldOf.with_ref` on `packed.bit` field rejected with E2211.
    let neg_bit_with_ref = r#"
^attrs.packed.bit
struct Bits { pub a: u8, pub b: bool }
fn main() -> i32 {
    var b = Bits { a: 1u8, b: true }
    const F_A = Bits.field(.a) match { f? => f, null => meta.compilation.err("missing") }
    let _ = F_A.with_ref(b.ref) do |p| p.*;
    0i32
}
"#;
    let (e3, d3) = check_source("s2_packed_bit_with_ref_neg", neg_bit_with_ref);
    assert!(e3 > 0 && d3.contains("2211"), "expected E2211:\n{d3}");
}

#[test]
fn stage2_struct_init_reverse_drop_and_finish_e2e() {
    let src = r#"
enum InitErr { Abort }

struct Tracked {
    pub id: i64,
    pub log: *i64,
}

impl Drop for Tracked {
    fn drop(*self) {
        self.log.*.* = self.log.*.* * 10i64 + self.id.*;
    }
}

struct Triple {
    pub first: Tracked,
    pub second: Tracked,
    pub third: Tracked,
}

fn fail_step() -> !InitErr i64 {
    error InitErr.Abort
}

fn partial_abort(log: *i64) -> !InitErr Triple {
    var builder = meta.StructInit<Triple>.new();
    const F0 = Triple.field(.first) match { f? => f, null => meta.compilation.err("m0") }
    const F2 = Triple.field(.third) match { f? => f, null => meta.compilation.err("m2") }
    builder.put(F0, Tracked { id: 1i64, log: log });
    builder.put(F2, Tracked { id: 3i64, log: log });
    let _ = fail_step()!;
    builder.finish() match {
        v? => v,
        null => error InitErr.Abort,
    }
}

fn complete_build(log: *i64) -> ?Triple {
    var builder = meta.StructInit<Triple>.new();
    const F0 = Triple.field(.first) match { f? => f, null => meta.compilation.err("m0") }
    const F1 = Triple.field(.second) match { f? => f, null => meta.compilation.err("m1") }
    const F2 = Triple.field(.third) match { f? => f, null => meta.compilation.err("m2") }
    builder.put(F2, Tracked { id: 3i64, log: log });
    if not builder.has(F2) or builder.has(F0) or builder.is_complete() {
        return null;
    }
    builder.put(F0, Tracked { id: 1i64, log: log });
    builder.put(F1, Tracked { id: 2i64, log: log });
    if not builder.is_complete() {
        return null;
    }
    builder.finish()
}

struct Mixed {
    pub first: Tracked,
    pub label: ?str,
    pub last: Tracked,
}

fn main() -> i32 {
    -- Test A: early `!` drops initialized fields in reverse declaration order (3 then 1),
    -- and NEVER drops uninitialized `second`!
    var log_a: i64 = 0i64;
    partial_abort(log_a.ref) match {
        _! => return 1i32,
        error _ => {},
    }
    if log_a != 31i64 {
        return 2i32;
    }

    -- Test B: complete `finish()` returns valid Triple without premature drops,
    -- and when the returned Triple drops at scope exit it drops 3, 2, 1!
    var log_b: i64 = 0i64;
    do {
        let t? = complete_build(log_b.ref) else { return 3i32; }
        if log_b != 0i64 {
            return 4i32;
        }
        if t.first.id != 1i64 or t.second.id != 2i64 or t.third.id != 3i64 {
            return 5i32;
        }
    }
    if log_b != 321i64 {
        return 6i32;
    }
    -- Replacing a live field drops its old value immediately. Overwriting
    -- Copy fields still sets their mask bits without running any cleanup.
    var trace = 0i64;
    do {
        var builder = meta.StructInit<Mixed>.new();
        const first = Mixed.field(.first).unwrap();
        const label = Mixed.field(.label).unwrap();
        const last = Mixed.field(.last).unwrap();
        builder.put(first, Tracked { id: 1i64, log: trace.ref });
        builder.put(label, "before");
        builder.put(last, Tracked { id: 2i64, log: trace.ref });
        builder.put(first, Tracked { id: 3i64, log: trace.ref });
        builder.put(label, "after");
        if trace != 1i64 or not builder.is_complete() {
            return 7i32;
        }
    }
    if trace != 123i64 {
        return 8i32;
    }
    0i32
}
"#;
    assert_eq!(build_and_run("s2_struct_init_e2e", src), 0);
}

#[test]
fn stage2_local_reflection_receiver_supplies_runtime_call_type_argument() {
    let src = r#"
struct Row {
    number: i64,
    enabled: bool,
}

fn sample(comptime T: Type) -> T {
    inline when {
        T == i64 => 51i64,
        T == bool => true,
        else => meta.compilation.err("unexpected field type"),
    }
}

fn make(comptime T: Type) -> ?T {
    const fields = T.fields();
    var builder = meta.StructInit<T>.new();
    inline for i in 0..fields.len() {
        const member = fields.get(i) match {
            field? => field,
            null => meta.compilation.err("missing field"),
        }
        builder.put(member, sample(member.Type()));
    }
    builder.finish()
}

fn main() -> i32 {
    let row? = make(Row) else { return 1i32; }
    if row.number == 51i64 and row.enabled { 0i32 } else { 2i32 }
}
"#;
    assert_eq!(build_and_run("s2_local_reflection_receiver", src), 0);
}

#[test]
fn stage2_variant_of_unified_reflect_enum_and_union_e2e() {
    let src = r#"
enum Msg {
    ^{ note: "empty_variant" }
    empty,
    pair(i64, bool),
    ^{ note: "named_variant" }
    labeled { code: i64, ok: bool },
}

^attrs.layout.base_type(Symbol)
enum HttpVerb {
    get = .GET,
    post = .POST,
}

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
enum OpCode {
    nop = 0u8,
    add = 1u8,
}

^attrs.abi(.c)
union RawWord {
    u: u64,
    f: f64,
}

pure comptime fn verify_reflection() -> i64 {
    -- 1. Ordinary enum via VariantOf + unified reflect_enum
    const VS = Msg.variants();
    if VS.len() != 3 { return 1i64; }
    if VS[0].attr(.note, str) != "empty_variant" { return 2i64; }
    if VS[2].attr(.note, str) != "named_variant" { return 3i64; }
    if VS[2].fields().len() != 2 { return 4i64; }
    if VS[2].fields()[0].Type() != i64 or VS[2].fields()[1].Type() != bool { return 5i64; }

    const CT_VAL: Msg = VS[2].comptime_construct((77i64, true));
    if not VS[2].comptime_is_active(CT_VAL) or VS[0].comptime_is_active(CT_VAL) {
        return 6i64;
    }
    const FVALS = meta.enums.comptime_enum_variant_field_values(CT_VAL);
    if FVALS.get(.code, i64) != 77i64 {
        return 7i64;
    }

    const E_ORD = meta.reflect_enum(Msg) match {
        info! => info,
        error _ => meta.compilation.err("reflect Msg failed"),
    }
    if E_ORD.encoding() != meta.EnumEncoding.ordinary { return 8i64; }
    if E_ORD.variants()[0].attributes().len() != 1 { return 9i64; }

    -- 2. Symbol enum
    const SYM_VS = HttpVerb.variants();
    if SYM_VS.len() != 2 { return 10i64; }
    if SYM_VS[0].symbol_code() != .GET or SYM_VS[1].symbol_code() != .POST { return 11i64; }
    const E_SYM = meta.reflect_enum(HttpVerb) match {
        info! => info,
        error _ => meta.compilation.err("reflect HttpVerb failed"),
    }
    if E_SYM.encoding() != meta.EnumEncoding.symbol_enum { return 12i64; }
    if E_SYM.variants()[0].symbol_code() != .GET or E_SYM.variants()[1].symbol_code() != .POST {
        return 13i64;
    }

    -- 3. Fixed-bit enum
    const BIT_VS = OpCode.variants();
    if BIT_VS.len() != 2 { return 14i64; }
    const BL0 = BIT_VS[0].bit_layout() match {
        bl? => bl,
        null => meta.compilation.err("missing bit_layout 0"),
    }
    const BL1 = BIT_VS[1].bit_layout() match {
        bl? => bl,
        null => meta.compilation.err("missing bit_layout 1"),
    }
    if BL0.width() != 8 or BL0.BaseType() != u8 or BL0.mask() != 255 or BL0.value() != 0 {
        return 15i64;
    }
    if BL1.value() != 1 { return 16i64; }
    const E_BITS = meta.reflect_enum(OpCode) match {
        info! => info,
        error _ => meta.compilation.err("reflect OpCode failed"),
    }
    if E_BITS.encoding() != meta.EnumEncoding.fixed_bits { return 17i64; }
    if E_BITS.bit_width() != 8 or E_BITS.BitBaseType() != u8 { return 18i64; }
    if E_BITS.variants()[1].bit_value() != 1 { return 19i64; }

    -- 4. Real reflect_union
    const U_INFO = meta.reflect_union(RawWord) match {
        info! => info,
        error _ => meta.compilation.err("reflect RawWord failed"),
    }
    if not U_INFO.is_c_abi() or U_INFO.fields().len() != 2 { return 20i64; }
    if U_INFO.fields()[0].name() != .u or U_INFO.fields()[0].FieldType() != u64 { return 21i64; }
    if U_INFO.fields()[1].name() != .f or U_INFO.fields()[1].FieldType() != f64 { return 22i64; }

    0i64
}

fn main() -> i32 {
    const OK = verify_reflection();
    if OK != 0i64 {
        return OK.as(i32);
    }
    const V_LABELED = Msg.variant(.labeled) match {
        v? => v,
        null => meta.compilation.err("missing labeled"),
    }
    var m: Msg = V_LABELED.construct((88i64, true));
    if not V_LABELED.is_active(m.ref) {
        return 30i32;
    }
    const VF_CODE = V_LABELED.fields()[0];
    let code_p? = VF_CODE.ptr(m.ref) else { return 31i32; }
    code_p.* = 99i64;
    m match {
        .labeled { code, ok } => if code == 99i64 and ok { 0i32 } else { 32i32 },
        _ => 33i32,
    }
}
"#;
    assert_eq!(build_and_run("s2_variants_enum_union_e2e", src), 0);
}

#[test]
fn stage2_object_decode_attrs_positive_and_negative() {
    let pos_src = r#"
struct JsonFieldSchema {
    pub rename: ?str = null,
    pub skip: bool = false,
    pub limit: usize = 64usize,
}

struct User {
    ^{ json_rename: "user_id", json_skip: true, unrelated_key: 123 }
    pub id: i64,
    ^{ json_limit: 128 }
    pub name: str,
}

pure comptime fn check_decode() -> i64 {
    const FS = User.fields();
    const C0: JsonFieldSchema = FS[0].attrs().decode_attrs(JsonFieldSchema, .domain_prefix = "json_");
    if C0.rename != "user_id" or not C0.skip or C0.limit != 64usize {
        return 1i64;
    }
    const C1: JsonFieldSchema = FS[1].attrs().decode_attrs(JsonFieldSchema, .domain_prefix = "json_");
    if C1.rename != null or C1.skip or C1.limit != 128usize {
        return 2i64;
    }
    0i64
}

fn main() -> i32 {
    const OK = check_decode();
    OK.as(i32)
}
"#;
    assert_eq!(build_and_run("s2_decode_attrs_pos", pos_src), 0);

    // Negative 1: misspelled key under domain_prefix
    let neg_typo = r#"
struct JsonFieldSchema {
    pub rename: ?str = null,
    pub skip: bool = false,
}
struct User {
    ^{ json_renmae: "uid" }
    pub id: i64,
}
comptime fn bad() -> JsonFieldSchema {
    User.fields()[0].attrs().decode_attrs(JsonFieldSchema, .domain_prefix = "json_")
}
fn main() -> i32 {
    const _ = bad();
    0i32
}
"#;
    let (e1, d1) = check_source("s2_decode_attrs_typo", neg_typo);
    assert!(
        e1 > 0 && d1.contains("json_renmae"),
        "expected compile error citing misspelled key `json_renmae`, got:\n{d1}"
    );

    // Negative 2: wrong value type for attribute
    let neg_type = r#"
struct JsonFieldSchema {
    pub limit: usize = 64usize,
}
struct User {
    ^{ json_limit: "not_a_number" }
    pub id: i64,
}
comptime fn bad() -> JsonFieldSchema {
    User.fields()[0].attrs().decode_attrs(JsonFieldSchema, .domain_prefix = "json_")
}
fn main() -> i32 {
    const _ = bad();
    0i32
}
"#;
    let (e2, d2) = check_source("s2_decode_attrs_bad_type", neg_type);
    assert!(
        e2 > 0 && d2.contains("json_limit"),
        "expected compile error citing wrong type for `json_limit`, got:\n{d2}"
    );
}

#[test]
fn stage2_wave1_four_compiler_fixes_e2e() {
    let src = r#"
use meta.ast.{Token, TokenBuffer};
use meta.VariantSpec;

pure comptime fn check_all_four() -> i64 {
    -- Fix 1: ComptimeIndex bracket range slicing on List, Object, and TokenBuffer
    let xs: List<Integer> = [10, 20, 30, 40];
    let s1 = xs[1..3];
    let s2 = xs[1..];
    let s3 = xs[..2];
    let s4 = xs[..];
    if s1.len() != 2 or s1[0] != 20 or s1[1] != 30 { return 1i64; }
    if s2.len() != 3 or s2[0] != 20 or s2[2] != 40 { return 2i64; }
    if s3.len() != 2 or s3[0] != 10 or s3[1] != 20 { return 3i64; }
    if s4.len() != 4 { return 4i64; }

    let obj: Object = { a: 1, b: 2, c: 3, d: 4 }
    let os1 = obj[1..3];
    let os2 = obj[2..];
    let os3 = obj[..2];
    let os4 = obj[..];
    if os1.len() != 2 or os1.key(0) != .b or os1.key(1) != .c { return 5i64; }
    if os2.len() != 2 or os2.key(0) != .c { return 6i64; }
    if os3.len() != 2 or os3.key(1) != .b { return 7i64; }
    if os4.len() != 4 { return 8i64; }

    let tb = TokenBuffer.from_tokens([Token.ident("a"), Token.ident("b"), Token.ident("c")]);
    if tb[1].text() != "b" { return 9i64; }
    if tb[1..3].len() != 2 or tb[..2].len() != 2 or tb[1..].len() != 2 or tb[..].len() != 3 {
        return 10i64;
    }

    -- Fix 2: PostLambdaBody `do { _0 + 1 }` on polymorphic `%c comptime fn`
    let mapped = xs.map do { _0 + 1 };
    if mapped.len() != 4 or mapped[0] != 11 or mapped[3] != 41 {
        return 11i64;
    }

    -- Fix 3: Cross-package `VariantSpec.named(.rec) { ok: bool, count: u32 }`
    let vspec = VariantSpec.named(.rec) { ok: bool, count: u32 };
    if vspec.name() != .rec or vspec.field_names().len() != 2 or vspec.field_types()[0] != bool {
        return 12i64;
    }

    -- Fix 4: Nested `List<List<Integer>>` with `concat` does NOT accidentally flatten inner lists!
    let a: List<Integer> = [1, 2];
    let b: List<Integer> = [3, 4, 5];
    let nested1: List<List<Integer>> = [a];
    let nested2: List<List<Integer>> = [b];
    let both: List<List<Integer>> = nested1.concat(nested2);
    if both.len() != 2 { return 13i64; }
    if both[0].len() != 2 or both[0][0] != 1 or both[0][1] != 2 { return 14i64; }
    if both[1].len() != 3 or both[1][2] != 5 { return 15i64; }

    0i64
}

fn main() -> i32 {
    const OK = check_all_four();
    OK.as(i32)
}
"#;
    assert_eq!(build_and_run("s2_wave1_four_fixes_e2e", src), 0);
}
