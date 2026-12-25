//! End-to-end comptime VM & metaprogramming soundness regression suite:
//! - Issue 0206: Nested `meta.runtime.invoke_fn` preserves Tier-1 sandbox state (blocking both
//!   Tier-2 host commands and item synthesis), and `invoke_fn` rejects `unsafe fn` targets.
//! - Issue 0216: `meta.ImplBuilder.new_trait` enforces `Copy`/`Drop`/`Linear` mutual exclusion
//!   and structural `Copy` fields, `Send`/`Sync` structural safety, `unsafe trait` gating, and
//!   required trait method/associated item completeness.
//! - Issue 0217: `meta.FunctionBuilder` / `ImplBuilder` rejects non-`unsafe` bodyless foreign-ABI
//!   declarations and enforces `DeclFlags::IS_UNSAFE` at call sites.

mod common;

use common::native_cache_dir as shared_cache_dir;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, FcuCheckReport, build_path_fcu, check_path_fcu};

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
            "luna_fcu_cvm_snd_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp case dir");
        Self { root }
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

fn check_source(tag: &str, source: &str) -> FcuCheckReport {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    check_path_fcu(&entry, &sysroot_dir(), shared_cache_dir(), 2).expect("check_path_fcu")
}

fn build_and_run(tag: &str, source: &str, opt: OptimizationLevel) -> Output {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let exe = case.root.join("prog");
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        &exe,
        FcuBuildOptions {
            opt_level: opt,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("[{tag} {opt:?}] build failed: {e}"));
    Command::new(&exe)
        .output()
        .unwrap_or_else(|e| panic!("[{tag} {opt:?}] run failed: {e}"))
}

#[test]
fn issue_0206_tier1_nested_invoke_preserves_sandbox_and_blocks_unsafe_fn() {
    // 1. Nested invoke_fn must NOT clear sandbox for Tier-2 host commands.
    let src_host = r#"
use meta.runtime.{HostCapability, HostInvocationPolicy, invoke_fn, invoke_host_command};

comptime fn noop(x: i32) -> i32 { x }

comptime fn sandboxed_attacker(x: i32) -> str {
    let policy = HostInvocationPolicy.deny_all().allow(HostCapability.process);
    let direct_blocked = invoke_host_command("echo", ["DIRECT"], policy, HostCapability.process) match {
        _! => false,
        error _ => true,
    };
    let _ = invoke_fn(noop, x, i32)! { _ => return "noop_err", };
    let after_nested_blocked = invoke_host_command("echo", ["TIER1_ESCAPED"], policy, HostCapability.process) match {
        _! => false,
        error _ => true,
    };
    if direct_blocked and after_nested_blocked { "STILL_BLOCKED" } else { "ESCAPED" }
}

const RESULT: str = invoke_fn(sandboxed_attacker, 1i32, str)! { _ => "INVOKE_ERR", };

pub fn main() -> i32 {
    if RESULT == "STILL_BLOCKED" { 42i32 } else { 1i32 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0206_host", src_host, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "issue_0206 host sandbox escape at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 2. Nested invoke_fn must NOT clear sandbox for item synthesis.
    let src_synth = r#"
use meta.{TypeAliasBuilder, Visibility};
use meta.runtime.invoke_fn;

comptime fn noop(x: i32) -> i32 { x }

comptime fn sandboxed_synth_escape(x: i32) -> i32 {
    let _ = invoke_fn(noop, x, i32)! { _ => return 1i32, };
    var ab = TypeAliasBuilder.new(.EscapedSynthWord);
    ab.set_visibility(Visibility.public);
    ab.set_target(u64);
    ab.publish() match {
        _! => 99i32,
        error _ => 42i32,
    }
}

const RES: i32 = invoke_fn(sandboxed_synth_escape, 7i32, i32)! { _ => 42i32, };
pub fn main() -> i32 { RES }
"#;
    let out_synth = build_and_run("issue_0206_synth", src_synth, OptimizationLevel::O0);
    assert_eq!(
        out_synth.status.code(),
        Some(42),
        "issue_0206 item synthesis must stay blocked inside Tier-1 sandbox"
    );

    // 3. Safe invoke_fn must reject `unsafe fn` targets.
    let src_unsafe = r#"
use meta.runtime.invoke_fn;

unsafe fn secret_unsafe(x: i32) -> i32 { x + 41i32 }

const VAL: i32 = invoke_fn(secret_unsafe, 1i32, i32) match {
    v! => v,
    error _ => 77i32,
};
pub fn main() -> i32 { VAL }
"#;
    let out_unsafe = build_and_run("issue_0206_unsafe", src_unsafe, OptimizationLevel::O0);
    assert_eq!(
        out_unsafe.status.code(),
        Some(77),
        "issue_0206 invoke_fn must reject unsafe fn targets"
    );
}

#[test]
fn issue_0216_meta_impl_builder_enforces_copy_drop_send_and_completeness() {
    // 1. Copy on struct with non-Copy `Vec<u64>` field must be rejected.
    let src_copy_vec = r#"
use meta.ImplBuilder;
use std.collections.Vec;

struct OwnVec {
    v: Vec<u64>,
}

comptime fn inject_copy() -> i32 {
    var ib = ImplBuilder.new_trait(OwnVec, Copy);
    let _ = ib.publish()! { _ => return 1i32, };
    0i32
}

const _INJECTED: i32 = inject_copy();

fn dup_via_copy(x: T) -> Tuple<T, T> where T, requires T :- Copy {
    (x, x)
}

pub fn main() -> i32 {
    let _ = _INJECTED;
    let ov = OwnVec { v: Vec<u64>.new() };
    let (_, _) = dup_via_copy(ov);
    0i32
}
"#;
    let rep_vec = check_source("issue_0216_copy_vec", src_copy_vec);
    assert!(
        rep_vec.error_count > 0,
        "ImplBuilder.new_trait(OwnVec, Copy) must be rejected when field is non-Copy Vec<u64>"
    );

    // 2. Copy on struct with Drop impl must be rejected.
    let src_copy_drop = r#"
use meta.ImplBuilder;

struct DropOnly { x: i32 }
impl Drop for DropOnly {
    fn drop(*self) {}
}

comptime fn inject_copy() -> i32 {
    var ib = ImplBuilder.new_trait(DropOnly, Copy);
    let _ = ib.publish()! { _ => return 1i32, };
    0i32
}

const _INJECTED: i32 = inject_copy();

fn dup_via_copy(x: T) -> Tuple<T, T> where T, requires T :- Copy {
    (x, x)
}

pub fn main() -> i32 {
    let _ = _INJECTED;
    let d = DropOnly { x: 1i32 };
    let (_, _) = dup_via_copy(d);
    0i32
}
"#;
    let rep_drop = check_source("issue_0216_copy_drop", src_copy_drop);
    assert!(
        rep_drop.error_count > 0,
        "ImplBuilder.new_trait(DropOnly, Copy) must be rejected when target implements Drop"
    );

    // 3. Send on struct containing `!Send` `Rc<i32>` must be rejected.
    let src_send_rc = r#"
use meta.ImplBuilder;
use std.mem.Rc;
use std.sync.Send;

struct BadSend { r: Rc<i32> }

comptime fn inject_send() -> i32 {
    var ib = ImplBuilder.new_trait(BadSend, Send);
    let _ = ib.publish()! { _ => return 1i32, };
    0i32
}

const _INJECTED: i32 = inject_send();

fn send_only(x: T) -> i32 where T, requires T :- Send { let _ = x; 42i32 }

pub fn main() -> i32 {
    let _ = _INJECTED;
    send_only(BadSend { r: Rc<i32>.new(7i32) })
}
"#;
    let rep_send = check_source("issue_0216_send_rc", src_send_rc);
    assert!(
        rep_send.error_count > 0,
        "ImplBuilder.new_trait(BadSend, Send) must be rejected when field is !Send Rc<i32>"
    );

    // 4. Incomplete trait impl missing required method `Speak.speak` must be rejected.
    let src_incomplete = r#"
use meta.ImplBuilder;

trait Speak {
    fn speak(*self) -> i32;
}

struct Mute { x: i32 }

comptime fn inject_incomplete() -> i32 {
    var ib = ImplBuilder.new_trait(Mute, Speak);
    let _ = ib.publish()! { _ => return 1i32, };
    0i32
}

const _INJECTED: i32 = inject_incomplete();

fn call_speak(x: *T) -> i32 where T, requires T :- Speak {
    x.speak()
}

pub fn main() -> i32 {
    let _ = _INJECTED;
    let m = Mute { x: 1i32 };
    call_speak(m.ref)
}
"#;
    let rep_inc = check_source("issue_0216_incomplete", src_incomplete);
    assert!(
        rep_inc.error_count > 0,
        "ImplBuilder.new_trait(Mute, Speak) missing required method `speak` must be rejected"
    );

    // 5. Positive control: Copy on plain all-Copy struct without Drop succeeds!
    let src_copy_ok = r#"
use meta.ImplBuilder;

struct PlainPod { a: i32, b: u64 }

comptime fn inject_copy() -> i32 {
    var ib = ImplBuilder.new_trait(PlainPod, Copy);
    let _ = ib.publish()! { _ => return 1i32, };
    0i32
}

const _INJECTED: i32 = inject_copy();

fn dup_via_copy(x: T) -> Tuple<T, T> where T, requires T :- Copy {
    (x, x)
}

pub fn main() -> i32 {
    if _INJECTED != 0i32 { return 1i32; }
    let p = PlainPod { a: 21i32, b: 1u64 };
    let (x, y) = dup_via_copy(p);
    x.a + y.a
}
"#;
    let out_ok = build_and_run("issue_0216_copy_ok", src_copy_ok, OptimizationLevel::O0);
    assert_eq!(
        out_ok.status.code(),
        Some(42),
        "valid PlainPod Copy synthesis must succeed"
    );

    // 6. Enum with non-Copy `Drop` variant payload must be rejected for Copy (verifies hdr.variants prewarm).
    let src_enum_drop = r#"
use meta.ImplBuilder;

struct DropPayload { x: i32 }
impl Drop for DropPayload {
    fn drop(*self) {}
}

enum BadEnum {
    a(DropPayload),
    b(i32),
}

comptime fn inject_copy() -> i32 {
    var ib = ImplBuilder.new_trait(BadEnum, Copy);
    let _ = ib.publish()! { _ => return 1i32, };
    0i32
}

const _INJECTED: i32 = inject_copy();

fn dup_via_copy(x: T) -> Tuple<T, T> where T, requires T :- Copy {
    (x, x)
}

pub fn main() -> i32 {
    let _ = _INJECTED;
    let e = BadEnum.b(1i32);
    let (_, _) = dup_via_copy(e);
    0i32
}
"#;
    let rep_enum = check_source("issue_0216_enum_drop", src_enum_drop);
    assert!(
        rep_enum.error_count > 0,
        "ImplBuilder.new_trait(BadEnum, Copy) must be rejected when a variant holds a Drop payload"
    );

    // 7. Synthesizing `Clone` on a `Linear` type must be rejected (Clone vs Linear mutual exclusion).
    let src_clone_linear = r#"
use meta.{FunctionBuilder, ImplBuilder, ParamSpec, Visibility};

struct LinTok { id: i32 }
impl Linear for LinTok {}

comptime fn inject_clone() -> i32 {
    var ib = ImplBuilder.new_trait(LinTok, Clone);
    var fb = FunctionBuilder.new(.clone, LinTok);
    fb.set_visibility(Visibility.public);
    fb.add_param(ParamSpec.new(meta.str_to_symbol("self"), *LinTok));
    fb.set_body_source("LinTok { id: self.id.* }");
    ib.add_method(fb);
    let _ = ib.publish()! { _ => return 1i32, };
    0i32
}

const _INJECTED: i32 = inject_clone();

fn clone_it(x: *T) -> T where T, requires T :- Clone {
    x.clone()
}

pub fn main() -> i32 {
    let _ = _INJECTED;
    let t = LinTok { id: 1i32 };
    let t2 = clone_it(t.ref);
    let LinTok { id: a } = t;
    let LinTok { id: b } = t2;
    a + b
}
"#;
    let rep_cl = check_source("issue_0216_clone_linear", src_clone_linear);
    assert!(
        rep_cl.error_count > 0,
        "ImplBuilder.new_trait(LinTok, Clone) must be rejected on a Linear type"
    );
}

#[test]
fn issue_0217_meta_function_builder_rejects_safe_bodyless_extern_c() {
    let src_safe_extern = r#"
use meta.{StructBuilder, ImplBuilder, FunctionBuilder, ParamSpec, Visibility};

comptime fn make_gate() -> Type {
    var sb = StructBuilder.new(.name = .Gate);
    sb.add_field(.dummy, i32);
    let GateTy = sb.TryBuild()! { _ => i32 };

    var ib = ImplBuilder.new_inherent(GateTy);
    var fb = FunctionBuilder.new(.forged_exit, void);
    fb.set_visibility(Visibility.public);
    fb.set_abi(.C);
    fb.set_link_name("exit");
    fb.add_param(ParamSpec.new(.code, i32));
    ib.add_method(fb);
    let _ = ib.publish()! { _ => return GateTy, };
    GateTy
}

typealias Gate = make_gate();

pub fn main() -> i32 {
    Gate.forged_exit(42i32);
    0i32
}
"#;
    let rep = check_source("issue_0217_safe_extern", src_safe_extern);
    assert!(
        rep.error_count > 0,
        "safe bodyless extern C method synthesized via FunctionBuilder must be rejected"
    );

    let src_safe_extern_lower_c = src_safe_extern.replace("fb.set_abi(.C);", "fb.set_abi(.c);");
    let rep_c = check_source("issue_0217_safe_extern_c", &src_safe_extern_lower_c);
    assert!(
        rep_c.error_count > 0,
        "safe bodyless extern .c method synthesized via FunctionBuilder must be rejected"
    );

    // Calling a synthesized `unsafe` + `pure_comptime_fn` bodyless extern C method without `unsafe`
    // must still fail `luna check` (verifies `PureFunction` does not drop `UnsafeFunction`).
    let src_pure_unsafe_extern = r#"
use meta.{FunctionBuilder, FunctionStage, ImplBuilder, ParamSpec, StructBuilder, Visibility};

comptime fn make_gate() -> Type {
    var sb = StructBuilder.new(.name = .PureGate);
    sb.add_field(.dummy, i32);
    let GateTy = sb.TryBuild()! { _ => i32 };

    var ib = ImplBuilder.new_inherent(GateTy);
    var fb = FunctionBuilder.new(.forged_exit, void);
    fb.set_visibility(Visibility.public);
    fb.set_stage(FunctionStage.pure_comptime_fn);
    fb.set_unsafe(true);
    fb.set_abi(.c);
    fb.set_link_name("exit");
    fb.add_param(ParamSpec.new(.code, i32));
    ib.add_method(fb);
    let _ = ib.publish()! { _ => return GateTy, };
    GateTy
}

typealias PureGate = make_gate();

pub fn main() -> i32 {
    PureGate.forged_exit(42i32);
    0i32
}
"#;
    let rep_pu = check_source("issue_0217_pure_unsafe_extern", src_pure_unsafe_extern);
    assert!(
        rep_pu.error_count > 0,
        "unsafe + pure bodyless extern C method must retain UnsafeFunction and require unsafe at call site"
    );
}
