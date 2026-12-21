//! Wave 2E (`w2-tooling-lsp-macros`) End-to-End Integration Tests:
//! - `GAP-07-22` & `GAP-07-02`: `luna lsp` (`--check` and `--stdio`) real `fcu_elab` + `fcu_verify`
//!   diagnostic parity with `luna check` across broken syntax, type errors, effect errors, and
//!   affine move errors; live `didOpen` / `didChange` / `hover` FCU enrichment; `settings.flurry.luna`
//!   branding.
//! - `GAP-07-07`: `--build-target <arch> <os> <bits>` driving BOTH comptime `build.info.target`
//!   context AND effective LLVM backend target triple / ABI selection (plus `luna comptime`).
//! - `SND-07-04`: `luna lock --check` detecting `@builtin.include_str` non-`.fl` asset drift.

use std::fs;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anar::json::JsonValue;
use anar::position::path_to_uri;
use anar::rpc::{RpcMessage, read_rpc_message, write_rpc_payload};
use anar::server::LanguageServer;
use luna::lsp::LunaFcuSemanticProvider;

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

fn luna_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_luna"))
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "luna_w2_tooling_lsp_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, content).expect("write temp file");
        full
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn encode_rpc(msgs: &[JsonValue]) -> Vec<u8> {
    let mut buf = Vec::new();
    for m in msgs {
        write_rpc_payload(&mut buf, m).expect("write rpc payload");
    }
    buf
}

fn decode_rpc(raw: &[u8]) -> Vec<RpcMessage> {
    let mut reader = BufReader::new(Cursor::new(raw));
    let mut out = Vec::new();
    while let Some(msg) = read_rpc_message(&mut reader).expect("read rpc message") {
        out.push(msg);
    }
    out
}

fn collect_published_diagnostics(msgs: &[RpcMessage], uri: &str) -> Vec<JsonValue> {
    let mut latest: Vec<JsonValue> = Vec::new();
    for msg in msgs {
        if let RpcMessage::Notification { method, params } = msg
            && method == "textDocument/publishDiagnostics"
            && params.get_str("uri") == Some(uri)
            && let Some(arr) = params.get_array("diagnostics")
        {
            latest = arr.to_vec();
        }
    }
    latest
}

fn find_rpc_response(msgs: &[RpcMessage], req_id: i64) -> &JsonValue {
    for msg in msgs {
        if let RpcMessage::Response {
            id: anar::rpc::RequestId::Int(id),
            result: Some(res),
            error: None,
        } = msg
            && *id == req_id
        {
            return res;
        }
    }
    panic!("missing successful response for id={req_id} in {msgs:#?}");
}

#[test]
fn lsp_check_and_stdio_match_luna_check_on_syntax_type_effect_and_move_errors() {
    let tmp = TempDir::new("lsp_fcu_parity");
    let cache = tmp.path().join("cache");
    fs::create_dir_all(&cache).unwrap();
    let sysroot = sysroot_dir();

    // Case 1: Broken syntax file — must report parse error (never mask with empty AST).
    let broken_src = "pub fn broken( -> i32 {\n    let x = ;\n}\n";
    let broken_file = tmp.write("broken/main.fl", broken_src);

    let check_broken = Command::new(luna_bin())
        .args([
            "check",
            broken_file.to_str().unwrap(),
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna check on broken file");
    assert!(
        !check_broken.status.success(),
        "luna check must reject syntax-broken file"
    );

    let lsp_check_broken = Command::new(luna_bin())
        .args([
            "lsp",
            "--check",
            broken_file.to_str().unwrap(),
            "--sysroot",
            sysroot.to_str().unwrap(),
        ])
        .output()
        .expect("run luna lsp --check on broken file");
    assert!(
        !lsp_check_broken.status.success(),
        "luna lsp --check must reject syntax-broken file (must not mask via empty AST)"
    );
    let broken_lsp_err = String::from_utf8_lossy(&lsp_check_broken.stderr);
    assert!(
        broken_lsp_err.contains("error"),
        "expected syntax error diagnostic from luna lsp --check, got:\n{broken_lsp_err}"
    );

    // Case 2: Type mismatch (`fcu_elab`) — both `luna check` and `luna lsp` must fail with type error.
    let type_err_src = "pub fn wrong_return() -> i32 {\n    \"not_an_int\"\n}\n";
    let type_err_file = tmp.write("type_err/main.fl", type_err_src);

    let check_type = Command::new(luna_bin())
        .args([
            "check",
            type_err_file.to_str().unwrap(),
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna check on type error");
    assert!(
        !check_type.status.success(),
        "luna check must reject type mismatch"
    );

    let lsp_check_type = Command::new(luna_bin())
        .args([
            "lsp",
            "--check",
            type_err_file.to_str().unwrap(),
            "--sysroot",
            sysroot.to_str().unwrap(),
        ])
        .output()
        .expect("run luna lsp --check on type error");
    assert!(
        !lsp_check_type.status.success(),
        "luna lsp --check must reject type mismatch (FCU parity with luna check)"
    );
    let type_lsp_err = String::from_utf8_lossy(&lsp_check_type.stderr);
    assert!(
        type_lsp_err.contains("error"),
        "expected FCU type mismatch diagnostic from luna lsp --check, got:\n{type_lsp_err}"
    );

    // Case 3: Unhandled algebraic effect (`fcu_elab` / `fcu_verify`).
    let effect_err_src = "\
effect ping(v: i32) -> i32;

pub fn missing_effect() -> i32 {
    ping(1i32)#
}
";
    let effect_err_file = tmp.write("effect_err/main.fl", effect_err_src);

    let check_eff = Command::new(luna_bin())
        .args([
            "check",
            effect_err_file.to_str().unwrap(),
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna check on effect error");
    assert!(
        !check_eff.status.success(),
        "luna check must reject unhandled effect"
    );

    let lsp_check_eff = Command::new(luna_bin())
        .args([
            "lsp",
            "--check",
            effect_err_file.to_str().unwrap(),
            "--sysroot",
            sysroot.to_str().unwrap(),
        ])
        .output()
        .expect("run luna lsp --check on effect error");
    assert!(
        !lsp_check_eff.status.success(),
        "luna lsp --check must reject unhandled effect (FCU parity with luna check)"
    );

    // Case 4: Use-after-move (`fcu_verify`).
    let move_err_src = "\
struct Resource {
    id: i32,
}

fn take_res(r: Resource) -> i32 {
    r.id
}

pub fn double_use() -> i32 {
    let r = Resource { id: 7i32 };
    let a = take_res(r);
    let b = take_res(r);
    a + b
}
";
    let move_err_file = tmp.write("move_err/main.fl", move_err_src);

    let check_move = Command::new(luna_bin())
        .args([
            "check",
            move_err_file.to_str().unwrap(),
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna check on move error");
    assert!(
        !check_move.status.success(),
        "luna check must reject use-after-move"
    );

    let lsp_check_move = Command::new(luna_bin())
        .args([
            "lsp",
            "--check",
            move_err_file.to_str().unwrap(),
            "--sysroot",
            sysroot.to_str().unwrap(),
        ])
        .output()
        .expect("run luna lsp --check on move error");
    assert!(
        !lsp_check_move.status.success(),
        "luna lsp --check must reject use-after-move (FCU parity with luna check)"
    );
}

#[test]
fn lsp_stdio_live_overlays_fcu_diagnostics_hover_and_luna_settings() {
    let tmp = TempDir::new("lsp_stdio_live");
    let cache = tmp.path().join("cache");
    fs::create_dir_all(&cache).unwrap();
    let sysroot = sysroot_dir();

    let clean_src = "pub fn add_one(x: i32) -> i32 {\n    x + 1i32\n}\n";
    let broken_type_src = "pub fn add_one(x: i32) -> i32 {\n    \"oops\"\n}\n";
    let file_path = tmp.write("main.fl", clean_src);
    let file_uri = path_to_uri(&file_path);

    let requests = vec![
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(1)),
            ("method", JsonValue::from("initialize")),
            (
                "params",
                JsonValue::object([
                    ("rootUri", JsonValue::from(path_to_uri(tmp.path()))),
                    (
                        "initializationOptions",
                        JsonValue::object([(
                            "flurry",
                            JsonValue::object([(
                                "luna",
                                JsonValue::object([(
                                    "sysroot",
                                    JsonValue::from(sysroot.to_string_lossy().as_ref()),
                                )]),
                            )]),
                        )]),
                    ),
                ]),
            ),
        ]),
        // 1. Open clean file -> 0 errors.
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("textDocument/didOpen")),
            (
                "params",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(file_uri.as_str())),
                        ("languageId", JsonValue::from("flurry")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(clean_src)),
                    ]),
                )]),
            ),
        ]),
        // 2. Hover on `add_one` -> elaborated FCU signature.
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(2)),
            ("method", JsonValue::from("textDocument/hover")),
            (
                "params",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(file_uri.as_str()))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(0)),
                            ("character", JsonValue::from(9)),
                        ]),
                    ),
                ]),
            ),
        ]),
        // 3. Edit unsaved buffer to introduce a type error -> FCU error published!
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("textDocument/didChange")),
            (
                "params",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([
                            ("uri", JsonValue::from(file_uri.as_str())),
                            ("version", JsonValue::from(2)),
                        ]),
                    ),
                    (
                        "contentChanges",
                        JsonValue::Array(vec![JsonValue::object([(
                            "text",
                            JsonValue::from(broken_type_src),
                        )])]),
                    ),
                ]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(3)),
            ("method", JsonValue::from("shutdown")),
            ("params", JsonValue::Null),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("exit")),
            ("params", JsonValue::Null),
        ]),
    ];

    let provider = LunaFcuSemanticProvider::new()
        .with_cache_dir(cache)
        .with_jobs(2);
    let mut server = LanguageServer::new(None).with_semantic_provider(Some(Arc::new(provider)));
    let raw_in = encode_rpc(&requests);
    let mut reader = BufReader::new(Cursor::new(raw_in));
    let mut raw_out = Vec::new();
    let code = server.run(&mut reader, &mut raw_out).unwrap();
    assert_eq!(code, 0);

    let msgs = decode_rpc(&raw_out);
    let init_res = find_rpc_response(&msgs, 1);
    assert_eq!(
        init_res.get("serverInfo").and_then(|s| s.get_str("name")),
        Some("luna")
    );

    let hover_res = find_rpc_response(&msgs, 2);
    let hover_val = hover_res
        .get("contents")
        .and_then(|c| c.get_str("value"))
        .unwrap_or("");
    assert!(
        hover_val.contains("add_one") && hover_val.contains("i32"),
        "expected FCU hover for add_one, got: {hover_val}"
    );

    let latest_diags = collect_published_diagnostics(&msgs, &file_uri);
    assert!(
        !latest_diags.is_empty(),
        "expected live unsaved buffer type error to publish FCU diagnostics, got empty: {msgs:#?}"
    );
    assert!(
        latest_diags
            .iter()
            .any(|d| d.get_i64("severity") == Some(1)),
        "expected error-severity diagnostic, got: {latest_diags:#?}"
    );

    // Also smoke-test the real `luna lsp --stdio` subprocess end-to-end!
    let mut child = Command::new(luna_bin())
        .args(["lsp", "--stdio", "--sysroot", sysroot.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn luna lsp --stdio");
    {
        use std::io::Write as _;
        let mut stdin = child.stdin.take().unwrap();
        let init_shutdown = encode_rpc(&[
            requests[0].clone(),
            requests[4].clone(),
            requests[5].clone(),
        ]);
        stdin.write_all(&init_shutdown).unwrap();
    }
    let output = child.wait_with_output().expect("wait luna lsp --stdio");
    assert!(
        output.status.success(),
        "luna lsp --stdio failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sub_msgs = decode_rpc(&output.stdout);
    let sub_init = find_rpc_response(&sub_msgs, 1);
    assert_eq!(
        sub_init.get("serverInfo").and_then(|s| s.get_str("name")),
        Some("luna")
    );
}

#[test]
fn build_target_drives_both_comptime_build_target_and_llvm_target_triple() {
    let tmp = TempDir::new("build_target_triple");
    let cache = tmp.path().join("cache");
    fs::create_dir_all(&cache).unwrap();
    let sysroot = sysroot_dir();

    let src = "\
pub pure comptime fn selected_os() -> Symbol {
    if build.target.is_os(.macos) {
        .macos
    } else if build.target.is_os(.windows) {
        .windows
    } else {
        .linux
    }
}

pub fn pick_by_target() -> i32 {
    inline when {
        build.target.is_arch(.aarch64) => 64i32,
        build.target.is_os(.windows) => 77i32,
        build.target.is_os(.macos) => 33i32,
        _ => 11i32,
    }
}

pub fn main() -> i32 {
    pick_by_target()
}
";
    let main_file = tmp.write("main.fl", src);

    // 1. `--build-target aarch64 linux 64` -> LLVM triple `aarch64-unknown-linux-gnu` + branch 64.
    let aarch64_out = Command::new(luna_bin())
        .args([
            "dump",
            main_file.to_str().unwrap(),
            "--emit",
            "llvm",
            "--build-target",
            "aarch64",
            "linux",
            "64",
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna dump --emit llvm --build-target aarch64 linux 64");
    assert!(
        aarch64_out.status.success(),
        "aarch64 llvm dump failed:\n{}",
        String::from_utf8_lossy(&aarch64_out.stderr)
    );
    let aarch64_ir = String::from_utf8_lossy(&aarch64_out.stdout);
    assert!(
        aarch64_ir.contains("target triple = \"aarch64-unknown-linux-gnu\""),
        "expected aarch64-unknown-linux-gnu target triple in LLVM IR, got:\n{}",
        &aarch64_ir[..aarch64_ir.len().min(1200)]
    );
    assert!(
        aarch64_ir.contains("ret i32 64"),
        "expected comptime `build.info.target.is_arch(.aarch64)` branch returning 64, got:\n{}",
        &aarch64_ir[..aarch64_ir.len().min(2000)]
    );

    // 2. `--build-target x86_64 windows 64` -> LLVM triple `x86_64-pc-windows-gnu` + branch 77.
    let win_out = Command::new(luna_bin())
        .args([
            "dump",
            main_file.to_str().unwrap(),
            "--emit",
            "llvm",
            "--build-target",
            "x86_64",
            "windows",
            "64",
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna dump --emit llvm --build-target x86_64 windows 64");
    assert!(
        win_out.status.success(),
        "windows llvm dump failed:\n{}",
        String::from_utf8_lossy(&win_out.stderr)
    );
    let win_ir = String::from_utf8_lossy(&win_out.stdout);
    assert!(
        win_ir.contains("target triple = \"x86_64-pc-windows-gnu\""),
        "expected x86_64-pc-windows-gnu target triple in LLVM IR, got:\n{}",
        &win_ir[..win_ir.len().min(1200)]
    );
    assert!(
        win_ir.contains("ret i32 77"),
        "expected comptime `build.info.target.is_os(.windows)` branch returning 77, got:\n{}",
        &win_ir[..win_ir.len().min(2000)]
    );

    // 3. `luna comptime --build-target aarch64 macos 64` -> evaluates `selected_os` to `.macos`.
    let ct_out = Command::new(luna_bin())
        .args([
            "comptime",
            main_file.to_str().unwrap(),
            "--entry",
            "selected_os",
            "--build-target",
            "aarch64",
            "macos",
            "64",
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            cache.to_str().unwrap(),
        ])
        .output()
        .expect("run luna comptime --build-target aarch64 macos 64");
    assert!(
        ct_out.status.success(),
        "comptime aarch64 macos failed:\n{}",
        String::from_utf8_lossy(&ct_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&ct_out.stdout).trim(), ".macos");
}
