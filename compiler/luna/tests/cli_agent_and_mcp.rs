//! End-to-end CLI & stdio MCP integration tests for Proposal 0011:
//! - Structured diagnostics (`--format json|jsonl|concise`, `--max-diagnostics`)
//! - Virtual file overlays (`--overlay`, `--overlay-json`)
//! - Revamped `luna test` output (`text`, `concise`, `json`, `jsonl`, `--list`)
//! - `luna explain`, `luna outline`, `luna query`, `luna inspect`, `luna expand`,
//!   `luna dump --item`, `luna eval`, `luna refactor rename`
//! - Native stdio `luna mcp` JSON-RPC 2.0 server lifecycle and tool calls

#[path = "common/scratch.rs"]
mod scratch;

use scratch::TempDir;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anar::json::JsonValue;

fn luna_bin() -> &'static str {
    env!("CARGO_BIN_EXE_luna")
}

fn sysroot_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("library")
}

fn fresh_temp_dir(prefix: &str) -> TempDir {
    TempDir::new(prefix)
}

#[test]
fn help_lists_all_new_agent_and_mcp_subcommands() {
    let out = Command::new(luna_bin()).arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    for cmd in [
        "outline", "query", "inspect", "expand", "explain", "eval", "refactor", "mcp",
    ] {
        assert!(
            stdout.contains(cmd),
            "main --help missing '{cmd}':\n{stdout}"
        );
        let sub = Command::new(luna_bin())
            .args([cmd, "--help"])
            .output()
            .unwrap();
        assert!(
            sub.status.success(),
            "`luna {cmd} --help` failed: {}",
            String::from_utf8_lossy(&sub.stderr)
        );
    }
}

#[test]
fn explain_text_json_and_list_work_end_to_end() {
    let out = Command::new(luna_bin())
        .args(["explain", "E6001", "--format", "json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed = JsonValue::parse(stdout.trim()).expect("explain --format json must be valid JSON");
    assert_eq!(parsed.get_str("code"), Some("E6001"));
    assert_eq!(parsed.get_str("stage"), Some("elab"));

    for (code, related) in [("E2271", "E4012"), ("E4012", "E2271"), ("E2272", "E2271")] {
        let out = Command::new(luna_bin())
            .args(["explain", code])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && text.contains(related),
            "{code}: {text}"
        );
    }

    let list_out = Command::new(luna_bin())
        .args(["explain", "--list", "--stage", "verify", "--format", "json"])
        .output()
        .unwrap();
    assert!(list_out.status.success());
    let list_json = JsonValue::parse(String::from_utf8_lossy(&list_out.stdout).trim())
        .expect("explain --list --format json must be valid JSON");
    let codes = list_json.get_array("codes").expect("codes array");
    assert!(!codes.is_empty(), "expected verify codes in explain --list");
}

#[test]
fn check_json_jsonl_concise_max_diagnostics_and_overlay_work() {
    let dir = fresh_temp_dir("check");
    let src = dir.join("broken.fl");
    let original = "pub fn main() -> i32 {\n    let x: i32 = true;\n    x\n}\n";
    std::fs::write(&src, original).unwrap();

    // 1. Failing check with --format json & --max-diagnostics 1
    let fail_json = Command::new(luna_bin())
        .args([
            "check",
            "--format",
            "json",
            "--max-diagnostics",
            "1",
            "--sysroot",
        ])
        .arg(sysroot_dir())
        .arg(&src)
        .output()
        .unwrap();
    assert_eq!(fail_json.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&fail_json.stdout);
    let parsed = JsonValue::parse(stdout.trim())
        .unwrap_or_else(|e| panic!("invalid JSON stdout: {e}\nstdout={stdout}"));
    assert_eq!(parsed.get_str("kind"), Some("diagnostics"));
    assert_eq!(parsed.get_bool("ok"), Some(false));
    assert!(
        parsed.get_array("diagnostics").is_some_and(|d| d.len() <= 1),
        "max-diagnostics must cap diagnostics array: {stdout}"
    );

    // 2. Speculative --overlay fixes the file in memory without touching disk!
    let fixed_draft = dir.join("fixed_draft.fl");
    std::fs::write(&fixed_draft, "pub fn main() -> i32 { 42 }\n").unwrap();
    let overlay_arg = format!("{}={}", src.display(), fixed_draft.display());
    let pass_json = Command::new(luna_bin())
        .args(["check", "--format", "json", "--overlay", &overlay_arg, "--sysroot"])
        .arg(sysroot_dir())
        .arg(&src)
        .output()
        .unwrap();
    assert!(
        pass_json.status.success(),
        "overlay check should pass: stdout={} stderr={}",
        String::from_utf8_lossy(&pass_json.stdout),
        String::from_utf8_lossy(&pass_json.stderr)
    );
    let pass_parsed = JsonValue::parse(String::from_utf8_lossy(&pass_json.stdout).trim()).unwrap();
    assert_eq!(pass_parsed.get_bool("ok"), Some(true));
    assert_eq!(
        std::fs::read_to_string(&src).unwrap(),
        original,
        "--overlay must never mutate the original source file on disk"
    );

    // 3. --format jsonl emits valid JSON per line
    let jsonl = Command::new(luna_bin())
        .args(["check", "--format", "jsonl", "--overlay", &overlay_arg, "--sysroot"])
        .arg(sysroot_dir())
        .arg(&src)
        .output()
        .unwrap();
    assert!(jsonl.status.success());
    for line in String::from_utf8_lossy(&jsonl.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
    {
        JsonValue::parse(line).unwrap_or_else(|e| panic!("invalid JSONL line '{line}': {e}"));
    }
}

#[test]
fn revamped_luna_test_outputs_clean_text_concise_json_jsonl_and_list() {
    let dir = fresh_temp_dir("test_fmt");
    let src = dir.join("suite.fl");
    std::fs::write(
        &src,
        "test alpha_passes { assumes 1 + 1 == 2; }\n\
         test beta_fails { assumes false; }\n",
    )
    .unwrap();

    // --list clean output (no S-expressions!)
    let list = Command::new(luna_bin())
        .args(["test", "--list", "--sysroot"])
        .arg(sysroot_dir())
        .arg(&src)
        .output()
        .unwrap();
    assert!(list.status.success());
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(list_out.contains("Discovered 2 tests"), "{list_out}");
    assert!(list_out.contains("alpha_passes"), "{list_out}");
    assert!(list_out.contains("beta_fails"), "{list_out}");
    assert!(!list_out.contains("(test-inventory"), "{list_out}");

    // Default text output on mixed pass/fail run
    let text_run = Command::new(luna_bin())
        .args(["test", "--no-ansi", "--sysroot"])
        .arg(sysroot_dir())
        .arg(&src)
        .output()
        .unwrap();
    assert_eq!(text_run.status.code(), Some(1));
    let text_out = String::from_utf8_lossy(&text_run.stdout);
    assert!(text_out.contains("running 2 tests"), "{text_out}");
    assert!(text_out.contains("alpha_passes ... ok"), "{text_out}");
    assert!(text_out.contains("beta_fails ... FAILED"), "{text_out}");
    assert!(text_out.contains("failures:"), "{text_out}");
    assert!(
        text_out.contains("test result: FAILED. 1 passed; 1 failed;"),
        "{text_out}"
    );
    assert!(!text_out.contains("(test-results"), "{text_out}");
    assert!(
        !String::from_utf8_lossy(&text_run.stderr).contains("luna: error:"),
        "test failure should not print redundant 'luna: error:' wrapper"
    );

    // JSON output (even when a test fails, stdout MUST be pure valid JSON!)
    let json_run = Command::new(luna_bin())
        .args(["test", "--format", "json", "--sysroot"])
        .arg(sysroot_dir())
        .arg(&src)
        .output()
        .unwrap();
    assert_eq!(json_run.status.code(), Some(1));
    let json_out = String::from_utf8_lossy(&json_run.stdout);
    let parsed = JsonValue::parse(json_out.trim())
        .unwrap_or_else(|e| panic!("test --format json invalid: {e}\n{json_out}"));
    assert_eq!(parsed.get_str("kind"), Some("test_results"));
    assert_eq!(parsed.get_bool("ok"), Some(false));
    assert_eq!(parsed.get_i64("passed"), Some(1));
    assert_eq!(parsed.get_i64("failed"), Some(1));

    // JSONL output
    let jsonl_run = Command::new(luna_bin())
        .args(["test", "--format", "jsonl", "--filter", "alpha", "--sysroot"])
        .arg(sysroot_dir())
        .arg(&src)
        .output()
        .unwrap();
    assert!(jsonl_run.status.success());
    let lines: Vec<&str> = String::from_utf8_lossy(&jsonl_run.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|s| s)
        .collect::<Vec<_>>()
        .into_iter()
        .map(|_| "")
        .collect();
    let _ = lines;
    let jsonl_str = String::from_utf8_lossy(&jsonl_run.stdout);
    let events: Vec<JsonValue> = jsonl_str
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| JsonValue::parse(l).unwrap_or_else(|e| panic!("bad JSONL '{l}': {e}")))
        .collect();
    assert!(events.len() >= 3, "expected suite_start, case, suite_end");
    assert_eq!(events.first().unwrap().get_str("kind"), Some("suite_start"));
    assert_eq!(events.last().unwrap().get_str("kind"), Some("suite_end"));
}

#[test]
fn outline_query_expand_dump_item_eval_and_rename_work_end_to_end() {
    let dir = fresh_temp_dir("semantic");
    let src = dir.join("math.fl");
    std::fs::write(
        &src,
        "pub struct Point {\n\
             x: i32,\n\
             y: i32,\n\
         }\n\
         \n\
         pub fn add_points(a: i32, b: i32) -> i32 {\n\
             let secret_internal = a + b;\n\
             secret_internal\n\
         }\n\
         \n\
         pub fn caller() -> i32 {\n\
             add_points(3, 4)\n\
         }\n",
    )
    .unwrap();

    // 1. outline (flurry + json)
    let outline_fl = Command::new(luna_bin())
        .args(["outline", "--format", "flurry"])
        .arg(&src)
        .output()
        .unwrap();
    assert!(outline_fl.status.success());
    let outline_text = String::from_utf8_lossy(&outline_fl.stdout);
    assert!(outline_text.contains("struct Point"), "{outline_text}");
    assert!(outline_text.contains("fn add_points"), "{outline_text}");
    assert!(
        !outline_text.contains("secret_internal"),
        "outline must strip function bodies:\n{outline_text}"
    );

    let outline_json = Command::new(luna_bin())
        .args(["outline", "--format", "json"])
        .arg(&src)
        .output()
        .unwrap();
    assert!(outline_json.status.success());
    let oj = JsonValue::parse(String::from_utf8_lossy(&outline_json.stdout).trim()).unwrap();
    assert!(oj.get_array("items").is_some_and(|a| a.len() >= 3));

    // 2. query symbol / def / refs
    let q_sym = Command::new(luna_bin())
        .args(["query", "symbol", "add_points"])
        .arg(&dir)
        .args(["--format", "json"])
        .output()
        .unwrap();
    assert!(
        q_sym.status.success(),
        "{}",
        String::from_utf8_lossy(&q_sym.stderr)
    );
    let qj = JsonValue::parse(String::from_utf8_lossy(&q_sym.stdout).trim()).unwrap();
    assert!(
        qj.get_array("symbols").is_some_and(|s| !s.is_empty()),
        "expected symbol hit: {}",
        String::from_utf8_lossy(&q_sym.stdout)
    );

    // 3. dump --emit hir --item add_points --max-lines 15
    let dump_out = Command::new(luna_bin())
        .args([
            "dump",
            "--emit",
            "hir",
            "--item",
            "add_points",
            "--max-lines",
            "15",
        ])
        .arg(&src)
        .output()
        .unwrap();
    assert!(
        dump_out.status.success(),
        "{}",
        String::from_utf8_lossy(&dump_out.stderr)
    );
    let dump_str = String::from_utf8_lossy(&dump_out.stdout);
    assert!(dump_str.lines().count() <= 18, "{dump_str}");

    // 4. eval --comptime
    let eval_out = Command::new(luna_bin())
        .args(["eval", "--comptime", "--format", "json", "--sysroot"])
        .arg(sysroot_dir())
        .arg("1 + 2 * 3")
        .output()
        .unwrap();
    assert!(
        eval_out.status.success(),
        "eval failed: stdout={} stderr={}",
        String::from_utf8_lossy(&eval_out.stdout),
        String::from_utf8_lossy(&eval_out.stderr)
    );
    let ej = JsonValue::parse(String::from_utf8_lossy(&eval_out.stdout).trim()).unwrap();
    assert_eq!(ej.get_bool("ok"), Some(true));
    assert!(
        ej.get_str("value").is_some_and(|v| v.contains('7')),
        "expected 7 in eval result: {}",
        String::from_utf8_lossy(&eval_out.stdout)
    );

    // 5. inspect item & verify
    let insp_item = Command::new(luna_bin())
        .args(["inspect", "item", "add_points"])
        .arg(&src)
        .args(["--format", "json", "--sysroot"])
        .arg(sysroot_dir())
        .output()
        .unwrap();
    assert!(
        insp_item.status.success(),
        "inspect item failed: {}",
        String::from_utf8_lossy(&insp_item.stderr)
    );
    let ij = JsonValue::parse(String::from_utf8_lossy(&insp_item.stdout).trim()).unwrap();
    assert_eq!(ij.get_str("name"), Some("add_points"));

    let insp_ver = Command::new(luna_bin())
        .args(["inspect", "verify", "add_points"])
        .arg(&src)
        .args(["--format", "json", "--sysroot"])
        .arg(sysroot_dir())
        .output()
        .unwrap();
    assert!(
        insp_ver.status.success(),
        "inspect verify failed: {}",
        String::from_utf8_lossy(&insp_ver.stderr)
    );
    let vj = JsonValue::parse(String::from_utf8_lossy(&insp_ver.stdout).trim()).unwrap();
    assert!(vj.get_array("items").is_some_and(|f| !f.is_empty()));

    // 6. refactor rename --dry-run
    let target_pos = format!("{}:6:8", src.display());
    let rename_dry = Command::new(luna_bin())
        .args([
            "refactor",
            "rename",
            &target_pos,
            "sum_points",
            "--dry-run",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        rename_dry.status.success(),
        "rename failed: {}",
        String::from_utf8_lossy(&rename_dry.stderr)
    );
    let rj = JsonValue::parse(String::from_utf8_lossy(&rename_dry.stdout).trim()).unwrap();
    assert_eq!(rj.get_bool("dry_run"), Some(true));
    assert!(rj.get_i64("total_edits").unwrap_or(0) >= 2);
    // Original file untouched in dry-run
    assert!(std::fs::read_to_string(&src).unwrap().contains("add_points"));
}

#[test]
fn mcp_stdio_server_handles_lifecycle_and_tool_calls() {
    let dir = fresh_temp_dir("mcp");
    let src = dir.join("demo.fl");
    std::fs::write(&src, "pub fn answer() -> i32 { 42 }\n").unwrap();

    let mut child = Command::new(luna_bin())
        .args(["mcp", "--workspace"])
        .arg(&dir)
        .arg("--sysroot")
        .arg(sysroot_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn luna mcp");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let send = |stdin: &mut std::process::ChildStdin, msg: &str| {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    };
    let recv = |stdout: &mut BufReader<std::process::ChildStdout>| -> JsonValue {
        let mut line = String::new();
        let n = stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF from luna mcp");
        JsonValue::parse(line.trim()).unwrap_or_else(|e| panic!("invalid MCP JSON '{line}': {e}"))
    };

    // 1. initialize
    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
    );
    let init_resp = recv(&mut stdout);
    assert_eq!(init_resp.get_i64("id"), Some(1));
    assert_eq!(
        init_resp
            .get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|s| s.get_str("name")),
        Some("luna")
    );

    // 2. notifications/initialized (no response)
    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#,
    );

    // 3. tools/list -> 16 tools
    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
    );
    let list_resp = recv(&mut stdout);
    let tools = list_resp
        .get("result")
        .and_then(|r| r.get_array("tools"))
        .expect("tools array");
    assert_eq!(tools.len(), 16, "expected 16 Proposal 0011 MCP tools");

    // 4. tools/call flurry_explain
    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"flurry_explain","arguments":{"code":"E6001"}}}"#,
    );
    let explain_resp = recv(&mut stdout);
    assert_eq!(
        explain_resp
            .get("result")
            .and_then(|r| r.get_bool("isError")),
        Some(false)
    );
    assert_eq!(
        explain_resp
            .get("result")
            .and_then(|r| r.get("structuredContent"))
            .and_then(|s| s.get_str("code")),
        Some("E6001")
    );

    // 5. tools/call flurry_outline
    let outline_req = JsonValue::object([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::from(4i64)),
        ("method", JsonValue::from("tools/call")),
        (
            "params",
            JsonValue::object([
                ("name", JsonValue::from("flurry_outline")),
                (
                    "arguments",
                    JsonValue::object([(
                        "path",
                        JsonValue::from(src.to_string_lossy().as_ref()),
                    )]),
                ),
            ]),
        ),
    ]);
    send(&mut stdin, &outline_req.to_json_string());
    let outline_resp = recv(&mut stdout);
    assert_eq!(
        outline_resp
            .get("result")
            .and_then(|r| r.get_bool("isError")),
        Some(false)
    );

    // 6. shutdown
    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":5,"method":"shutdown","params":{}}"#,
    );
    let _shut = recv(&mut stdout);
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "luna mcp exit status: {status}");
}

#[test]
fn build_uses_dependency_overlays_without_contaminating_the_disk_build() {
    let dir = fresh_temp_dir("build_overlays");
    let app = dir.join("app");
    let dep = dir.join("numbers");
    std::fs::create_dir(&app).unwrap();
    std::fs::create_dir(&dep).unwrap();
    std::fs::write(
        app.join("package.fl"),
        r#"pub const PACKAGE = {
            name: "app", version: "0.1.0", namespace: "sample", entry: "main.fl",
            dependencies: { numbers: { path: "../numbers" } },
        }"#,
    )
    .unwrap();
    std::fs::write(
        dep.join("package.fl"),
        r#"pub const PACKAGE = {
            name: "numbers", version: "0.1.0", namespace: "sample", entry: "lib.fl",
        }"#,
    )
    .unwrap();
    std::fs::write(
        app.join("main.fl"),
        "use numbers.answer;\npub fn main() -> i32 { answer() }\n",
    )
    .unwrap();
    let src = dep.join("lib.fl");
    let original = "pub fn answer() -> i32 { 11i32 }\n";
    std::fs::write(&src, original).unwrap();
    let draft = dir.join("draft.fl");
    std::fs::write(&draft, "pub fn answer() -> i32 { 23i32 }\n").unwrap();
    let overlay = format!("{}={}", src.display(), draft.display());
    let exe = dir.join("program");
    for (use_overlay, expected) in [(false, 11), (true, 23), (false, 11)] {
        let mut cmd = Command::new(luna_bin());
        cmd.arg("build")
            .arg(&app)
            .arg("--sysroot")
            .arg(sysroot_dir())
            .arg("--cache-dir")
            .arg(dir.join("cache"))
            .arg("-o")
            .arg(&exe);
        if use_overlay {
            cmd.arg("--overlay").arg(&overlay);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(Command::new(&exe).status().unwrap().code(), Some(expected));
        assert_eq!(std::fs::read_to_string(&src).unwrap(), original);
    }
}

#[test]
fn frontend_failures_produce_one_json_report_without_stderr() {
    let dir = fresh_temp_dir("frontend_reports");
    let src = dir.join("broken.fl");
    for (code, source) in [
        ("E1001", r#"fn greeting() -> str { "hello }"#),
        ("E2006", "fn f(a:bool, b:bool) -> bool { a && b }"),
        ("E3004", "const X: u32 = $missing(1u32);"),
        ("E4005", "fn f(carry:u32) -> u32 { carrx }"),
        ("E4007", "fn f() {} fn f() {}"),
        ("E5011", "fn add(x: i32, x: i32) -> i32 { x + x }"),
    ] {
        std::fs::write(&src, source).unwrap();
        let response = Command::new(luna_bin())
            .args([
                "check",
                "--format",
                "json",
                "--no-ansi",
                "-j",
                "2",
                "--cache-dir",
            ])
            .arg(dir.join("cache"))
            .arg(&src)
            .output()
            .unwrap();
        assert_eq!(response.status.code(), Some(1), "{code}");
        assert!(
            response.stderr.is_empty(),
            "{code}: {}",
            String::from_utf8_lossy(&response.stderr)
        );
        let output = String::from_utf8(response.stdout).unwrap();
        let report = JsonValue::parse(output.trim()).unwrap();
        assert_eq!(report.get_bool("ok"), Some(false));
        assert!(
            report
                .get_array("diagnostics")
                .unwrap()
                .iter()
                .any(|d| d.get_str("code") == Some(code)),
            "{output}"
        );
    }
}

#[test]
fn normal_form_mismatch_and_bodyless_lowering_have_distinct_diagnostics() {
    let dir = fresh_temp_dir("entry_and_types");
    let src = dir.join("entry.fl");
    let run = |args: &[&str]| {
        Command::new(luna_bin())
            .args(args)
            .arg(&src)
            .args(["--format", "json", "--no-ansi", "--cache-dir"])
            .arg(dir.join("cache"))
            .output()
            .unwrap()
    };
    for (source, code) in [
        (
            "pure comptime fn Id<T> -> Type { T } fn f(x: Id<u32>) -> u32 { x }",
            "E6001",
        ),
        (
            "pure comptime fn Id<T> -> Type { T } fn f(x: u32) -> Id<u32> { x }",
            "E6001",
        ),
        ("fn f(x: bool) -> u32 { x }", "E2202"),
    ] {
        std::fs::write(&src, source).unwrap();
        let result = run(&["check"]);
        assert_eq!(result.status.code(), Some(1));
        let json = JsonValue::parse(std::str::from_utf8(&result.stdout).unwrap()).unwrap();
        assert_eq!(
            json.get_array("diagnostics").unwrap()[0].get_str("code"),
            Some(code)
        );
    }
    std::fs::write(
        &src,
        "^attrs.abi(.c) pub fn calculate(value: i32) -> i32;\npub fn main() -> i32 { 1i32 }",
    )
    .unwrap();
    let check = run(&["check"]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stdout)
    );
    let dump = run(&["dump", "--emit", "iir", "--entry", "calculate"]);
    assert_eq!(dump.status.code(), Some(1));
    assert!(
        dump.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&dump.stderr)
    );
    let report = JsonValue::parse(std::str::from_utf8(&dump.stdout).unwrap()).unwrap();
    assert_eq!(report.get_str("command"), Some("dump"));
    assert_eq!(
        report.get_array("diagnostics").unwrap()[0].get_str("code"),
        Some("E8200")
    );
    let main = run(&["dump", "--emit", "iir", "--entry", "main"]);
    assert!(
        main.status.success(),
        "{}",
        String::from_utf8_lossy(&main.stdout)
    );
}
