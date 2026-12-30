//! Live End-to-End Native Execution Verification for the Pure-FCU Build & Test Pipeline
//! (`fcu_driver` -> `fcu_elab` -> `fcu_verify` -> `fcu_iir` -> `fcu_codegen` -> `LlvmCapiBuilderSink`
//! -> native ELF execution, ZERO `nir::Package`, ZERO `iir::Package`, ZERO textual `.ll`).
//!
//! 1. `hello_std_native`: Real Flurry program using `std.prelude.*` (`println`, `Vec`, `String`,
//!    `DefaultAllocator`) built via `build_path_fcu`, executed natively, verifying exact stdout & exit 0.
//! 2. `soa_kit_tests_native`: Real `packages/soa_kit` built & executed natively via
//!    `test_path_fcu` against real `library/` sysroot.
//! 3. `json_kit_tests_native`: Real `packages/json_kit` (25/25 tests) built & executed natively via
//!    `test_path_fcu`, PLUS warm re-run after editing 1 test proving `.flobj` + `.so` cache reuse!
//! 4. `complex_flurry_native`: Real `tmp/json_bench/complex/flurry/` built via `build_path_fcu`
//!    and executed natively, verifying valid benchmark output & exit 0.

#[path = "common/scratch.rs"]
mod scratch;

use scratch::TempDir;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, test_path_fcu};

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

fn fresh_temp_dir(tag: &str) -> TempDir {
    TempDir::new(tag)
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("mkdir dst");
    for entry in fs::read_dir(src).expect("read_dir src") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        if name == "target" || name == ".git" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path);
        } else {
            fs::copy(&src_path, &dst_path).expect("copy file");
        }
    }
}

#[test]
fn hello_std_native() {
    let sysroot = sysroot_dir();
    let work = fresh_temp_dir("hello_std");
    let cache_dir = work.join("cache");
    let src_path = work.join("hello_std.fl");
    let exe_path = work.join("hello_std_bin");

    let source = r#"
use std.prelude.*;

pub fn main() -> i32 {
    var nums = Vec<i64>.new();
    nums.ref.push(10i64)! { _ => builtin.control.runtime_abort() };
    nums.ref.push(20i64)! { _ => builtin.control.runtime_abort() };
    nums.ref.push(12i64)! { _ => builtin.control.runtime_abort() };

    var sum: i64 = 0i64;
    var i: usize = 0usize;
    while i < nums.ref.len() {
        let v = nums.ref.get(i) match { x? => x, null => 0i64 };
        sum = sum + v;
        i = i + 1usize;
    }

    var msg = String.from_str("hello flurry fcu")! { _ => builtin.control.runtime_abort() };
    println("msg={}, sum={}, len={}", msg.ref.as_str(), sum, nums.ref.len())! { _ => builtin.control.runtime_abort() };
    0i32
}
"#;
    fs::write(&src_path, source).expect("write hello_std.fl");

    let report = build_path_fcu(
        &src_path,
        &sysroot,
        &cache_dir,
        &exe_path,
        FcuBuildOptions::default(),
    )
    .expect("build_path_fcu must compile hello_std.fl cleanly");

    eprintln!(
        "[hello_std_native] units={} drop_glues={} cgus={} fe={:.1}ms mono={:.1}ms cg+link={:.1}ms total={:.1}ms",
        report.mono_units_count,
        report.drop_glue_units_count,
        report.cgu_count,
        report.frontend_ms,
        report.mono_lower_ms,
        report.codegen_and_link_ms,
        report.total_ms,
    );

    let out = Command::new(&exe_path)
        .output()
        .expect("execute native hello_std binary");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "hello_std native binary failed (status={:?}):\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );
    assert_eq!(stdout, "msg=hello flurry fcu, sum=42, len=3\n");
}

#[test]
fn soa_kit_tests_native() {
    let root = repo_root();
    let sysroot = sysroot_dir();
    let soa_pkg = root.join("packages/soa_kit");
    let work = fresh_temp_dir("soa_kit");
    let cache_dir = work.join("cache");
    let out_dir = work.join("out");

    let report = test_path_fcu(
        &soa_pkg,
        &sysroot,
        &cache_dir,
        &out_dir,
        FcuBuildOptions::default(),
    )
    .expect("test_path_fcu must compile and run packages/soa_kit");

    eprintln!(
        "[soa_kit_tests_native] passed={}/{} units={} drop_glues={} fe={:.1}ms mono={:.1}ms cg+link={:.1}ms run={:.1}ms",
        report.passed_tests,
        report.total_tests,
        report.mono_units_count,
        report.drop_glue_units_count,
        report.frontend_ms,
        report.mono_lower_ms,
        report.codegen_and_link_ms,
        report.run_tests_ms,
    );
    for case in &report.cases {
        if !case.passed {
            eprintln!(
                "  FAIL {} (exit={:?}): stdout={:?} stderr={:?}",
                case.name, case.exit_code, case.stdout, case.stderr
            );
        }
    }

    let expected = [
        "column_reads_preserve_the_allocator_state",
        "soa_allocation_counts_column_padding_once_per_block",
        "soa_cache_locality_benchmark",
        "soa_drops_whole_rows_and_reverse_fields",
        "soa_gathered_rows_keep_their_external_targets",
        "soa_generated_column_names_beyond_sixteen",
        "soa_layout_overflow_preserves_live_rows",
        "soa_tuple_vec_arities_and_fixed_buffer_oom",
        "soa_tuple_vec_columns_and_struct_of_tuple",
        "soa_tuple_vec_non_copy_drop_and_arena",
        "soa_vec_arena_allocator_and_fixed_buffer_oom",
        "soa_vec_non_copy_strings_zst_and_drop_safety",
        "soa_vec_struct_layout_and_columns",
    ];
    let mut executed: Vec<_> = report
        .cases
        .iter()
        .map(|case| case.name.rsplit('.').next().unwrap())
        .collect();
    executed.sort_unstable();
    assert_eq!(executed, expected);
    assert_eq!(report.total_tests, expected.len());
    assert_eq!(report.passed_tests, expected.len());
    assert_eq!(report.failed_tests, 0);
}

#[test]
fn json_kit_tests_native() {
    let root = repo_root();
    let sysroot = sysroot_dir();
    let work = fresh_temp_dir("json_kit");
    let pkg_copy = work.join("json_kit");
    copy_dir_recursive(&root.join("packages/json_kit"), &pkg_copy);
    // Point package.fl dependency paths back to real workspace packages if relative.
    let pkg_fl = pkg_copy.join("package.fl");
    if pkg_fl.is_file() {
        let text = fs::read_to_string(&pkg_fl).expect("read json_kit/package.fl");
        let patched = text.replace("\"../", &format!("\"{}/", root.join("packages").display()));
        fs::write(&pkg_fl, patched).expect("patch json_kit/package.fl");
    }

    let cache_dir = work.join("cache");
    let out_dir = work.join("out");

    // 1. Cold run: compile & run all 25 json_kit tests natively.
    let cold = test_path_fcu(
        &pkg_copy,
        &sysroot,
        &cache_dir,
        &out_dir,
        FcuBuildOptions::default(),
    )
    .expect("cold test_path_fcu must compile and run packages/json_kit");

    eprintln!(
        "[json_kit_tests_native cold] passed={}/{} units={} hits={} misses={} so_reused={} total={:.1}ms",
        cold.passed_tests,
        cold.total_tests,
        cold.mono_units_count,
        cold.codegen.cache_hits,
        cold.codegen.cache_misses,
        cold.shared_lib_reused,
        cold.total_ms,
    );
    for case in &cold.cases {
        if !case.passed {
            eprintln!(
                "  FAIL {} (exit={:?}): stdout={:?} stderr={:?}",
                case.name, case.exit_code, case.stdout, case.stderr
            );
        }
    }
    assert_eq!(cold.total_tests, 30, "json_kit must have 30 tests");
    assert_eq!(
        cold.passed_tests, 30,
        "all 30/30 json_kit tests must pass natively"
    );

    // 2. Edit a test in `src/conformance_tests.fl` and verify warm CGU + shared-lib reuse!
    let conf_path = pkg_copy.join("src/conformance_tests.fl");
    let mut conf_src = fs::read_to_string(&conf_path).expect("read conformance_tests.fl");
    conf_src.push_str("\n-- warm CGU cache test edit\n");
    fs::write(&conf_path, conf_src).expect("write edited conformance_tests.fl");

    let warm = test_path_fcu(
        &pkg_copy,
        &sysroot,
        &cache_dir,
        &out_dir,
        FcuBuildOptions::default(),
    )
    .expect("warm test_path_fcu must succeed after test edit");

    eprintln!(
        "[json_kit_tests_native warm] passed={}/{} hits={} misses={} so_reused={} cg+link={:.1}ms total={:.1}ms",
        warm.passed_tests,
        warm.total_tests,
        warm.codegen.cache_hits,
        warm.codegen.cache_misses,
        warm.shared_lib_reused,
        warm.codegen_and_link_ms,
        warm.total_ms,
    );
    for case in &warm.cases {
        if !case.passed {
            eprintln!(
                "  [warm FAIL] {} exit={:?} stdout={:?} stderr={:?}",
                case.name, case.exit_code, case.stdout, case.stderr
            );
        }
    }
    assert_eq!(warm.passed_tests, 30);
    assert!(
        warm.codegen.cache_hits > 0,
        "warm re-run after editing a test must hit cached library .flobj CGUs"
    );
    assert!(
        warm.shared_lib_reused,
        "warm re-run after editing only a test must reuse cached library .so"
    );
}

#[test]
fn complex_flurry_native() {
    let root = repo_root();
    let sysroot = sysroot_dir();
    let bench_pkg = root.join("tmp/json_bench/complex/flurry");
    if !bench_pkg.exists() {
        panic!("expected real benchmark package at {}", bench_pkg.display());
    }

    let work = fresh_temp_dir("complex_flurry");
    let cache_dir = work.join("cache");
    let exe_path = work.join("complex_flurry_bin");

    let report = build_path_fcu(
        &bench_pkg,
        &sysroot,
        &cache_dir,
        &exe_path,
        FcuBuildOptions::default(),
    )
    .expect("build_path_fcu must compile tmp/json_bench/complex/flurry/");

    eprintln!(
        "[complex_flurry_native] units={} drop_glues={} cgus={} fe={:.1}ms mono={:.1}ms cg+link={:.1}ms total={:.1}ms",
        report.mono_units_count,
        report.drop_glue_units_count,
        report.cgu_count,
        report.frontend_ms,
        report.mono_lower_ms,
        report.codegen_and_link_ms,
        report.total_ms,
    );

    let out = Command::new(&exe_path)
        .output()
        .expect("execute native complex_flurry binary");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "complex_flurry native binary failed (status={:?}):\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );
    assert!(
        stdout.contains("COMPLEX|flurry_json_kit|"),
        "expected COMPLEX|flurry_json_kit| benchmark rows in stdout, got:\n{stdout}"
    );
}

#[test]
fn wrapping_arithmetic_operators_comptime_and_runtime() {
    let sysroot = sysroot_dir();
    let work = fresh_temp_dir("wrapping_ops");
    let cache_dir = work.join("cache");
    let out_dir = work.join("out");
    fs::create_dir_all(&out_dir).unwrap();

    let src = r#"use std.prelude.*;

struct Counter {
    val: u8,
}

fn id_u8(x: u8) -> u8 { x }
fn id_i8(x: i8) -> i8 { x }
fn id_i64(x: i64) -> i64 { x }
fn id_u128(x: u128) -> u128 { x }
fn id_i128(x: i128) -> i128 { x }

const CT_U8_ADD: u8 = 250u8 +% 10u8;
const CT_U8_SUB: u8 = 0u8 -% 1u8;
const CT_U8_MUL: u8 = 200u8 *% 2u8;
const CT_U8_DIV: u8 = 250u8 /% 10u8;
const CT_I8_DIV_WRAP: i8 = -128i8 /% -1i8;
const CT_U128_MAX: u128 = 0u128 -% 1u128;
const CT_U128_ADD_WRAP: u128 = CT_U128_MAX +% 1u128;
const CT_I128_MIN: i128 = -170141183460469231731687303715884105727i128 -% 1i128;
const CT_I128_DIV_WRAP: i128 = CT_I128_MIN /% -1i128;

comptime fn ct_loop_wrapping() -> u8 {
    var acc: u8 = 200u8;
    var i: u32 = 0;
    while i < 10 {
        acc = acc +% 30u8;
        i += 1;
    }
    acc = acc -% 250u8;
    acc = acc *% 3u8;
    acc = acc /% 2u8;
    acc
}

comptime fn ct_signed_compound() -> i8 {
    var x: i8 = -128i8;
    x = x /% -1i8;
    x = x -% 1i8;
    x = x +% 2i8;
    x = x *% 2i8;
    x
}

const CT_LOOP_RES: u8 = ct_loop_wrapping();
const CT_SIGNED_COMP: i8 = ct_signed_compound();

test wrapping_comptime_and_runtime {
    assert(CT_U8_ADD == 4u8);
    assert(CT_U8_SUB == 255u8);
    assert(CT_U8_MUL == 144u8);
    assert(CT_U8_DIV == 25u8);
    assert(CT_I8_DIV_WRAP == -128i8);
    assert(CT_U128_ADD_WRAP == 0u128);
    assert(CT_I128_DIV_WRAP == CT_I128_MIN);
    assert(CT_LOOP_RES == 119u8);
    assert(CT_SIGNED_COMP == 2i8);

    assert(id_u8(250u8) +% id_u8(10u8) == 4u8);
    assert(id_u8(0u8) -% id_u8(1u8) == 255u8);
    assert(id_u8(200u8) *% id_u8(2u8) == 144u8);
    assert(id_u8(250u8) /% id_u8(10u8) == 25u8);
    assert(id_u8(250u8) +% id_u8(10u8) *% id_u8(2u8) == 14u8);

    assert(id_i8(127i8) +% id_i8(1i8) == -128i8);
    assert(id_i8(-128i8) -% id_i8(1i8) == 127i8);
    assert(id_i8(100i8) *% id_i8(2i8) == -56i8);
    assert(id_i8(-128i8) /% id_i8(-1i8) == -128i8);

    let i64_min = id_i64(-9223372036854775807i64) -% 1i64;
    assert(i64_min /% id_i64(-1i64) == i64_min);
    let u128_max = id_u128(0u128) -% 1u128;
    assert(u128_max +% 1u128 == 0u128);
    let i128_min = id_i128(-170141183460469231731687303715884105727i128) -% 1i128;
    assert(i128_min /% id_i128(-1i128) == i128_min);

    var a: u8 = 250u8;
    a = a +% 10u8;
    assert(a == 4u8);
    a = a -% 10u8;
    assert(a == 250u8);
    a = a *% 2u8;
    assert(a == 244u8);
    a = a /% 4u8;
    assert(a == 61u8);

    var c = Counter { val: 250u8 };
    c.val = c.val +% 10u8;
    assert(c.val == 4u8);
    let p = c.val.ref;
    p.* = p.* -% 5u8;
    assert(c.val == 255u8);
}
"#;
    let file = work.join("wrapping.fl");
    fs::write(&file, src).unwrap();
    let report = luna::fcu_driver::test_path_fcu(
        &file,
        &sysroot,
        &cache_dir,
        &out_dir,
        FcuBuildOptions::default(),
    )
    .expect("wrapping operators test must compile and pass");
    assert_eq!(report.failed_tests, 0);
    assert_eq!(report.passed_tests, 1);

    let bad_float = work.join("bad_float.fl");
    fs::write(
        &bad_float,
        "use std.prelude.*;\nfn f(a: f64, b: f64) -> f64 { a +% b }\n",
    )
    .unwrap();
    let check_float =
        luna::fcu_driver::check_path_fcu(&bad_float, &sysroot, &cache_dir, 1).unwrap();
    assert!(
        check_float.has_errors(),
        "wrapping op on f64 must be rejected"
    );

    let bad_ctint = work.join("bad_ctint.fl");
    fs::write(&bad_ctint, "use std.prelude.*;\nconst X = 250 +% 10;\n").unwrap();
    let check_ctint =
        luna::fcu_driver::check_path_fcu(&bad_ctint, &sysroot, &cache_dir, 1).unwrap();
    assert!(
        check_ctint.has_errors(),
        "wrapping op on unbounded comptime_int must be rejected"
    );
}

#[test]
fn pub_mod_exports_file_and_dir_modules_native() {
    let sysroot = sysroot_dir();
    let work = fresh_temp_dir("pub_mod_e2e");
    let cache_dir = work.join("cache");

    // 1. Library package exporting file module `alpha.fl` and directory module `nested/mod.fl` -> `leaf.fl`
    let mylib = work.join("mylib");
    fs::create_dir_all(mylib.join("src/nested")).unwrap();
    fs::write(
        mylib.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.local",
    name: "mylib",
    version: "0.1.0",
    entry: "src/lib.fl",
    implicit_prelude: false,
    dependencies: {},
}
"#,
    )
    .unwrap();
    let lib_src = "pub mod alpha;\npub mod nested;\n";
    fs::write(mylib.join("src/lib.fl"), lib_src).unwrap();
    fs::write(
        mylib.join("src/alpha.fl"),
        "pub fn from_alpha() -> i32 { 30i32 }\n",
    )
    .unwrap();
    fs::write(mylib.join("src/nested/mod.fl"), "pub mod leaf;\n").unwrap();
    fs::write(
        mylib.join("src/nested/leaf.fl"),
        "pub fn from_leaf() -> i32 { 12i32 }\n",
    )
    .unwrap();
    fs::write(
        mylib.join("src/secret.fl"),
        "pub fn hidden() -> i32 { 99i32 }\n",
    )
    .unwrap();

    // 2. Consumer package importing exported modules (cold + warm cache).
    let app_ok = work.join("app_ok");
    fs::create_dir_all(app_ok.join("src")).unwrap();
    fs::write(
        app_ok.join("package.fl"),
        format!(
            r#"pub const PACKAGE = {{
    namespace: "test.local",
    name: "app_ok",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {{
        std: {{
            namespace: "lang.flurry",
        }},
        mylib: {{
            namespace: "test.local",
            version: "^0.1.0",
            path: "{}",
        }},
    }},
}}
"#,
            mylib.display()
        ),
    )
    .unwrap();
    fs::write(
        app_ok.join("src/main.fl"),
        r#"use std.prelude.*;
use mylib.alpha.from_alpha;
use mylib.nested.leaf.from_leaf;

pub fn main() -> i32 {
    println("sum={}", from_alpha() + from_leaf())! { _ => {} };
    0i32
}
"#,
    )
    .unwrap();

    let exe_path = work.join("app_ok_bin");
    for pass in ["cold", "warm"] {
        build_path_fcu(
            &app_ok,
            &sysroot,
            &cache_dir,
            &exe_path,
            FcuBuildOptions::default(),
        )
        .unwrap_or_else(|e| panic!("{pass} build_path_fcu for pub mod consumer failed: {e}"));
        let out = Command::new(&exe_path)
            .output()
            .expect("execute pub mod consumer binary");
        assert!(
            out.status.success(),
            "{pass} pub mod binary failed: stdout={:?} stderr={:?}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "sum=42\n");
    }

    // 3. Consumer trying to import undeclared `secret.fl` must be rejected.
    let app_bad = work.join("app_bad");
    fs::create_dir_all(app_bad.join("src")).unwrap();
    fs::write(
        app_bad.join("package.fl"),
        format!(
            r#"pub const PACKAGE = {{
    namespace: "test.local",
    name: "app_bad",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {{
        mylib: {{
            namespace: "test.local",
            version: "^0.1.0",
            path: "{}",
        }},
    }},
}}
"#,
            mylib.display()
        ),
    )
    .unwrap();
    fs::write(
        app_bad.join("src/main.fl"),
        "use mylib.secret.hidden;\npub fn main() -> i32 { hidden() }\n",
    )
    .unwrap();
    let bad_check = luna::fcu_driver::check_path_fcu(&app_bad, &sysroot, &cache_dir, 1);
    assert!(
        bad_check.is_err() || bad_check.as_ref().is_ok_and(|r| r.has_errors()),
        "expected undeclared file module `mylib.secret` to be rejected across packages"
    );
}

#[test]
fn fixed_width_integers_preserve_bits_and_check_bounds() {
    let work = fresh_temp_dir("fixed_width");
    let sysroot = sysroot_dir();
    let cache = work.join("cache");
    let out = work.join("out");
    fs::create_dir_all(&out).unwrap();
    let source = work.join("width.fl");
    fs::write(
        &source,
        r#"use std.prelude.*;

^attrs.packed.bit
struct RangeBits {
    start: u34,
    len: u30,
}

fn start(r: RangeBits) -> u64 = r.start.as(u64);
fn length(r: RangeBits) -> u64 = r.len.as(u64);
fn widen(x: i7) -> i64 = x.as(i64);
fn wide(x: u83) -> u128 = x.as(u128);
fn twice(x: u34) -> u34 = x + x;
pure comptime fn wrapped(x: u7) -> u7 = x +% 1u7;
const ZERO: u7 = wrapped(127u7);

test widths {
    assert(Type.size_of(RangeBits) == 8usize);
    let s = 17_179_869_183u64;
    let l = 1_073_741_823u64;
    assert(start(RangeBits { start: s.as(u34), len: 7u30 }) == s);
    assert(length(RangeBits { start: 19u34, len: l.as(u30) }) == l);
    let packed = RangeBits { start: 9u34, len: 1u30 }
    assert(packed'bitvec.as(u64) == 17_179_869_193u64);
    assert(widen(-64i7) == -64i64);
    assert(wide(18446744073709551617u83) == 18446744073709551617u128);
    assert(twice(4u34) == 8u34);
    assert(ZERO == 0u7);
}
"#,
    )
    .unwrap();
    let report =
        test_path_fcu(&source, &sysroot, &cache, &out, FcuBuildOptions::default()).unwrap();
    assert_eq!((report.passed_tests, report.failed_tests), (1, 0));

    let bad = work.join("bad_width.fl");
    fs::write(
        &bad,
        r#"use std.prelude.*;
fn too_large() -> u30 = 1073741824u30;
fn too_small() -> i7 = -65i7;
fn distinct() -> u30 = 2u34;
"#,
    )
    .unwrap();
    let report = luna::fcu_driver::check_path_fcu(&bad, &sysroot, &cache, 1).unwrap();
    let messages = report.diagnostics.join("\n");
    for expected in ["1073741824", "-65", "expected `u30`, found `u34`"] {
        assert!(messages.contains(expected), "{messages}");
    }
}

#[test]
fn generic_option_case_field_and_parameterized_trait_impl_mangling() {
    let work = fresh_temp_dir("generic_option_case_and_param_impl");
    let sysroot = sysroot_dir();
    let cache = work.join("cache");
    let out = work.join("out");
    fs::create_dir_all(&out).unwrap();
    let source = work.join("main.fl");
    fs::write(
        &source,
        r#"use builtin.mem.NonNull;
use std.prelude.*;

struct Holder where T {
    ptr: ?NonNull<T>,
}

impl Holder<T> where T {
    fn empty() -> Self = Holder<T> { ptr: null };

    fn from_ptr(p: *T) -> Self = Holder<T> {
        ptr: unsafe { NonNull<T>.new_unchecked(p) },
    };

    fn is_some(*self) -> bool = self.ptr match {
        _? => true,
        null => false,
    };

    fn read_or(*self, fallback: T) -> T where requires T :- Copy = self.ptr match {
        nn? => unsafe { nn.as_ptr().* },
        null => fallback,
    };
}

trait Tagged where MODE: Symbol {
    fn tag_value(self) -> u64;
}

struct Target {
    base: u64,
}

impl Tagged<.alpha> for Target {
    fn tag_value(self) -> u64 = self.base + 10u64;
}

impl Tagged<.beta> for Target {
    fn tag_value(self) -> u64 = self.base + 20u64;
}

test generic_nonnull_niche_and_param_trait_impls {
    assert(Type.size_of(Holder<u64>) == 8usize);
    assert(Type.size_of(Holder<u8>) == 8usize);

    var x: u64 = 42u64;
    var empty_h = Holder<u64>.empty();
    assert(not empty_h.ref.is_some());
    assert(empty_h.ref.read_or(7u64) == 7u64);

    var full_h = Holder<u64>.from_ptr(x.ref);
    assert(full_h.ref.is_some());
    assert(full_h.ref.read_or(7u64) == 42u64);

    let a = (Target { base: 5u64 }).as(Tagged<.alpha>).tag_value();
    let b = (Target { base: 5u64 }).as(Tagged<.beta>).tag_value();
    assert(a == 15u64);
    assert(b == 25u64);
}
"#,
    )
    .unwrap();
    let report =
        test_path_fcu(&source, &sysroot, &cache, &out, FcuBuildOptions::default()).unwrap();
    assert_eq!((report.passed_tests, report.failed_tests), (1, 0));
}

#[test]
fn cached_field_reader_tracks_pointee_layout_across_modules() {
    let work = fresh_temp_dir("pointee_layout");
    let cache = work.join("cache");
    let exe = work.join("app");
    let entry = work.join("main.fl");
    fs::write(
        &entry,
        r#"
use reader;
use model.Record;
pub fn main() -> i32 {
    let r = Record { prefix: 0, answer: 42, tail: 19 }
    reader.get(r.ref)
}
"#,
    )
    .unwrap();
    fs::write(
        work.join("reader.fl"),
        r#"
use model.Record;
pub fn get(r: *Record) -> i32 { r.answer.* }
"#,
    )
    .unwrap();

    // The reader source and pointer ABI never change. The offset does.
    for (prefix, reused) in [("i32", false), ("i64", false), ("i64", true), ("i32", true)] {
        fs::write(
            work.join("model.fl"),
            format!("pub struct Record {{ prefix: {prefix}, answer: i32, tail: i32, }}"),
        )
        .unwrap();
        let report = build_path_fcu(
            &entry,
            &sysroot_dir(),
            &cache,
            &exe,
            FcuBuildOptions::default(),
        )
        .expect("build field reader");
        assert_eq!(
            Command::new(&exe).status().unwrap().code(),
            Some(42),
            "{prefix}"
        );
        if reused {
            assert!(report.codegen.cache_hits >= report.cgu_count);
        }
    }
}

#[test]
fn native_char_conversion_checks_scalar_boundaries() {
    let work = fresh_temp_dir("char_conversion");
    let exe = work.join("app");
    let entry = work.join("main.fl");
    fs::write(
        &entry,
        r#"
fn valid(code: u32) -> bool {
    let ch? = char.from_u32(code) else { return false; }
    ch.as_u32() == code
}
pub fn main() -> i32 {
    if not valid(0) or not valid(55295) or valid(55296) or valid(57343) { return 1; }
    if not valid(57344) or not valid(1114111) or valid(1114112) { return 2; }
    if valid(4294967295u32) { return 3; }
    0
}
"#,
    )
    .unwrap();
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        &work.join("cache"),
        &exe,
        FcuBuildOptions::default(),
    )
    .expect("build checked char conversion");
    assert_eq!(Command::new(&exe).status().unwrap().code(), Some(0));
}

#[test]
fn native_equality_injects_the_complete_optional_operand() {
    let work = fresh_temp_dir("optional_equality");
    let exe = work.join("app");
    let entry = work.join("main.fl");
    fs::write(
        &entry,
        r#"
fn same(x: ?i32, y: i32) -> bool = x == y;
fn different(x: ?usize, y: usize) -> bool = x != y;
fn nested(x: ??i32, y: ?i32) -> bool = x == y;
pub fn main() -> i32 {
    if not same(42, 42) or same(null, 0) or same(1, 2) { return 1; }
    if different(2, 2) or not different(null, 0) { return 2; }
    let missing: ?i32 = null;
    if nested(null, missing) or not nested(missing, missing) { return 3; }
    0
}
"#,
    )
    .unwrap();
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        &work.join("cache"),
        &exe,
        FcuBuildOptions::default(),
    )
    .expect("build optional equality");
    assert_eq!(Command::new(&exe).status().unwrap().code(), Some(0));
}

#[test]
fn cached_global_address_preserves_its_referent() {
    let work = fresh_temp_dir("global_address");
    let exe = work.join("app");
    let entry = work.join("main.fl");
    for kind in ["const", "static"] {
        for n in [42, 17, 42] {
            fs::write(
                &entry,
                format!(
                    r#"
{kind} N: i32 = {n};
const P: *i32 = N.ref;
fn read() -> *i32 = P;
pub fn main() -> i32 = read().*;
"#
                ),
            )
            .unwrap();
            build_path_fcu(
                &entry,
                &sysroot_dir(),
                &work.join("cache"),
                &exe,
                FcuBuildOptions::default(),
            )
            .expect("build global address");
            assert_eq!(
                Command::new(&exe).status().unwrap().code(),
                Some(n),
                "{kind}"
            );
        }
    }
}

#[test]
fn global_address_checks_type_and_resolves_associated_storage() {
    let work = fresh_temp_dir("associated_global_address");
    let exe = work.join("app");
    let entry = work.join("main.fl");
    let cache = work.join("cache");
    fs::write(
        &entry,
        r#"
const N: i32 = 42;
const P: *u32 = N.ref;
pub fn main() -> i32 = P.*.as(i32);
"#,
    )
    .unwrap();
    let report = luna::fcu_driver::check_path_fcu(&entry, &sysroot_dir(), &cache, 2).unwrap();
    assert!(report.error_count > 0, "{:?}", report.diagnostics);
    fs::write(
        &entry,
        r#"
struct Values {
    const N: i32 = 42;
    pub const ptr: *i32 = N.ref;
}
pub fn main() -> i32 = Values.ptr.*;
"#,
    )
    .unwrap();
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        &cache,
        &exe,
        FcuBuildOptions::default(),
    )
    .expect("build address of associated storage");
    assert_eq!(Command::new(&exe).status().unwrap().code(), Some(42));
}

#[test]
fn global_address_quote_uses_the_declared_storage() {
    let work = fresh_temp_dir("constant_quote");
    let exe = work.join("app");
    let entry = work.join("main.fl");
    fs::write(
        &entry,
        r#"
const N: i32 = 21;
const P: *i32 = N.ref;
fn get() -> i32 where quote p: lift *i32 = p.*;
fn relay() -> i32 where quote q: lift *i32 = get<q>();
pub fn main() -> i32 = get<P>() + relay<P>();
"#,
    )
    .unwrap();
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        &work.join("cache"),
        &exe,
        FcuBuildOptions::default(),
    )
    .expect("build global quote");
    assert_eq!(Command::new(&exe).status().unwrap().code(), Some(42));
}

#[test]
fn global_address_default_resolves_through_a_type_alias() {
    let work = fresh_temp_dir("alias_global_quote");
    let exe = work.join("app");
    let entry = work.join("main.fl");
    fs::write(
        &entry,
        r#"
struct Owner {
    const STORAGE: Owner = Owner { amount: 40 }
    pub const default: *Owner = STORAGE.ref;
    amount: i32,
}
typealias Provider = Owner;
struct Ticket where quote .p: lift *Owner = Provider.default { n: i32 }
impl Ticket<p> where quote p: lift *Owner {
    fn get(self) -> i32 = p.amount.* + self.n;
}
fn main() -> i32 {
    let x = Ticket { n: 2 }
    x.get()
}
"#,
    )
    .unwrap();
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        &work.join("cache"),
        &exe,
        FcuBuildOptions::default(),
    )
    .expect("resolve the associated constant after alias expansion");
    assert_eq!(Command::new(&exe).status().unwrap().code(), Some(42));
}

#[test]
fn global_address_checks_constant_writes_through_aliases() {
    let work = fresh_temp_dir("global_address_write");
    let entry = work.join("main.fl");
    let cache = work.join("cache");
    for (helper, write) in [
        ("", "P.* = 17;"),
        ("", "unsafe { P.* = 17; }"),
        ("fn set(p: *i32) { p.* = 17; }", "let f = set; f(P);"),
        ("", "let p = P; p.* = 17;"),
        ("fn set(p: *i32) { p.* = 17; }", "set(P);"),
        ("fn ptr() -> *i32 = P;", "ptr().* = 17;"),
        (
            "fn set() where quote p: lift *i32 { p.* = 17; }",
            "set<P>();",
        ),
        (
            "fn set() where quote p: lift *i32 { p.* = 17; }
             fn relay() where quote a: lift *i32, quote b: lift *i32 { set<b>(); }",
            "let x = 0; relay<x.ref, P>();",
        ),
    ] {
        let src = format!(
            "const N: i32 = 42; const P: *i32 = N.ref; {helper} pub fn main() -> i32 {{ {write} P.* }}"
        );
        fs::write(&entry, &src).unwrap();
        let report = luna::fcu_driver::check_path_fcu(&entry, &sysroot_dir(), &cache, 2).unwrap();
        assert!(
            report
                .diagnostics
                .join("\n")
                .contains("cannot mutate read-only constant storage"),
            "{src}: {:?}",
            report.diagnostics
        );
    }
    fs::write(
        &entry,
        "static var N: i32 = 42; const P: *i32 = N.ref; pub fn main() -> i32 { P.* = 17; P.* }",
    )
    .unwrap();
    let exe = work.join("app");
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        &cache,
        &exe,
        FcuBuildOptions::default(),
    )
    .expect("write static");
    assert_eq!(Command::new(&exe).status().unwrap().code(), Some(17));
}

#[test]
fn static_initializer_checks_type_and_propagates_vm_errors() {
    let work = fresh_temp_dir("static_init");
    let entry = work.join("main.fl");
    let cache = work.join("cache");
    for (source, expected) in [
        ("static X: i32 = true;", "[E2202]"),
        ("static A: i32 = 1; static X: i32 = A;", "[E2503]"),
    ] {
        fs::write(&entry, format!("{source} fn main() -> i32 {{ X }}")).unwrap();
        let report = luna::fcu_driver::check_path_fcu(&entry, &sysroot_dir(), &cache, 2).unwrap();
        assert!(
            report.diagnostics.join("\n").contains(expected),
            "{source}: {:?}",
            report.diagnostics
        );
    }
    fs::write(&entry, "static X: i32 = 42; fn main() -> i32 { X }").unwrap();
    let report = luna::fcu_driver::check_path_fcu(&entry, &sysroot_dir(), &cache, 2).unwrap();
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
}
