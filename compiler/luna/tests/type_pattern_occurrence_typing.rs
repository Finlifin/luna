//! End-to-end tests for occurrence typing on structured, variadic, nested,
//! binder-bearing, wildcard, and fallthrough-negated type patterns.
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
fn inline_type_pattern_proves_variadic_tuple_and_bound_array_equality() {
    let sandbox = Sandbox::new("occ-tuple-array");
    sandbox.write(
        "main.fl",
        r#"
use std.prelude.*;

fn sum_u32_pair(pair: Tuple<u32, u32>) -> u32 {
    let (left, right) = pair;
    if left == 0u32 { right } else { left }
}

fn first_u32_element(arr: Array<u32, n>) -> u32
where
    n: usize,
{
    arr[0usize].*
}

fn inspect_runtime_container(value: T) -> u32 where T {
    inline if T is do {
        Array<'u32, length> => first_u32_element(value),
        Tuple<'u32, 'u32> => sum_u32_pair(value),
        _ => 0u32,
    }
}

fn main() -> i32 {
    let arr: Array<u32, 4> = [10u32, 20u32, 30u32, 40u32];
    let pair: Tuple<u32, u32> = (15u32, 27u32);
    if inspect_runtime_container(arr) != 10u32 {
        return 1i32;
    }
    if inspect_runtime_container(pair) != 42u32 {
        return 2i32;
    }
    if inspect_runtime_container(true) != 0u32 {
        return 3i32;
    }
    0i32
}
"#,
    );
    let output = sandbox.run_sysroot(&["check", "main.fl"]);
    assert!(
        output.status.success(),
        "expected check to succeed, stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn inline_type_pattern_wildcard_and_nested_nominal_prove_branch_equality() {
    let sandbox = Sandbox::new("occ-nested-wild");
    sandbox.write(
        "main.fl",
        r#"
use std.prelude.*;

struct Wrapper where A {
    inner: A,
}

fn sum_u32_pair(pair: Tuple<u32, u32>) -> u32 {
    let (left, right) = pair;
    if left == 0u32 { right } else { left }
}

fn first_u32_element(arr: Array<u32, n>) -> u32
where
    n: usize,
{
    arr[0usize].*
}

fn unwrap_pair(w: Wrapper<Tuple<u32, u32>>) -> u32 {
    sum_u32_pair(w.inner)
}

fn inspect_nested(value: T) -> u32 where T {
    inline if T is do {
        Wrapper<Tuple<'u32, 'u32>> => unwrap_pair(value),
        Array<'u32, _> => first_u32_element(value),
        _ => 0u32,
    }
}

fn main() -> i32 {
    let w = Wrapper<Tuple<u32, u32>> { inner: (20u32, 22u32) };
    let arr: Array<u32, 3> = [7u32, 8u32, 9u32];
    if inspect_nested(w) != 42u32 {
        return 1i32;
    }
    if inspect_nested(arr) != 7u32 {
        return 2i32;
    }
    0i32
}
"#,
    );
    let output = sandbox.run_sysroot(&["check", "main.fl"]);
    assert!(
        output.status.success(),
        "expected check to succeed, stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn inline_type_pattern_fallthrough_proves_closed_negation() {
    let sandbox = Sandbox::new("occ-fallthrough");
    sandbox.write(
        "main.fl",
        r#"
use std.prelude.*;

fn requires_not_pair(x: T) -> u32
where
    T,
    requires T != Tuple<u32, u32>,
{
    99u32
}

fn classify(value: T) -> u32 where T {
    inline if T is do {
        Tuple<'u32, 'u32> => 1u32,
        _ => requires_not_pair(value),
    }
}

fn main() -> i32 {
    if classify((1u32, 2u32)) != 1u32 {
        return 1i32;
    }
    if classify(true) != 99u32 {
        return 2i32;
    }
    0i32
}
"#,
    );
    let output = sandbox.run_sysroot(&["check", "main.fl"]);
    assert!(
        output.status.success(),
        "expected fallthrough negation check to succeed, stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn inline_type_pattern_facts_do_not_leak_to_fallback_arm() {
    let sandbox = Sandbox::new("occ-no-leak");
    sandbox.write(
        "main.fl",
        r#"
use std.prelude.*;

fn sum_u32_pair(pair: Tuple<u32, u32>) -> u32 {
    let (left, right) = pair;
    if left == 0u32 { right } else { left }
}

fn bad_fallback(value: T) -> u32 where T {
    inline if T is do {
        Tuple<'u32, 'u32> => sum_u32_pair(value),
        _ => sum_u32_pair(value),
    }
}
"#,
    );
    let output = sandbox.run_sysroot(&["check", "main.fl"]);
    assert!(
        !output.status.success(),
        "fallback arm must not inherit Tuple<u32, u32> equality"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("[E6002]") && stderr.contains("Tuple<") && stderr.contains("`T`"),
        "expected clean surface type equality diagnostic, got:\n{stderr}"
    );
}

#[test]
fn primitive_as_and_branch_typed_return_survive_unselected_inline_arms() {
    let sandbox = Sandbox::new("occ-as-unselected");
    sandbox.write(
        "main.fl",
        r#"
use std.prelude.*;

fn first_of_pair(pair: Tuple<u32, u32>) -> u32 {
    let (left, _) = pair;
    left
}

fn inspect_container(value: T) -> usize where T {
    inline if T is do {
        Array<'u32, length> => length,
        Tuple<'u32, 'u32> => first_of_pair(value).as(usize),
        'u32 => value.as(usize),
        _ => 0usize,
    }
}

fn extract_u32(value: T) -> u32 where T {
    inline if T is do {
        'u32 => value,
        _ => 0u32,
    }
}

fn main() -> i32 {
    let arr: Array<u32, 4> = [10u32, 20u32, 30u32, 40u32];
    let pair: Tuple<u32, u32> = (42u32, 99u32);

    if inspect_container(arr) != 4usize {
        return 1i32;
    }
    if inspect_container(pair) != 42usize {
        return 2i32;
    }
    if inspect_container(7u32) != 7usize {
        return 3i32;
    }
    if inspect_container(true) != 0usize {
        return 4i32;
    }
    if extract_u32(123u32) != 123u32 {
        return 5i32;
    }
    if extract_u32(false) != 0u32 {
        return 6i32;
    }
    0i32
}
"#,
    );
    let bin = sandbox.0.join("occ_as_bin");
    let build = sandbox.run_sysroot(&["build", "main.fl", "-o", bin.to_str().unwrap()]);
    assert!(
        build.status.success(),
        "build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&bin).output().unwrap();
    assert!(
        run.status.success(),
        "binary exited with {:?}\nstdout:\n{}\nstderr:\n{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}
