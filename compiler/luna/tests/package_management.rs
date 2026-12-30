//! End-to-end integration tests for the Luna package & Umbrella workspace
//! management subsystem (`init`, `new`, `add`, `tree`, `lock`, `metadata`,
//! `check`, `build`, `run`, `test`, `dump`, `interpret`, `comptime`,
//! `--workspace`, `-p`, `--locked`, `--release`, `--bin`, `--example`,
//! `--no-sysroot`, SemVer constraints, cycle detection, and sibling isolation).

#[path = "common/scratch.rs"]
mod scratch;

use scratch::TempDir;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn scratch_dir(prefix: &str) -> (TempDir, impl Fn(&[&str], &Path) -> Output) {
    // Keep one private cache per scenario, even when a command switches cwd
    // between workspace members or initializes an empty package directory.
    let cache = TempDir::new("package_cache");
    let luna = move |args: &[&str], cwd: &Path| {
        Command::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(cwd)
            .env("LUNA_CACHE_DIR", &cache)
            .args(args)
            .output()
            .expect("failed to spawn luna binary")
    };
    (TempDir::new(prefix), luna)
}

fn assert_ok(out: &Output, ctx: &str) {
    assert!(
        out.status.success(),
        "{ctx} failed (status {:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn help_lists_and_describes_all_package_management_commands() {
    let (dir, luna) = scratch_dir("help");
    let root_help = luna(&["--help"], &dir);
    assert_ok(&root_help, "luna --help");
    let root_text = String::from_utf8_lossy(&root_help.stdout);
    for cmd in ["run", "init", "new", "add", "tree", "lock", "metadata"] {
        assert!(
            root_text.contains(cmd),
            "luna --help missing '{cmd}':\n{root_text}"
        );
        let h1 = luna(&[cmd, "--help"], &dir);
        let h2 = luna(&["help", cmd], &dir);
        assert_ok(&h1, &format!("luna {cmd} --help"));
        assert_ok(&h2, &format!("luna help {cmd}"));
        assert_eq!(h1.stdout, h2.stdout, "help mismatch for {cmd}");
        let text = String::from_utf8_lossy(&h1.stdout);
        assert!(
            text.contains(&format!("Usage: luna {cmd}")),
            "unexpected help for {cmd}:\n{text}"
        );
    }
}

#[test]
fn new_and_init_lib_and_bin_build_test_and_run_with_auto_sysroot() {
    let (dir, luna) = scratch_dir("new-init");

    // 1. `luna new <dir> --lib`: scaffolded library passes check + native test with NO --sysroot!
    let lib_dir = dir.join("my_lib");
    let new_lib = luna(
        &[
            "new",
            lib_dir.to_str().unwrap(),
            "--lib",
            "--namespace",
            "acme",
        ],
        &dir,
    );
    assert_ok(&new_lib, "luna new --lib");
    assert!(lib_dir.join("package.fl").is_file());
    assert!(lib_dir.join("src/lib.fl").is_file());

    // Omitted <input> inside package directory auto-detects package.fl AND auto-discovers sysroot!
    assert_ok(&luna(&["check"], &lib_dir), "luna check (omitted input)");
    let lib_test = luna(&["test"], &lib_dir);
    assert_ok(&lib_test, "luna test (omitted input)");
    let lib_test_out = String::from_utf8_lossy(&lib_test.stdout);
    assert!(
        lib_test_out.contains("test add_works ... ok")
            && lib_test_out.contains("test result: ok. 1 passed; 0 failed;"),
        "unexpected lib test output:\n{lib_test_out}"
    );

    // 2. `luna new <dir> --bin`: scaffolded binary passes check, test, build (default output), and run!
    let bin_dir = dir.join("my_app");
    assert_ok(
        &luna(&["new", bin_dir.to_str().unwrap(), "--bin"], &dir),
        "luna new --bin",
    );
    assert_ok(&luna(&["check"], &bin_dir), "luna check bin");
    assert_ok(&luna(&["test"], &bin_dir), "luna test bin");

    // `luna build` without `-o` writes to `<pkg_root>/target/luna/my_app`.
    assert_ok(&luna(&["build"], &bin_dir), "luna build default output");
    let default_bin = bin_dir.join("target/luna/my_app");
    assert!(
        default_bin.is_file(),
        "expected default binary at {}",
        default_bin.display()
    );

    let run_out = luna(&["run"], &bin_dir);
    assert_ok(&run_out, "luna run bin");
    let run_stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(
        run_stdout.contains("Hello from my_app!"),
        "expected greeting in stdout:\n{run_stdout}"
    );

    // 3. `luna init` in an already-initialized dir must fail safely without overwriting.
    let reinit = luna(&["init", "--lib"], &lib_dir);
    assert!(
        !reinit.status.success(),
        "re-initializing existing package must fail"
    );

    // 4. `luna init --umbrella` in an existing directory works.
    let ws_dir = dir.join("my_ws");
    fs::create_dir_all(&ws_dir).unwrap();
    assert_ok(
        &luna(&["init", "--umbrella", "--name", "demo_ws"], &ws_dir),
        "luna init --umbrella",
    );
    let umb_text = fs::read_to_string(ws_dir.join("package.fl")).unwrap();
    assert!(umb_text.contains("pub const UMBRELLA"), "{umb_text}");

    // 5. `--no-sysroot` disables auto-discovery and rejects `--sysroot` combination.
    let conflict = luna(&["check", "--no-sysroot", "--sysroot", "library"], &bin_dir);
    assert!(!conflict.status.success());
    let no_sys = luna(&["check", "--no-sysroot"], &bin_dir);
    assert!(
        !no_sys.status.success(),
        "package using std must fail when --no-sysroot disables auto-discovery"
    );
}

#[test]
fn add_tree_lock_tamper_detection_and_metadata_workflow() {
    let (dir, luna) = scratch_dir("add-tree-lock-meta");
    let core_dir = dir.join("core");
    let left_dir = dir.join("left");
    let right_dir = dir.join("right");
    let app_dir = dir.join("app");

    assert_ok(
        &luna(&["new", core_dir.to_str().unwrap(), "--lib"], &dir),
        "new core",
    );
    assert_ok(
        &luna(&["new", left_dir.to_str().unwrap(), "--lib"], &dir),
        "new left",
    );
    assert_ok(
        &luna(&["new", right_dir.to_str().unwrap(), "--lib"], &dir),
        "new right",
    );
    assert_ok(
        &luna(&["new", app_dir.to_str().unwrap(), "--bin"], &dir),
        "new app",
    );

    // Build diamond dependency graph using `luna add`:
    // app -> left -> core
    // app -> right -> core
    assert_ok(
        &luna(
            &[
                "add",
                core_dir.to_str().unwrap(),
                "--manifest-path",
                left_dir.join("package.fl").to_str().unwrap(),
            ],
            &dir,
        ),
        "add core to left",
    );
    assert_ok(
        &luna(
            &[
                "add",
                core_dir.to_str().unwrap(),
                "--alias",
                "core_alias",
                "--manifest-path",
                right_dir.join("package.fl").to_str().unwrap(),
            ],
            &dir,
        ),
        "add core (aliased) to right",
    );
    assert_ok(
        &luna(
            &[
                "add",
                left_dir.to_str().unwrap(),
                "--manifest-path",
                app_dir.join("package.fl").to_str().unwrap(),
            ],
            &dir,
        ),
        "add left to app",
    );
    assert_ok(
        &luna(
            &[
                "add",
                right_dir.to_str().unwrap(),
                "--manifest-path",
                app_dir.join("package.fl").to_str().unwrap(),
            ],
            &dir,
        ),
        "add right to app",
    );

    // Adding an implicit built-in or cycle must be rejected cleanly.
    let bad_builtin = luna(&["add", "builtin"], &app_dir);
    assert!(!bad_builtin.status.success());
    let bad_cycle = luna(&["add", app_dir.to_str().unwrap()], &core_dir);
    assert!(
        !bad_cycle.status.success(),
        "luna add must reject cyclic dependency"
    );

    // Wire real Flurry imports across the diamond and verify compilation + execution.
    fs::write(
        core_dir.join("src/lib.fl"),
        "use builtin.u64;\npub pure fn base() -> u64 { 10u64 }\n",
    )
    .unwrap();
    fs::write(
        left_dir.join("src/lib.fl"),
        "use builtin.u64;\nuse core.base;\npub pure fn left_val() -> u64 { base() + 5u64 }\n",
    )
    .unwrap();
    fs::write(
        right_dir.join("src/lib.fl"),
        "use builtin.u64;\nuse core_alias.base;\npub pure fn right_val() -> u64 { base() + 27u64 }\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("src/main.fl"),
        r#"
use builtin.u64;
use left.left_val;
use right.right_val;

pub fn main() -> u64 {
    left_val() + right_val()
}

test diamond_sum {
    let actual = main();
    assumes actual == 52u64;
}
"#,
    )
    .unwrap();

    assert_ok(&luna(&["test"], &app_dir), "luna test diamond");

    // `luna tree` shows versions, alias, and `(*)` repeated marker.
    let tree = luna(&["tree"], &app_dir);
    assert_ok(&tree, "luna tree");
    let tree_text = String::from_utf8_lossy(&tree.stdout);
    assert!(tree_text.contains("app v0.1.0"), "{tree_text}");
    assert!(tree_text.contains("left v0.1.0"), "{tree_text}");
    assert!(
        tree_text.contains("core_alias -> core v0.1.0"),
        "{tree_text}"
    );
    assert!(
        tree_text.contains("(*)"),
        "expected repeated marker (*):\n{tree_text}"
    );

    // `luna tree --depth 1` hides transitive core.
    let tree_d1 = luna(&["tree", "--depth", "1"], &app_dir);
    assert_ok(&tree_d1, "luna tree --depth 1");
    let d1_text = String::from_utf8_lossy(&tree_d1.stdout);
    assert!(d1_text.contains("left v0.1.0"), "{d1_text}");
    assert!(
        !d1_text.contains("core v0.1.0"),
        "depth 1 must omit core:\n{d1_text}"
    );

    // `luna tree --duplicates` reports shared diamond node `core`.
    let tree_dups = luna(&["tree", "--duplicates"], &app_dir);
    assert_ok(&tree_dups, "luna tree --duplicates");
    let dups_text = String::from_utf8_lossy(&tree_dups.stdout);
    assert!(
        dups_text.contains("core v0.1.0") && dups_text.contains("(*)"),
        "{dups_text}"
    );

    // `luna lock` generates deterministic lockfile; `--check` & `--locked` pass.
    assert_ok(&luna(&["lock"], &app_dir), "luna lock");
    let lock_path = app_dir.join("luna.lock");
    let lock_v1 = fs::read_to_string(&lock_path).unwrap();
    assert!(lock_v1.contains("lock_version = 1"), "{lock_v1}");
    assert!(lock_v1.contains("sha256:"), "{lock_v1}");

    assert_ok(&luna(&["lock"], &app_dir), "luna lock idempotent");
    let lock_v2 = fs::read_to_string(&lock_path).unwrap();
    assert_eq!(lock_v1, lock_v2, "luna.lock must be deterministic");

    assert_ok(&luna(&["lock", "--check"], &app_dir), "luna lock --check");
    assert_ok(
        &luna(&["check", "--locked"], &app_dir),
        "luna check --locked",
    );
    assert_ok(&luna(&["test", "--locked"], &app_dir), "luna test --locked");

    // Tamper with `core/src/lib.fl`: BOTH `luna lock --check` AND `--locked` commands MUST fail!
    fs::write(
        core_dir.join("src/lib.fl"),
        "use builtin.u64;\npub pure fn base() -> u64 { 11u64 }\n",
    )
    .unwrap();
    let check_tampered = luna(&["lock", "--check"], &app_dir);
    assert!(
        !check_tampered.status.success(),
        "lock --check must fail after source tamper"
    );
    let tamper_err = String::from_utf8_lossy(&check_tampered.stderr);
    assert!(
        tamper_err.contains("checksum mismatch"),
        "expected checksum mismatch diagnostic:\n{tamper_err}"
    );

    let locked_fail = luna(&["check", "--locked"], &app_dir);
    assert!(
        !locked_fail.status.success(),
        "luna check --locked must fail when lockfile is stale"
    );

    // Regenerate lockfile -> `--locked` succeeds again.
    assert_ok(&luna(&["lock"], &app_dir), "luna lock refresh");
    assert_ok(
        &luna(&["check", "--locked"], &app_dir),
        "luna check --locked after refresh",
    );

    // `luna metadata` JSON & text formats.
    let meta_json = luna(&["metadata", "--format", "json"], &app_dir);
    assert_ok(&meta_json, "luna metadata json");
    let json_text = String::from_utf8_lossy(&meta_json.stdout);
    assert!(json_text.contains("\"format_version\": 1"), "{json_text}");
    assert!(json_text.contains("\"name\": \"app\""), "{json_text}");
    assert!(json_text.contains("\"name\": \"core\""), "{json_text}");
    assert!(
        json_text.contains("\"alias\": \"core_alias\""),
        "{json_text}"
    );

    let meta_text = luna(&["metadata", "--format", "text"], &app_dir);
    assert_ok(&meta_text, "luna metadata text");
    assert!(
        String::from_utf8_lossy(&meta_text.stdout).contains("package app v0.1.0"),
        "unexpected text metadata"
    );
}

#[test]
fn package_test_imports_dependencies_from_an_umbrella_module() {
    let (dir, luna) = scratch_dir("umbrella-module");
    let app = dir.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::create_dir_all(dir.join("helper/src")).unwrap();
    fs::write(
        dir.join("helper/package.fl"),
        r#"pub const PACKAGE = { name: "helper", version: "0.1.0" }"#,
    )
    .unwrap();
    fs::write(
        dir.join("helper/src/lib.fl"),
        "pub pure fn answer() -> u32 { 42u32 }",
    )
    .unwrap();
    fs::write(
        app.join("package.fl"),
        r#"pub const PACKAGE = {
    name: "app",
    version: "0.1.0",
    dependencies: { helper: { path: "../helper" } },
}"#,
    )
    .unwrap();
    fs::write(app.join("src/umbrella.fl"), "pub use helper.answer;").unwrap();
    fs::write(
        app.join("src/lib.fl"),
        "use umbrella.answer;\ntest imported_answer { assumes answer() == 42u32; }\n",
    )
    .unwrap();
    let report = luna(&["test"], &app);
    assert_ok(&report, "luna test with an umbrella.fl module");
    assert!(String::from_utf8_lossy(&report.stdout).contains("test imported_answer ... ok"));
}

#[test]
fn umbrella_workspace_check_test_build_dev_deps_and_sibling_isolation() {
    let (dir, luna) = scratch_dir("umbrella-e2e");
    fs::create_dir_all(dir.join("crates/core/src")).unwrap();
    fs::create_dir_all(dir.join("crates/test_kit/src")).unwrap();
    fs::create_dir_all(dir.join("crates/math_ext/src")).unwrap();
    fs::create_dir_all(dir.join("crates/app/src/bin")).unwrap();
    fs::create_dir_all(dir.join("crates/app/examples")).unwrap();
    fs::create_dir_all(dir.join("crates/isolated/src")).unwrap();

    fs::write(
        dir.join("umbrella.fl"),
        r#"
pub const UMBRELLA = {
    name: "flurry_suite",
    members: ["crates/*"],
    exclude: ["crates/isolated"],
    dependencies: {
        core: {
            namespace: "suite",
            version: "^1.0.0",
            path: "crates/core",
        },
        test_kit: {
            namespace: "suite",
            version: "0.1.0",
            path: "crates/test_kit",
        },
    },
}
"#,
    )
    .unwrap();

    // `test_kit`: helper only used in dev_dependencies!
    fs::write(
        dir.join("crates/test_kit/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "suite",
    name: "test_kit",
    version: "0.1.0",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("crates/test_kit/src/lib.fl"),
        "use builtin.u64;\npub pure fn expected_magic() -> u64 { 42u64 }\n",
    )
    .unwrap();

    // `core`: v1.2.0, declares `test_kit` in `dev_dependencies` via `workspace: true`.
    fs::write(
        dir.join("crates/core/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "suite",
    name: "core",
    version: "1.2.0",
    dependencies: {},
    dev_dependencies: {
        test_kit: { workspace: true },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("crates/core/src/lib.fl"),
        r#"
use builtin.u64;

pub pure fn magic() -> u64 {
    42u64
}

test core_magic_is_42 {
    assumes magic() == 42u64;
}
"#,
    )
    .unwrap();

    // `math_ext`: uses `core` via `workspace: true` (path resolved relative to umbrella root!).
    fs::write(
        dir.join("crates/math_ext/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "suite",
    name: "math_ext",
    version: "0.1.0",
    dependencies: {
        core: { workspace: true },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("crates/math_ext/src/lib.fl"),
        r#"
use builtin.u64;
use core.magic;

pub pure fn doubled() -> u64 {
    magic() * 2u64
}

test doubled_is_84 {
    assumes doubled() == 84u64;
}
"#,
    )
    .unwrap();

    // `app`: depends on `math_ext` (and `test_kit` as dev_dep for its example!), has named bin & example.
    fs::write(
        dir.join("crates/app/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "suite",
    name: "app",
    version: "0.1.0",
    entry: "src/main.fl",
    bin: "src/main.fl",
    bins: {
        alt: "src/bin/alt.fl",
    },
    examples: {
        demo: "examples/demo.fl",
    },
    dependencies: {
        math_ext: { path: "../math_ext", version: "^0.1.0" },
    },
    dev_dependencies: {
        test_kit: { workspace: true },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("crates/app/src/main.fl"),
        r#"
use builtin.u64;
use math_ext.doubled;

pub fn main() -> u64 {
    doubled()
}

test app_computes_84 {
    let actual = main();
    assumes actual == 84u64;
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("crates/app/src/bin/alt.fl"),
        "use builtin.i32;\nuse math_ext.doubled;\npub fn main() -> i32 { (doubled() + 1u64).as(i32) }\n",
    )
    .unwrap();
    fs::write(
        dir.join("crates/app/examples/demo.fl"),
        "use builtin.i32;\nuse test_kit.expected_magic;\npub fn main() -> i32 { expected_magic().as(i32) }\n",
    )
    .unwrap();

    // 1. `luna check --workspace` checks every included member in topological order.
    let ws_check = luna(&["check", "--workspace"], &dir);
    assert_ok(&ws_check, "luna check --workspace");
    let check_out = String::from_utf8_lossy(&ws_check.stdout);
    let pos_core = check_out.find("Checked core").expect("core checked");
    let pos_math = check_out
        .find("Checked math_ext")
        .expect("math_ext checked");
    let pos_app = check_out.find("Checked app").expect("app checked");
    assert!(
        pos_core < pos_math && pos_math < pos_app,
        "wrong topo order:\n{check_out}"
    );

    // 2. `luna test --workspace` executes native tests across all members with per-package + total summary.
    let ws_test = luna(&["test", "--workspace"], &dir);
    assert_ok(&ws_test, "luna test --workspace");
    let test_out = String::from_utf8_lossy(&ws_test.stdout);
    assert!(
        test_out.contains("Testing core v1.2.0 ... ok"),
        "{test_out}"
    );
    assert!(
        test_out.contains("Testing math_ext v0.1.0 ... ok"),
        "{test_out}"
    );
    assert!(test_out.contains("Testing app v0.1.0 ... ok"), "{test_out}");
    assert!(
        test_out.contains("workspace test result: ok. 4/4 packages passed; 3 passed; 0 failed; 0 filtered out;"),
        "{test_out}"
    );

    // 3. `luna test -p core` targets a single member.
    let p_test = luna(&["test", "-p", "core"], &dir);
    assert_ok(&p_test, "luna test -p core");
    assert!(String::from_utf8_lossy(&p_test.stdout).contains("core_magic_is_42"));

    // 3b. Direct `dev_dependencies` are available in `luna test`, NOT in `luna check`!
    let dev_only_dir = dir.join("crates/isolated");
    fs::write(
        dev_only_dir.join("package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "suite",
    name: "isolated",
    version: "0.1.0",
    dependencies: {},
    dev_dependencies: {
        test_kit: { path: "../test_kit", version: "0.1.0" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        dev_only_dir.join("src/lib.fl"),
        r#"
use builtin.u64;
use test_kit.expected_magic;

test dev_dep_works_in_test {
    assumes expected_magic() == 42u64;
}
"#,
    )
    .unwrap();
    assert_ok(
        &luna(&["test"], &dev_only_dir),
        "luna test must include primary dev_dependencies",
    );
    let dev_check = luna(&["check"], &dev_only_dir);
    assert!(
        !dev_check.status.success(),
        "luna check must NOT expose dev_dependencies"
    );

    // 4. `luna build --workspace --release` checks libs and builds `app`.
    let ws_build = luna(&["build", "--workspace", "--release"], &dir);
    assert_ok(&ws_build, "luna build --workspace --release");
    assert!(dir.join("crates/app/target/luna/app").is_file());

    // 5. `luna run -p app --bin alt` and `luna run -p app --example demo` (dev_dependencies!).
    let run_alt = luna(&["run", "-p", "app", "--bin", "alt"], &dir);
    assert_eq!(
        run_alt.status.code(),
        Some(85),
        "expected exit 85 from alt bin, stderr:\n{}",
        String::from_utf8_lossy(&run_alt.stderr)
    );

    let run_demo = luna(&["run", "-p", "app", "--example", "demo"], &dir);
    assert_eq!(
        run_demo.status.code(),
        Some(42),
        "expected exit 42 from demo example, stderr:\n{}",
        String::from_utf8_lossy(&run_demo.stderr)
    );

    // 6. `luna dump -p core --emit hir` works with auto-sysroot.
    let dump = luna(&["dump", "-p", "core", "--emit", "hir"], &dir);
    assert_ok(&dump, "luna dump -p core --emit hir");
    assert!(String::from_utf8_lossy(&dump.stdout).contains("magic"));

    // 7. Sibling isolation: adding a sibling member WITHOUT declaring `core` in `dependencies`
    //    must NOT grant access to `core`!
    fs::create_dir_all(dir.join("crates/no_dep/src")).unwrap();
    fs::write(
        dir.join("crates/no_dep/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "suite",
    name: "no_dep",
    version: "0.1.0",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("crates/no_dep/src/lib.fl"),
        "use core.magic;\npub pure fn sneak() -> u64 { magic() }\n",
    )
    .unwrap();
    let sneak_check = luna(&["check", "-p", "no_dep"], &dir);
    assert!(
        !sneak_check.status.success(),
        "sibling member without explicit dependency must not access `core`"
    );

    // 8. Non-transitive dev_dependencies: `math_ext` must NOT see `core`'s dev_dep `test_kit`!
    fs::write(
        dir.join("crates/math_ext/src/lib.fl"),
        "use test_kit.expected_magic;\npub pure fn leak() -> u64 { expected_magic() }\n",
    )
    .unwrap();
    let leak_test = luna(&["test", "-p", "math_ext"], &dir);
    assert!(
        !leak_test.status.success(),
        "transitive dev_dependencies of `core` must not leak into `math_ext`"
    );
}

#[test]
fn run_forwards_program_arguments_and_propagates_exit_codes() {
    let (dir, luna) = scratch_dir("run-args-exit");
    let app_dir = dir.join("arg_echo");
    assert_ok(
        &luna(&["new", app_dir.to_str().unwrap(), "--bin"], &dir),
        "new arg_echo",
    );

    // On Linux, inspect `/proc/self/cmdline` via `std.fs.read` to prove `-- <args>...`
    // were genuinely forwarded to the compiled native executable.
    fs::write(
        app_dir.join("src/main.fl"),
        r#"
use std.prelude.*;
use std.fs.read;

fn bytes_contain_arg(bytes: *Vec<u8>, target: str) -> bool {
    let n = bytes.len();
    let m = target.as(TextBytes).len();
    if m == 0usize or n < m {
        return false;
    }
    var i: usize = 0usize;
    while i + m <= n {
        var matched = true;
        var j: usize = 0usize;
        var ju: u64 = 0u64;
        while j < m {
            let b = bytes.get(i + j) match {
                v? => v,
                null => 0u8,
            };
            let tb = target.as(TextBytes).byte(ju) match {
                v? => v,
                null => 0u8,
            };
            if b != tb {
                matched = false;
                break;
            }
            j += 1usize;
            ju += 1u64;
        }
        if matched {
            return true;
        }
        i += 1usize;
    }
    false
}

pub fn main() -> i32 {
    let raw = read("/proc/self/cmdline") match {
        data! => data,
        error _ => {
            assumes false;
            return 1i32;
        },
    };
    let has_hello = bytes_contain_arg(raw.ref, "hello_arg");
    let has_flag = bytes_contain_arg(raw.ref, "--custom-flag");
    assumes has_hello;
    assumes has_flag;
    0i32
}
"#,
    )
    .unwrap();

    // Positive: passing expected args succeeds with exit code 0!
    let ok_run = luna(&["run", "--", "hello_arg", "--custom-flag"], &app_dir);
    assert_ok(&ok_run, "luna run with forwarded args");
    assert_eq!(ok_run.status.code(), Some(0));

    // Negative: omitting expected args trips `assumes`, and `luna run` forwards non-zero status!
    let fail_run = luna(&["run", "--", "wrong_arg"], &app_dir);
    assert!(
        !fail_run.status.success(),
        "luna run must propagate non-zero child termination status"
    );
    assert!(
        !String::from_utf8_lossy(&fail_run.stderr).contains("luna: error:"),
        "child process failure should propagate exit status without compiler error prefix:\n{}",
        String::from_utf8_lossy(&fail_run.stderr)
    );
}

#[test]
fn semver_mismatch_and_dependency_cycle_are_rejected_with_clear_diagnostics() {
    let (dir, luna) = scratch_dir("errors");

    // 1. SemVer mismatch: consumer demands ^2.0.0, provider has 1.2.0.
    fs::create_dir_all(dir.join("prov/src")).unwrap();
    fs::create_dir_all(dir.join("cons/src")).unwrap();
    fs::write(
        dir.join("prov/package.fl"),
        r#"
pub const PACKAGE = {
    name: "prov",
    version: "1.2.0",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("prov/src/lib.fl"),
        "pub pure fn p() -> bool { true }\n",
    )
    .unwrap();
    fs::write(
        dir.join("cons/package.fl"),
        r#"
pub const PACKAGE = {
    name: "cons",
    version: "0.1.0",
    dependencies: {
        prov: { version: "^2.0.0", path: "../prov" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("cons/src/lib.fl"),
        "pub pure fn c() -> bool { true }\n",
    )
    .unwrap();

    let semver_out = luna(&["check"], &dir.join("cons"));
    assert!(!semver_out.status.success());
    let semver_err = String::from_utf8_lossy(&semver_out.stderr);
    assert!(
        semver_err.contains("^2.0.0") && semver_err.contains("1.2.0"),
        "expected SemVer mismatch error, got:\n{semver_err}"
    );

    // 2. Dependency cycle: a -> b -> c -> a.
    for (pkg, dep) in [("a", "b"), ("b", "c"), ("c", "a")] {
        fs::create_dir_all(dir.join(pkg).join("src")).unwrap();
        fs::write(
            dir.join(pkg).join("package.fl"),
            format!(
                r#"
pub const PACKAGE = {{
    name: "{pkg}",
    version: "0.1.0",
    dependencies: {{
        {dep}: {{ path: "../{dep}" }},
    }},
}}
"#
            ),
        )
        .unwrap();
        fs::write(
            dir.join(pkg).join("src/lib.fl"),
            "pub pure fn f() -> bool { true }\n",
        )
        .unwrap();
    }
    let cycle_out = luna(&["check"], &dir.join("a"));
    assert!(!cycle_out.status.success());
    let cycle_err = String::from_utf8_lossy(&cycle_out.stderr);
    assert!(
        cycle_err.contains("a -> b -> c -> a"),
        "expected full cycle path in error, got:\n{cycle_err}"
    );
}

#[test]
fn workspace_test_returns_nonzero_when_any_member_test_fails() {
    let (dir, luna) = scratch_dir("ws-test-fail");
    fs::create_dir_all(dir.join("ok_pkg/src")).unwrap();
    fs::create_dir_all(dir.join("bad_pkg/src")).unwrap();
    fs::write(
        dir.join("umbrella.fl"),
        r#"
pub const UMBRELLA = {
    name: "fail_ws",
    members: ["ok_pkg", "bad_pkg"],
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("ok_pkg/package.fl"),
        r#"pub const PACKAGE = { name: "ok_pkg", version: "0.1.0", dependencies: {} }"#,
    )
    .unwrap();
    fs::write(
        dir.join("ok_pkg/src/lib.fl"),
        "test passes { assumes true; }\n",
    )
    .unwrap();
    fs::write(
        dir.join("bad_pkg/package.fl"),
        r#"pub const PACKAGE = { name: "bad_pkg", version: "0.1.0", dependencies: {} }"#,
    )
    .unwrap();
    fs::write(
        dir.join("bad_pkg/src/lib.fl"),
        "test breaks { assumes false; }\n",
    )
    .unwrap();

    let out = luna(&["test", "--workspace"], &dir);
    assert!(
        !out.status.success(),
        "workspace test must exit non-zero if any member fails"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Testing ok_pkg v0.1.0 ... ok"), "{stdout}");
    assert!(
        stdout.contains("Testing bad_pkg v0.1.0 ... FAILED"),
        "{stdout}"
    );
    assert!(
        stdout.contains("workspace test result: FAILED. 1/2 packages passed; 1 passed; 1 failed; 0 filtered out;"),
        "{stdout}"
    );
}
