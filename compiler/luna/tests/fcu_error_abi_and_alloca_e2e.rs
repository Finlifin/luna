//! End-to-end verification of:
//! 1. Entry-block `alloca` hoisting in `llvm_capi_builder` (zero non-entry allocas;
//!    50,000,000-iteration `while` loop matching enums and `!Err` runs in constant stack space
//!    at both `-O0` and `-O2` without stack overflow).
//! 2. Closed error-row compact local tag ABI (`{ i8, [1 x i64] }` for `!ErrA u64` and
//!    `![ErrA..ErrD] u64`, `{ i8, [1 x i32] }` for `!ErrA u32`, `{ i8, [1 x i8] }` for `!ErrA u8`),
//!    plus `fn main() -> !Err` exit-code wrapper compatibility.

mod common;

use common::{TempDir, shared_cache_dir};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, emit_artifact_path_fcu};
use luna::host::fcu_codegen::SingleModuleArtifact;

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

const LOOP_AND_CLOSED_ERROR_SRC: &str = r#"
enum ErrA { A }
enum ErrB { B }
enum ErrC { C }
enum ErrD { D }

enum Val {
    num(u64),
    empty,
}

fn step_single(i: u64) -> !ErrA u64 {
    if (i % 8u64) == 0u64 {
        return error ErrA.A;
    }
    i + 1u64
}

fn step_multi(i: u64) -> ![ErrA, ErrB, ErrC, ErrD] u64 {
    let r = i % 16u64;
    if r == 0u64 { return error ErrA.A; }
    if r == 1u64 { return error ErrB.B; }
    if r == 2u64 { return error ErrC.C; }
    if r == 3u64 { return error ErrD.D; }
    i + 2u64
}

fn step_widen(i: u64) -> ![ErrA, ErrB, ErrC, ErrD] u64 {
    let x = step_single(i)!;
    x + 1u64
}

fn step_u32(i: u32) -> !ErrA u32 {
    if i == 0u32 { return error ErrA.A; }
    i + 1u32
}

fn step_u8(i: u8) -> !ErrA u8 {
    if i == 0u8 { return error ErrA.A; }
    i
}

fn make_val(i: u64) -> Val {
    if (i % 4u64) == 0u64 { Val.empty } else { Val.num(i) }
}

fn run_loop(n: u64) -> u64 {
    var i: u64 = 0u64;
    var acc: u64 = 0u64;
    while i < n {
        let v1 = step_single(i)! { ErrA.A => 1u64 };
        let v2 = step_multi(i)! {
            ErrA.A => 1u64,
            ErrB.B => 2u64,
            ErrC.C => 3u64,
            ErrD.D => 4u64,
        };
        let v3 = step_widen(i) match {
            ok! => ok,
            error _ => 5u64,
        };
        let v4 = make_val(i) match {
            Val.num(k) => k,
            Val.empty => 0u64,
        };
        acc = acc +% v1 +% v2 +% v3 +% v4;
        i = i + 1u64;
    }
    acc
}

fn main() -> i32 {
    let a = step_u32(41u32)! { ErrA.A => 0u32 };
    let b = step_u8(7u8)! { ErrA.A => 0u8 };
    let total = run_loop(50000000u64);
    if a == 42u32 and b == 7u8 and total != 0u64 { 0i32 } else { 1i32 }
}
"#;

#[test]
fn closed_error_row_compact_tag_and_entry_hoisted_allocas_in_llvm_ir() {
    let dir = temp_case_dir("ir_check");
    let src = dir.join("main.fl");
    fs::write(&src, LOOP_AND_CLOSED_ERROR_SRC).expect("write source");

    let opts = FcuBuildOptions {
        opt_level: OptimizationLevel::O0,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    let ir_bytes = emit_artifact_path_fcu(
        &src,
        &sysroot_dir(),
        shared_cache_dir(),
        opts,
        SingleModuleArtifact::LlvmIr,
    )
    .expect("emit LLVM IR");
    let ir = String::from_utf8(ir_bytes).expect("utf8 IR");

    let has_abi = |ty: &str, leaf: &str| {
        ir.lines().any(|line| {
            let Some((_, tail)) = line.split_once(&format!("{ty} @")) else {
                return false;
            };
            let Some((symbol, _)) = tail.split_once('(') else {
                return false;
            };
            fcu_iir::fl3::decode(symbol)
                .is_ok_and(|d| d.role == "fn" && d.name.rsplit('.').next() == Some(leaf))
        })
    };
    // 1. Verify compact closed error-row return types (`i8` tag + alignment-matched payload).
    assert!(
        has_abi("{ i8, [1 x i64] }", "step_single"),
        "expected `!ErrA u64` to lower to `{{ i8, [1 x i64] }}`:\n{ir}"
    );
    assert!(
        has_abi("{ i8, [1 x i32] }", "step_u32"),
        "expected `!ErrA u32` to lower to `{{ i8, [1 x i32] }}`:\n{ir}"
    );
    assert!(
        has_abi("{ i8, [1 x i8] }", "step_u8"),
        "expected `!ErrA u8` to lower to `{{ i8, [1 x i8] }}`:\n{ir}"
    );

    // 2. Verify ZERO `alloca` instructions appear outside function entry blocks.
    let mut in_fn = false;
    let mut in_entry = false;
    let mut bad_allocas = Vec::new();
    for line in ir.lines() {
        if line.starts_with("define ") {
            in_fn = true;
            in_entry = true;
        } else if line.starts_with('}') {
            in_fn = false;
            in_entry = false;
        } else if in_fn && !line.starts_with(' ') && line.ends_with(':') {
            if !line.starts_with("entry:") {
                in_entry = false;
            }
        } else if in_fn && !in_entry && line.contains(" = alloca ") {
            bad_allocas.push(line.to_string());
        }
    }
    assert!(
        bad_allocas.is_empty(),
        "found non-entry-block allocas (will stack-overflow in loops): {bad_allocas:#?}"
    );
}

#[test]
fn fifty_million_loop_enum_and_error_match_no_stack_overflow() {
    let dir = temp_case_dir("loop_50m");
    let src = dir.join("main.fl");
    let bin_o0 = dir.join("loop_o0");
    let bin_o2 = dir.join("loop_o2");
    fs::write(&src, LOOP_AND_CLOSED_ERROR_SRC).expect("write source");

    for (opt_level, bin) in [
        (OptimizationLevel::O0, &bin_o0),
        (OptimizationLevel::O2, &bin_o2),
    ] {
        let opts = FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        };
        build_path_fcu(&src, &sysroot_dir(), shared_cache_dir(), bin, opts)
            .expect("build 50M loop binary");
        let out = Command::new(bin).output().expect("run 50M loop binary");
        assert!(
            out.status.success(),
            "50M loop binary failed at {opt_level:?} (status={:?})",
            out.status
        );
    }
}

#[test]
fn main_returning_compact_error_result_sets_exit_code() {
    let dir = temp_case_dir("main_err_ret");
    let ok_src = dir.join("ok.fl");
    let err_src = dir.join("err.fl");
    let ok_bin = dir.join("ok_bin");
    let err_bin = dir.join("err_bin");

    fs::write(
        &ok_src,
        "enum MyErr { Boom }\nfn main() -> !MyErr u32 { 7u32 }\n",
    )
    .expect("write ok_src");
    fs::write(
        &err_src,
        "enum MyErr { Boom }\nfn main() -> !MyErr u32 { error MyErr.Boom }\n",
    )
    .expect("write err_src");

    let opts = FcuBuildOptions {
        opt_level: OptimizationLevel::O0,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    build_path_fcu(
        &ok_src,
        &sysroot_dir(),
        shared_cache_dir(),
        &ok_bin,
        opts.clone(),
    )
    .expect("build ok main");
    build_path_fcu(&err_src, &sysroot_dir(), shared_cache_dir(), &err_bin, opts)
        .expect("build err main");

    let ok_out = Command::new(&ok_bin).output().expect("run ok main");
    assert_eq!(ok_out.status.code(), Some(0));

    let err_out = Command::new(&err_bin).output().expect("run err main");
    assert_eq!(err_out.status.code(), Some(1));
}

#[test]
fn generic_error_handlers_use_the_complete_instance_after_widening() {
    let dir = temp_case_dir("generic_labels");
    let src = dir.join("main.fl");
    let source = r#"enum RouteErr
where T: Type
{
    Rejected,
}
enum OtherErr { Empty }
typealias Checked = pure fn(u8) -> u8;
typealias Unchecked = unsafe fn(u8) -> u8;

fn make(flag: bool) -> ![RouteErr<Checked>, RouteErr<Unchecked>] i32 {
    if flag { return error RouteErr<Checked>.Rejected; }
    error RouteErr<Unchecked>.Rejected
}

fn widen(flag: bool) -> ![RouteErr<Unchecked>, OtherErr, RouteErr<Checked>] i32 {
    make(flag)
}

fn classify(flag: bool) -> i32 {
    widen(flag)! {
        RouteErr<Unchecked>.Rejected => 2i32,
        RouteErr<Checked>.Rejected => 1i32,
        OtherErr.Empty => 3i32,
    }
}

fn main() -> i32 {
    classify(true) * 10i32 + classify(false)
}
"#;
    let payload = r#"enum RouteErr
where T: Type
{
    Rejected(T),
}
typealias Big = u32;
typealias Byte = u8;

fn make(flag: bool) -> ![RouteErr<Byte>, RouteErr<Big>] i32 {
    if flag { return error RouteErr<Byte>.Rejected(1u8); }
    error RouteErr<Big>.Rejected(2u32)
}
fn classify(flag: bool) -> i32 {
    make(flag)! {
        RouteErr<Big>.Rejected(x) => x.as(i32),
        RouteErr<Byte>.Rejected(x) => x.as(i32),
    }
}

fn main() -> i32 {
    classify(true) * 10i32 + classify(false)
}
"#;
    let deep = source
        .replace("pure fn(u8) -> u8", &format!("{}u8", "*".repeat(32)))
        .replace("unsafe fn(u8) -> u8", &format!("{}u32", "*".repeat(32)));
    let second = source.replace(
        "RouteErr<Checked>.Rejected => 1i32,\n        OtherErr.Empty => 3i32,",
        "_ => 1i32,",
    );
    for program in [source, &deep, &second, payload] {
        fs::write(&src, program).unwrap();
        for opt_level in [OptimizationLevel::O0, OptimizationLevel::O2] {
            let bin = dir.join("generic");
            build_path_fcu(
                &src,
                &sysroot_dir(),
                shared_cache_dir(),
                &bin,
                FcuBuildOptions {
                    opt_level,
                    lto_mode: LtoMode::None,
                    jobs: 2,
                    verify_modules: true,
                    ..FcuBuildOptions::default()
                },
            )
            .unwrap();
            let out = Command::new(&bin).output().unwrap();
            assert_eq!(out.status.code(), Some(12), "{opt_level:?}: {program}");
        }
    }
}

#[test]
fn error_coverage_rejects_missing_foreign_and_ambiguous_instances() {
    let dir = temp_case_dir("generic_labels_rejected");
    let src = dir.join("main.fl");
    let source = r#"enum RouteErr
where T: Type
{
    Rejected,
}

fn make(flag: bool) -> ![RouteErr<u8>, RouteErr<u32>] i32 {
    if flag { return error RouteErr<u8>.Rejected; }
    error RouteErr<u32>.Rejected
}

fn classify(flag: bool) -> i32 {
    make(flag)! {
        RouteErr.Rejected => 1i32,
        _ => 2i32,
    }
}
fn main() -> i32 {
    classify(true) * 10i32 + classify(false)
}
"#;
    let duplicate = source
        .replace("RouteErr.Rejected", "RouteErr<u8>.Rejected")
        .replace("_ =>", "RouteErr<u8>.Rejected =>");
    let foreign = source.replace("RouteErr.Rejected", "RouteErr<u64>.Rejected");
    for (program, code, expected) in [
        (source, "E2243", "ambiguous"),
        (&foreign, "E2243", "RouteErr<u64>"),
        (&duplicate, "E2244", "RouteErr<u32>.Rejected"),
    ] {
        fs::write(&src, program).unwrap();
        let report =
            luna::fcu_driver::check_path_fcu(&src, &sysroot_dir(), shared_cache_dir(), 2).unwrap();
        let message = report.diagnostics.join("\n");
        assert!(
            message.contains(code) && message.contains(expected),
            "{message}"
        );
    }
}

#[test]
fn struct_error_patterns_select_a_nominal_member_of_a_mixed_row() {
    let dir = temp_case_dir("struct_error_patterns");
    let src = dir.join("main.fl");
    let source = r#"struct RejectErr {}
struct OtherErr {}
struct ForeignErr {}
fn make(flag: bool) -> ![OtherErr, RejectErr] void {
    if flag { return error RejectErr {}; }
    error OtherErr {}
}
fn main() -> i32 {
    make(true) match {
        error RejectErr {} => 1i32,
        _ => 0i32,
    }
}
"#;
    for (name, valid) in [
        ("RejectErr", true),
        ("OtherErr", true),
        ("ForeignErr", false),
    ] {
        fs::write(
            &src,
            source.replace("error RejectErr {} =>", &format!("error {name} {{}} =>")),
        )
        .unwrap();
        let report =
            luna::fcu_driver::check_path_fcu(&src, &sysroot_dir(), shared_cache_dir(), 2).unwrap();
        if valid {
            assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
        } else {
            assert!(
                report.diagnostics.join("\n").contains("E2243"),
                "{:?}",
                report.diagnostics
            );
        }
    }
}

#[test]
fn indirect_error_returns_do_not_load_the_whole_union() {
    let dir = temp_case_dir("indirect_error");
    let src = dir.join("main.fl");
    fs::write(
        &src,
        r#"
enum SampleErr { Missing }
^attrs.layout.align(64)
struct Packet { serial: u64, data: u64, }

^attrs.compilation.inline_never
fn receive(n: u64) -> !SampleErr ?Packet {
    if n == 1u64 { return error SampleErr.Missing; }
    if n == 2u64 { return null; }
    return Packet { serial: n, data: 7u64 };
}

fn inspect(n: u64) -> u64 {
    let packet? = receive(n)! { SampleErr.Missing => return 1u64 } else { return 2u64; }
    packet.serial + packet.data
}

fn main() -> i32 {
    if inspect(1u64) == 1u64 and inspect(2u64) == 2u64 and inspect(3u64) == 10u64 {
        0i32
    } else {
        1i32
    }
}
"#,
    )
    .unwrap();

    for opt_level in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let opts = FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        };
        let ir = emit_artifact_path_fcu(
            &src,
            &sysroot_dir(),
            shared_cache_dir(),
            opts.clone(),
            SingleModuleArtifact::LlvmIr,
        )
        .expect("emit LLVM IR");
        let ir = String::from_utf8(ir).unwrap();
        let receive = ir
            .split("define ")
            .skip(1)
            .find(|f| f.lines().next().unwrap().contains("receive"))
            .and_then(|f| f.split_once("\n}"))
            .expect("receive body")
            .0;
        assert!(
            receive.lines().next().unwrap().contains("sret("),
            "{receive}"
        );
        assert!(
            !receive.contains("load { i8, { [") && !receive.contains("insertvalue { i8, { ["),
            "{receive}"
        );
        let bin = dir.join(format!("receive_{opt_level:?}"));
        build_path_fcu(&src, &sysroot_dir(), shared_cache_dir(), &bin, opts)
            .expect("build indirect returns");
        let out = Command::new(bin).output().unwrap();
        assert!(out.status.success(), "{opt_level:?}: {out:?}");
    }
}

#[test]
fn spec_precondition_cleanup_survives_cached_upstream_replay() {
    use fcu::MappedFlimg;
    use luna::fcu_driver::check_path_fcu;

    let dir = temp_case_dir("cached_cleanup");
    let cache = dir.join("cache");
    let app = dir.join("app");
    let upstream = dir.join("upstream");
    fs::create_dir_all(&app).unwrap();
    fs::create_dir_all(&upstream).unwrap();
    fs::write(
        upstream.join("package.fl"),
        r#"pub const PACKAGE = {
    name: "upstream", namespace: "example", version: "0.1.0",
    entry: "main.fl",
}
"#,
    )
    .unwrap();
    fs::write(
        app.join("package.fl"),
        r#"pub const PACKAGE = {
    name: "app", namespace: "example", version: "0.1.0",
    entry: "main.fl",
    dependencies: { upstream: { path: "../upstream" } },
}
"#,
    )
    .unwrap();
    // A premature drop during a successful step changes the return value.
    // A missing or repeated drop on either return path changes the counter.
    fs::write(
        upstream.join("main.fl"),
        r#"use builtin.Drop;

struct Ticket { count: *u32 }

impl Drop for Ticket {
    fn drop(*self) { self.count.*.* += 1u32; }
}

pub enum StepErr { Empty, }

fn step(input: *u32) -> !StepErr u32 {
    return error StepErr.Empty while input.* == 0u32;
    input.*
}

pub fn observe(n: *u32, input: *u32) -> !StepErr u32
where requires separated(n, input)
{
    let ticket = Ticket { count: n }
    var total = 0u32;
    for i in 0usize..3usize {
        let item = step(input)!;
        total += item;
    }
    total + n.*
}
"#,
    )
    .unwrap();
    fs::write(
        app.join("main.fl"),
        r#"use upstream.observe;

pub fn main() -> i32 {
    var count = 0u32;
    let src = 7u32;
    let total = observe(count.ref, src.ref)! { _ => return 10i32, }
    return 11i32 while total != 21u32;
    return 12i32 while count != 1u32;
    let zero = 0u32;
    let _ = observe(count.ref, zero.ref)! { _ => return if count == 2u32 { 0i32 } else { 13i32 }, }
    14i32
}
"#,
    )
    .unwrap();

    let run = |name: &str| {
        let bin = dir.join(name);
        let options = FcuBuildOptions {
            jobs: 2,
            ..FcuBuildOptions::default()
        };
        build_path_fcu(&app, &sysroot_dir(), &cache, &bin, options).unwrap();
        let status = Command::new(bin).status().unwrap();
        assert!(status.success(), "{name} cleanup failed: {status}");
    };
    let check = || check_path_fcu(&app, &sysroot_dir(), &cache, 2).unwrap();
    let cold = check();
    // Dependency images are published in topological order.
    let path = cold.written_flimg_paths.last().expect("upstream image");
    assert!(
        check()
            .mounted_flimg_packages
            .iter()
            .any(|p| p == "upstream")
    );
    run("warm");

    // FCU_FLJ8 predates elaboration of erased preconditions. FCU_FLK3
    // lacks typed requirement nodes. FCU_FLK4 predates path-specific
    // allocation depth. FCU_FLK5 lacks explicit empty reachability.
    // FCU_FLK6 omitted same-formal separation requirements. FCU_FLK7
    // did not record trait effect argument slots. Replace
    // only the lookup path, preserving the original content-addressed hard link.
    for (label, legacy_abi) in [
        ("recovered_flj8", 0x4643_555F_464C_4A38),
        ("recovered_flk3", 0x4643_555F_464C_4B33),
        ("recovered_flk4", 0x4643_555F_464C_4B34),
        ("recovered_flk5", 0x4643_555F_464C_4B35),
        ("recovered_flk6", 0x4643_555F_464C_4B36),
        ("recovered_flk7", 0x4643_555F_464C_4B37),
    ] {
        let mut header = *MappedFlimg::open_standalone(path).unwrap().header();
        header.compiler_abi_hash = legacy_abi;
        header.header_checksum = header.compute_header_checksum();
        let page = header.to_page_bytes();
        let mut bytes = fs::read(path).unwrap();
        bytes[..page.len()].copy_from_slice(&page);
        let legacy = dir.join("legacy.flimg");
        fs::write(&legacy, bytes).unwrap();
        MappedFlimg::open_standalone(&legacy)
            .unwrap()
            .verify_all_chunks()
            .unwrap();
        fs::rename(legacy, path).unwrap();

        let recovered = check();
        assert!(
            recovered
                .compiled_source_packages
                .iter()
                .any(|p| p == "upstream")
        );
        assert!(recovered.written_flimg_paths.contains(path));
        assert!(
            check()
                .mounted_flimg_packages
                .iter()
                .any(|p| p == "upstream")
        );
        run(label);
    }
}

#[test]
fn projected_spec_requirements_survive_cached_upstream_replay() {
    use luna::fcu_driver::check_path_fcu;

    let dir = temp_case_dir("projected_requirements");
    let cache = dir.join("cache");
    let app = dir.join("app");
    let upstream = dir.join("upstream");
    for (name, path, deps) in [
        ("upstream", &upstream, ""),
        (
            "app",
            &app,
            r#"dependencies: { upstream: { path: "../upstream" } },"#,
        ),
    ] {
        fs::create_dir_all(path).unwrap();
        fs::write(
            path.join("package.fl"),
            format!(
                r#"pub const PACKAGE = {{
    name: "{name}", namespace: "example", version: "0.1.0",
    entry: "main.fl",
    {deps}
}}
"#
            ),
        )
        .unwrap();
    }
    fs::write(
        upstream.join("main.fl"),
        r#"use std.prelude.*;
pub struct Pair { pub left: Vec<u32>, pub right: Vec<u32> }
pub struct Slots { pub first: *u32, pub second: *u32 }
pub fn distinct(slots: *Slots)
where requires separated(slots.first.*'reach, slots.second.*'reach)
{}
pub fn consume(dst: *Pair, src: Slice<u32>) -> u32
where
    requires separated(src, dst.left.buffer()),
    outcomes modify(dst) and kill(dst.left.buffer()) and read(src) and io_effect(),
{
    dst.left.reserve(1usize);
    src[0usize].*
}
"#,
    )
    .unwrap();
    let check = |field| {
        fs::write(
            app.join("main.fl"),
            format!(
                r#"use std.prelude.*;
use upstream.{{Pair, consume}}
pub fn forward(dst: *Pair, src: Slice<u32>) -> u32
where
    requires separated(src, dst.{field}.buffer()),
    outcomes modify(dst) and kill(dst.left.buffer()) and read(src) and io_effect(),
{{
    consume(dst, src)
}}
"#
            ),
        )
        .unwrap();
        check_path_fcu(&app, &sysroot_dir(), &cache, 2).unwrap()
    };
    let cold = check("left");
    assert_eq!(cold.error_count, 0, "{:?}", cold.diagnostics);
    for second in ["b", "a"] {
        fs::write(
            app.join("main.fl"),
            format!(
                r#"use upstream.{{Slots, distinct}}
fn inspect() {{
    var a = 0u32;
    var b = 1u32;
    var slots = Slots {{ first: a.ref, second: {second}.ref }}
    distinct(slots.ref);
}}
"#
            ),
        )
        .unwrap();
        let report = check_path_fcu(&app, &sysroot_dir(), &cache, 2).unwrap();
        assert!(
            report
                .mounted_flimg_packages
                .iter()
                .any(|name| name == "upstream")
        );
        if second == "a" {
            assert!(
                report.diagnostics.join("\n").contains("E7307"),
                "{:?}",
                report.diagnostics
            );
        } else {
            assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
        }
    }
    for field in ["right", "left"] {
        let report = check(field);
        assert!(
            report
                .mounted_flimg_packages
                .iter()
                .any(|name| name == "upstream")
        );
        if field == "right" {
            assert!(
                report.error_count > 0 && report.diagnostics.join("\n").contains("E7307"),
                "{:?}",
                report.diagnostics
            );
        } else {
            assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
        }
    }
}
