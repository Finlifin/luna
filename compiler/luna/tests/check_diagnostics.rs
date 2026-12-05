//! Integration tests for `luna check` resource/move verification (P0) and
//! source-rendered elaboration / program_verification diagnostics (P1).
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let path = self.0.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        path
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }

    fn run_sysroot(&self, args: &[&str]) -> Output {
        let library = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
        Command::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .args(args)
            .args(["--build-target", "x86_64", "linux", "64", "--sysroot"])
            .arg(library)
            .output()
            .unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn luna_check_sysroot_rejects_double_move_with_user_file_line_col_and_snippet() {
    let sandbox = Sandbox::new("luna-check-double-move");
    let source = "\
struct Token {
    flag: bool,
}

fn consume(t: Token) -> bool {
    t.flag
}

fn helper_double_move() -> bool {
    let tok = Token { flag: true };
    let first = consume(tok);
    let second = consume(tok);
    first and second
}
";
    sandbox.write("double_move.fl", source);

    let output = sandbox.run_sysroot(&["check", "double_move.fl"]);
    assert!(
        !output.status.success(),
        "expected luna check to reject double move; stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("[E710"),
        "expected move error code [E710x] in stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("double_move.fl:12:"),
        "expected user file:line:col pointing to line 12 in stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("(source (source ")
            && !stderr.contains("(owned-place ")
            && !stderr.contains("luna: error:"),
        "did not expect raw internal S-expression or duplicate wrapper in stderr:\n{stderr}"
    );
}

#[test]
fn luna_check_sysroot_rejects_use_after_move_and_uninitialized_read_in_helpers() {
    let sandbox = Sandbox::new("luna-check-helpers");
    let use_after_move = "\
struct Handle {
    flag: bool,
}

fn take_handle(h: Handle) -> bool {
    h.flag
}

fn non_main_helper() -> bool {
    let h = Handle { flag: true };
    let a = take_handle(h);
    let b = h.flag;
    a and b
}

fn main() -> bool {
    true
}
";
    sandbox.write("use_after_move.fl", use_after_move);
    let out = sandbox.run_sysroot(&["check", "use_after_move.fl"]);
    assert!(
        !out.status.success(),
        "expected luna check to reject use-after-move in non-main helper"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("[E710"), "{stderr}");
    assert!(stderr.contains("use_after_move.fl:12:"), "{stderr}");
    assert!(!stderr.contains("(owned-place "), "{stderr}");
    assert!(!stderr.contains("luna: error:"), "{stderr}");

    let moved_var_read = "\
struct Handle {
    flag: bool,
}

fn take_handle(h: Handle) -> bool {
    h.flag
}

fn read_moved_var() -> bool {
    var x = Handle { flag: true };
    let _ = take_handle(x);
    x.flag
}
";
    sandbox.write("moved_var.fl", moved_var_read);
    let out = sandbox.run_sysroot(&["check", "moved_var.fl"]);
    assert!(
        !out.status.success(),
        "expected luna check to reject read after move from var"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("[E710"), "{stderr}");
    assert!(stderr.contains("moved_var.fl:12:"), "{stderr}");
    assert!(!stderr.contains("luna: error:"), "{stderr}");

    let help_out = sandbox.run(&["check", "--help"]);
    assert!(help_out.status.success());
    let help = String::from_utf8_lossy(&help_out.stdout);
    assert!(
        help.contains("resource/move verification"),
        "expected check --help to describe resource/move verification:\n{help}"
    );
}

#[test]
fn luna_check_ordinary_fn_allows_unproven_arithmetic_overflow() {
    let sandbox = Sandbox::new("luna-check-ordinary-arith");
    let source = "\
typealias U = .u8'builtin;

fn add_ordinary(a: U, b: U) -> U {
    a + b
}
";
    sandbox.write("ordinary.fl", source);

    let output = sandbox.run(&["check", "ordinary.fl"]);
    assert!(
        output.status.success(),
        "expected luna check to allow arithmetic in ordinary safe fn:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn luna_check_unproven_machine_overflow_reports_file_line_col_and_snippet() {
    let sandbox = Sandbox::new("luna-check-overflow");
    let source = "\
typealias U = .u8'builtin;

verified fn add_unproven(a: U, b: U) -> U {
    a + b
}
";
    sandbox.write("overflow.fl", source);

    let output = sandbox.run(&["check", "overflow.fl"]);
    assert!(
        !output.status.success(),
        "expected luna check to reject unproven u8 overflow"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[E7001]"), "{stderr}");
    assert!(
        stderr.contains("overflow.fl:4:"),
        "expected overflow.fl:4:<col> in stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("a + b"),
        "expected source snippet `a + b` in stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("(source ") && !stderr.contains("luna: error:"),
        "did not expect raw byte-offset S-expression or duplicate wrapper in stderr:\n{stderr}"
    );
}

#[test]
fn luna_check_sysroot_unproven_machine_overflow_reports_user_file_line_col_and_snippet() {
    let sandbox = Sandbox::new("luna-check-sysroot-overflow");
    let source = "\
verified fn add_unproven(a: u8, b: u8) -> u8 {
    a + b
}
";
    sandbox.write("sys_overflow.fl", source);

    let output = sandbox.run_sysroot(&["check", "sys_overflow.fl"]);
    assert!(
        !output.status.success(),
        "expected luna check --sysroot to reject unproven u8 overflow"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[E7001]"), "{stderr}");
    assert!(
        stderr.contains("sys_overflow.fl:2:"),
        "expected sys_overflow.fl:2:<col> in stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("a + b"),
        "expected source snippet `a + b` in stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("(source ") && !stderr.contains("luna: error:"),
        "did not expect raw byte-offset S-expression or duplicate wrapper in stderr:\n{stderr}"
    );
}

#[test]
fn luna_check_standalone_without_protocols_and_valid_sysroot_helpers_succeed() {
    let sandbox = Sandbox::new("luna-check-valid");
    sandbox.write(
        "primitive_only.fl",
        "typealias B = .bool'builtin;\nfn id(x: B) -> B { x }\n",
    );
    let out = sandbox.run(&["check", "primitive_only.fl"]);
    assert!(
        out.status.success(),
        "standalone protocol-free check failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    sandbox.write(
        "valid_sysroot.fl",
        "\
use std.prelude.*;

struct Resource {
    value: u64,
}

fn read_borrowed(r: *Resource) -> u64 {
    r.value
}

fn apply_cb(cb: fn(u64) -> u64, v: u64) -> u64 {
    cb(v)
}

fn valid_use() -> u64 {
    let r = Resource { value: 9 };
    let v = read_borrowed(r.ref);
    v
}
",
    );
    let out = sandbox.run_sysroot(&["check", "valid_sysroot.fl"]);
    assert!(
        out.status.success(),
        "valid sysroot check failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn luna_check_elaboration_and_packages_check_render_file_line_col_and_snippet() {
    let sandbox = Sandbox::new("luna-check-elab-diag");
    sandbox.write(
        "bad_type.fl",
        "\
typealias B = .bool'builtin;
typealias U = .u8'builtin;

fn mismatch(x: U) -> B {
    x
}
",
    );
    let out = sandbox.run(&["check", "bad_type.fl"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("[E6001]"), "{stderr}");
    assert!(
        stderr.contains("bad_type.fl:5:"),
        "expected bad_type.fl:5:<col> in stderr:\n{stderr}"
    );
    assert!(!stderr.contains("luna: error:"), "{stderr}");

    sandbox.write(
        "pkg_overflow.fl",
        "\
typealias U = .u8'builtin;
verified fn f(x: U, y: U) -> U {
    x + y
}
",
    );
    let pkg_out = sandbox.run(&[
        "packages",
        "check",
        "--package",
        "1",
        "101",
        "app",
        "pkg_overflow.fl",
        "--primary",
        "1",
    ]);
    assert!(!pkg_out.status.success());
    let pkg_stderr = String::from_utf8_lossy(&pkg_out.stderr);
    assert!(pkg_stderr.contains("[E7001]"), "{pkg_stderr}");
    assert!(
        pkg_stderr.contains("pkg_overflow.fl:3:"),
        "expected pkg_overflow.fl:3:<col> in stderr:\n{pkg_stderr}"
    );
    assert!(pkg_stderr.contains("x + y"), "{pkg_stderr}");
    assert!(!pkg_stderr.contains("luna: error:"), "{pkg_stderr}");
}
