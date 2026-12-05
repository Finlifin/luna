//! End-to-end tests for primitive `.as(Target)` conversions and `builtin`/`meta`
//! numeric `From`/`Into`/`TryFrom`/`TryInto` conversions.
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

    fn run_sysroot(&self, args: &[&str]) -> Output {
        let library = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
        Command::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .env("NO_COLOR", "1")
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
fn primitive_as_and_from_conversions_check_and_run_natively() {
    let sandbox = Sandbox::new("prim-conv-ok");
    sandbox.write(
        "main.fl",
        r#"
use std.prelude.*;

pure comptime fn comptime_checks() -> bool {
    let a: usize = 42u32.as(usize);
    let b: isize = (-5i16).as(isize);
    let c: u32 = 'A'.as(u32);
    let d: char = 65u8.as(char);
    let e: usize = true.as(usize);
    let f32_val: f32 = 1.5;
    let f: f64 = f32_val.as(f64);
    let g: f64 = 123u32.as(f64);
    let h: usize = (7).as(usize);
    a == 42usize
        and b == -5isize
        and c == 65u32
        and d == 'A'
        and e == 1usize
        and f == 1.5
        and g == 123.0
        and h == 7usize
}

const COMPTIME_OK: bool = comptime_checks();

fn main() -> i32 {
    if not COMPTIME_OK {
        return 1i32;
    }
    let u: u32 = 42u32;
    let us: usize = u.as(usize);
    if us != 42usize {
        return 2i32;
    }
    let us_from: usize = usize.as(From<u32>).from(u);
    if us_from != 42usize {
        return 3i32;
    }
    let ch: char = 65u8.as(char);
    if ch.as(usize) != 65usize {
        return 4i32;
    }
    let fl: bool = true;
    if fl.as(u32) != 1u32 {
        return 5i32;
    }
    let f32_rt: f32 = 2.5;
    let wide_f: f64 = f32_rt.as(f64);
    if wide_f != 2.5 {
        return 6i32;
    }
    let int_f: f64 = 100i32.as(f64);
    if int_f != 100.0 {
        return 7i32;
    }
    0i32
}
"#,
    );
    let output = sandbox.run_sysroot(&["build", "main.fl", "-o", "app"]);
    assert!(
        output.status.success(),
        "expected primitive conversion build to succeed, stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let run = Command::new(sandbox.0.join("app")).output().unwrap();
    assert!(
        run.status.success(),
        "expected compiled binary to exit 0, got {:?}",
        run.status.code()
    );
}

#[test]
fn primitive_as_rejects_narrowing_with_try_into_help() {
    let sandbox = Sandbox::new("prim-conv-narrow");
    sandbox.write(
        "main.fl",
        r#"
use std.prelude.*;

fn bad(x: u64) -> u32 {
    x.as(u32)
}
"#,
    );
    let output = sandbox.run_sysroot(&["check", "main.fl"]);
    assert!(
        !output.status.success(),
        "narrowing u64.as(u32) must be rejected"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("try_into") || stderr.contains("try_from"),
        "expected helpful narrowing diagnostic suggesting try_into/try_from, got:\n{stderr}"
    );
}
