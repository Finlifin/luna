//! End-to-end integration tests for `luna serve packages-v1`, `luna serve rpc`,
//! and `luna lsp` (LSP 3.17 capabilities backed by `LunaFcuSemanticProvider`).

mod common;

use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use anar::json::JsonValue;
use anar::position::path_to_uri;
use anar::rpc::read_rpc_message;
use anar::server::LanguageServer;
use common::{TempDir, shared_cache_dir};
use luna::lsp::LunaFcuSemanticProvider;
use luna::package_stream::encode_frame;

fn repo_library_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../library")
        .canonicalize()
        .expect("repo library dir")
}

fn lsp_frame(body: &str) -> Vec<u8> {
    format!("Content-Length: {}\r\n\r\n{}", body.len(), body).into_bytes()
}

fn read_all_lsp_messages(bytes: &[u8]) -> Vec<anar::rpc::RpcMessage> {
    let mut cur = Cursor::new(bytes);
    let mut out = Vec::new();
    while let Ok(Some(msg)) = read_rpc_message(&mut cur) {
        out.push(msg);
    }
    out
}

fn response_for_id(msgs: &[anar::rpc::RpcMessage], target_id: i64) -> Option<&JsonValue> {
    for m in msgs {
        if let anar::rpc::RpcMessage::Response {
            id: anar::rpc::RequestId::Int(id),
            result: Some(res),
            ..
        } = m
            && *id == target_id
        {
            return Some(res);
        }
    }
    None
}

#[test]
fn luna_serve_packages_v1_end_to_end_check_dump_and_lru_invalidation() {
    let tmp = TempDir::new("serve_packages_v1_e2e");
    let src = tmp.join("main.fl");
    fs::write(
        &src,
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\npub fn main() -> i32 { add(1i32, 2i32) }\n",
    )
    .unwrap();

    let sysroot = repo_library_dir();
    let cache = shared_cache_dir();

    let mut child = Command::new(env!("CARGO_BIN_EXE_luna"))
        .args(["serve", "packages-v1", "--cache-entries", "8"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn luna serve packages-v1");

    {
        let mut stdin = child.stdin.take().unwrap();
        // 1. Valid pure-FCU check
        let req1 = encode_frame(&[
            "check",
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            cache.to_str().unwrap(),
            "--jobs",
            "2",
            src.to_str().unwrap(),
        ]);
        stdin.write_all(&req1).unwrap();
        stdin.write_all(b"\n").unwrap();
        // 2. Identical check -> LRU hit `(reused true)`
        stdin.write_all(&req1).unwrap();
        stdin.write_all(b"\n").unwrap();
        // 3. Invalid request -> `(exit-code 2)` without terminating stream
        stdin.write_all(b"zz\n").unwrap();
        // 4. HIR dump with `--with-inputs`
        let req4 = encode_frame(&["--emit", "hir", "--with-inputs", src.to_str().unwrap()]);
        stdin.write_all(&req4).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "serve packages-v1 failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 4, "expected 4 responses, got:\n{stdout}");

    assert!(
        lines[0].contains("(sequence 1)")
            && lines[0].contains("(exit-code 0)")
            && lines[0].contains("(reused false)"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains("(sequence 2)")
            && lines[1].contains("(exit-code 0)")
            && lines[1].contains("(reused true)"),
        "{}",
        lines[1]
    );
    assert!(
        lines[2].contains("(sequence 3)") && lines[2].contains("(exit-code 2)"),
        "{}",
        lines[2]
    );
    assert!(
        lines[3].contains("(sequence 4)")
            && lines[3].contains("(exit-code 0)")
            && lines[3].contains("(compilation-result (version 1)"),
        "{}",
        lines[3]
    );
}

#[test]
fn luna_serve_rpc_end_to_end_check_overlays_cache_query_and_shutdown() {
    let tmp = TempDir::new("serve_rpc_e2e");
    let src = tmp.join("main.fl");
    fs::write(
        &src,
        "pub struct Counter { value: i32 }\npub fn inc(c: Counter) -> i32 { c.value + 1i32 }\npub fn main() -> i32 { inc(Counter { value: 41i32 }) }\n",
    )
    .unwrap();

    let sysroot = repo_library_dir();
    let cache = shared_cache_dir();

    let mut child = Command::new(env!("CARGO_BIN_EXE_luna"))
        .args([
            "serve",
            "rpc",
            "--workspace",
            tmp.as_path().to_str().unwrap(),
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--cache-dir",
            cache.to_str().unwrap(),
            "--cache-entries",
            "16",
            "--jobs",
            "2",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn luna serve rpc");

    let src_str = src.to_string_lossy().replace('\\', "\\\\");
    {
        let mut stdin = child.stdin.take().unwrap();
        let reqs = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_owned(),
            // 2. FCU check (cold LRU miss -> ok)
            format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"compiler/check","params":{{"path":"{src_str}"}}}}"#
            ),
            // 3. Same check -> LRU cache hit (`reused: true`)
            format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"compiler/check","params":{{"path":"{src_str}"}}}}"#
            ),
            // 4. Speculative overlay introducing a type error (disk untouched!)
            format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"compiler/check","params":{{"path":"{src_str}","overlays":{{"{src_str}":"pub fn main() -> i32 {{ true }}\n"}}}}}}"#
            ),
            // 5. Outline
            format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"compiler/outline","params":{{"path":"{src_str}","format":"flurry"}}}}"#
            ),
            // 6. Query symbol
            format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"compiler/query","params":{{"kind":"symbol","pattern":"Counter","path":"{src_str}"}}}}"#
            ),
            // 7. Stats
            r#"{"jsonrpc":"2.0","id":7,"method":"stats","params":{}}"#.to_owned(),
            // 8. Shutdown
            r#"{"jsonrpc":"2.0","id":8,"method":"shutdown","params":{}}"#.to_owned(),
        ];
        // Mix Content-Length framing (first request) and NDJSON (remaining requests)!
        stdin.write_all(&lsp_frame(&reqs[0])).unwrap();
        for req in &reqs[1..] {
            stdin.write_all(req.as_bytes()).unwrap();
            stdin.write_all(b"\n").unwrap();
        }
        stdin.flush().unwrap();
    }

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "serve rpc failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let resps: Vec<JsonValue> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| JsonValue::parse(l).expect("valid JSON response line"))
        .collect();
    assert_eq!(resps.len(), 8, "expected 8 RPC responses, got:\n{stdout}");

    assert_eq!(
        resps[0]
            .get("result")
            .and_then(|r| r.get_str("protocolVersion")),
        Some("luna-serve-rpc/1")
    );
    assert_eq!(
        resps[1].get("result").and_then(|r| r.get_bool("ok")),
        Some(true)
    );
    assert_eq!(
        resps[1].get("result").and_then(|r| r.get_bool("reused")),
        Some(false)
    );
    assert_eq!(
        resps[2].get("result").and_then(|r| r.get_bool("ok")),
        Some(true)
    );
    assert_eq!(
        resps[2].get("result").and_then(|r| r.get_bool("reused")),
        Some(true)
    );
    assert_eq!(
        resps[3].get("result").and_then(|r| r.get_bool("ok")),
        Some(false)
    );
    assert!(
        resps[4]
            .get("result")
            .and_then(|r| r.get_str("outline"))
            .is_some_and(|s| s.contains("struct Counter") && s.contains("fn inc")),
        "unexpected outline: {:?}",
        resps[4]
    );
    assert!(
        resps[5]
            .get("result")
            .and_then(|r| r.get_array("symbols"))
            .is_some_and(|arr| !arr.is_empty()),
        "expected Counter symbol match: {:?}",
        resps[5]
    );
    assert!(
        resps[6]
            .get("result")
            .and_then(|r| r.get_i64("cache_hits"))
            .unwrap_or(0)
            >= 1
    );
    assert_eq!(
        resps[7].get("result").and_then(|r| r.get_bool("ok")),
        Some(true)
    );
}

#[test]
fn luna_lsp_fcu_317_features_inlay_type_def_impl_code_action_selection_and_pull_diag() {
    let tmp = TempDir::new("luna_lsp_317_e2e");
    let src_path = tmp.join("main.fl");
    let src = "\
pub trait Summable {
    fn sum(self) -> i32;
}

pub struct Point {
    x: i32,
    y: i32,
}

impl Summable for Point {
    fn sum(self) -> i32 {
        self.x + self.y
    }
}

pub fn demo() -> i32 {
    let pt = Point { x: 10i32, y: 32i32 };
    let total = pt.sum();
    total
}

pub fn main() -> i32 {
    demo()
}
";
    fs::write(&src_path, src).unwrap();

    let uri = path_to_uri(&src_path);
    let root_uri = path_to_uri(tmp.as_path());
    let sysroot = repo_library_dir();
    let provider = Arc::new(
        LunaFcuSemanticProvider::new()
            .with_cache_dir(shared_cache_dir().to_path_buf())
            .with_jobs(2),
    );

    let mut input = Vec::new();
    // 1. initialize
    input.extend_from_slice(&lsp_frame(&format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"rootUri":"{root_uri}","capabilities":{{}}}}}}"#
    )));
    input.extend_from_slice(&lsp_frame(
        r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#,
    ));
    // 2. didOpen
    let escaped_src = JsonValue::from(src).to_json_string();
    input.extend_from_slice(&lsp_frame(&format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":"{uri}","languageId":"flurry","version":1,"text":{escaped_src}}}}}}}"#
    )));
    // 3. textDocument/inlayHint across whole file
    input.extend_from_slice(&lsp_frame(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"textDocument/inlayHint","params":{{"textDocument":{{"uri":"{uri}"}},"range":{{"start":{{"line":0,"character":0}},"end":{{"line":30,"character":0}}}}}}}}"#
    )));
    // 4. textDocument/typeDefinition on `pt` (line 16, col 9)
    input.extend_from_slice(&lsp_frame(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"textDocument/typeDefinition","params":{{"textDocument":{{"uri":"{uri}"}},"position":{{"line":16,"character":9}}}}}}"#
    )));
    // 5. textDocument/implementation on `Summable` (line 0, col 11)
    input.extend_from_slice(&lsp_frame(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"textDocument/implementation","params":{{"textDocument":{{"uri":"{uri}"}},"position":{{"line":0,"character":11}}}}}}"#
    )));
    // 6. textDocument/selectionRange on `total` (line 17, col 9)
    input.extend_from_slice(&lsp_frame(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"textDocument/selectionRange","params":{{"textDocument":{{"uri":"{uri}"}},"positions":[{{"line":17,"character":9}}]}}}}"#
    )));
    // 7. textDocument/diagnostic (clean buffer -> empty items)
    input.extend_from_slice(&lsp_frame(&format!(
        r#"{{"jsonrpc":"2.0","id":6,"method":"textDocument/diagnostic","params":{{"textDocument":{{"uri":"{uri}"}}}}}}"#
    )));
    // 8. didChange introducing a real FCU type error (`return true` in `i32` fn) + pull diagnostic
    let broken_src = src.replace("    total\n", "    true\n");
    let escaped_broken = JsonValue::from(broken_src.as_str()).to_json_string();
    input.extend_from_slice(&lsp_frame(&format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/didChange","params":{{"textDocument":{{"uri":"{uri}","version":2}},"contentChanges":[{{"text":{escaped_broken}}}]}}}}"#
    )));
    input.extend_from_slice(&lsp_frame(&format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"textDocument/diagnostic","params":{{"textDocument":{{"uri":"{uri}"}}}}}}"#
    )));
    // 9. textDocument/codeAction with an unresolved symbol diagnostic (Vec -> auto-import!)
    input.extend_from_slice(&lsp_frame(&format!(
        r#"{{"jsonrpc":"2.0","id":8,"method":"textDocument/codeAction","params":{{"textDocument":{{"uri":"{uri}"}},"range":{{"start":{{"line":16,"character":0}},"end":{{"line":18,"character":0}}}},"context":{{"diagnostics":[{{"range":{{"start":{{"line":16,"character":4}},"end":{{"line":16,"character":7}}}},"severity":1,"message":"unresolved identifier `Vec`"}}],"only":["quickfix"]}}}}}}"#
    )));
    // 10. shutdown + exit
    input.extend_from_slice(&lsp_frame(
        r#"{"jsonrpc":"2.0","id":9,"method":"shutdown","params":null}"#,
    ));
    input.extend_from_slice(&lsp_frame(
        r#"{"jsonrpc":"2.0","method":"exit","params":null}"#,
    ));

    let mut out = Vec::new();
    let mut server = LanguageServer::new(Some(sysroot)).with_semantic_provider(Some(provider));
    let exit_code = server.run(&mut Cursor::new(input), &mut out).unwrap();
    assert_eq!(exit_code, 0);

    let msgs = read_all_lsp_messages(&out);

    // Verify capabilities advertised in `initialize`
    let init = response_for_id(&msgs, 1).expect("initialize response");
    let caps = init.get("capabilities").expect("capabilities");
    assert_eq!(caps.get_bool("typeDefinitionProvider"), Some(true));
    assert_eq!(caps.get_bool("implementationProvider"), Some(true));
    assert_eq!(caps.get_bool("inlayHintProvider"), Some(true));
    assert_eq!(caps.get_bool("selectionRangeProvider"), Some(true));
    assert!(caps.get("codeActionProvider").is_some());
    assert!(caps.get("diagnosticProvider").is_some());

    // Verify FCU-backed inlay hints (`pt: Point` and `total: i32`)
    let hints = response_for_id(&msgs, 2)
        .and_then(JsonValue::as_array)
        .expect("inlayHint array");
    let labels: Vec<&str> = hints.iter().filter_map(|h| h.get_str("label")).collect();
    assert!(
        labels.iter().any(|l| l.contains("Point")),
        "expected Point inlay hint, got: {labels:?}"
    );
    assert!(
        labels.iter().any(|l| l.contains("i32")),
        "expected FCU-inferred i32 inlay hint for `total`, got: {labels:?}"
    );

    // Verify `textDocument/typeDefinition` jumps from `pt` to `struct Point` (line 4)
    let ty_defs = response_for_id(&msgs, 3)
        .and_then(JsonValue::as_array)
        .expect("typeDefinition array");
    assert!(
        ty_defs.iter().any(|loc| {
            loc.get("range")
                .and_then(|r| r.get("start"))
                .and_then(|s| s.get_i64("line"))
                == Some(4)
        }),
        "expected typeDefinition on line 4 (struct Point), got: {ty_defs:?}"
    );

    // Verify `textDocument/implementation` jumps from `trait Summable` to `impl Summable for Point` (line 9)
    let impls = response_for_id(&msgs, 4)
        .and_then(JsonValue::as_array)
        .expect("implementation array");
    assert!(
        impls.iter().any(|loc| {
            loc.get("range")
                .and_then(|r| r.get("start"))
                .and_then(|s| s.get_i64("line"))
                == Some(9)
        }),
        "expected implementation on line 9 (impl Summable for Point), got: {impls:?}"
    );

    // Verify `textDocument/selectionRange` returns nested parent chain
    let sel = response_for_id(&msgs, 5)
        .and_then(JsonValue::as_array)
        .expect("selectionRange array");
    assert_eq!(sel.len(), 1);
    assert!(
        sel[0].get("parent").is_some(),
        "expected nested selectionRange parent"
    );

    // Verify `textDocument/diagnostic` clean -> broken transition catches FCU type mismatch
    let diag_clean = response_for_id(&msgs, 6).expect("clean pull diag");
    assert_eq!(diag_clean.get_str("kind"), Some("full"));
    assert_eq!(
        diag_clean.get_array("items").map(|a| a.len()),
        Some(0),
        "expected 0 diagnostics on clean file, got: {diag_clean:?}"
    );
    let diag_broken = response_for_id(&msgs, 7).expect("broken pull diag");
    assert!(
        diag_broken
            .get_array("items")
            .is_some_and(|items| !items.is_empty()),
        "expected FCU type error diagnostic after didChange, got: {diag_broken:?}"
    );

    // Verify `textDocument/codeAction` offers auto-import quickfix for `Vec`
    let actions = response_for_id(&msgs, 8)
        .and_then(JsonValue::as_array)
        .expect("codeAction array");
    assert!(
        actions.iter().any(|a| {
            a.get_str("kind") == Some("quickfix")
                && a.get_str("title")
                    .is_some_and(|t| t.contains("Import") && t.contains("Vec"))
        }),
        "expected Vec auto-import quickfix, got: {actions:?}"
    );
}

#[test]
fn luna_lsp_cli_check_accepts_cache_dir_and_jobs() {
    let tmp = TempDir::new("luna_lsp_cli_flags");
    let src = tmp.join("main.fl");
    fs::write(&src, "pub fn main() -> i32 { 0i32 }\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_luna"))
        .args([
            "lsp",
            "--check",
            src.to_str().unwrap(),
            "--sysroot",
            repo_library_dir().to_str().unwrap(),
            "--cache-dir",
            shared_cache_dir().to_str().unwrap(),
            "--jobs",
            "2",
        ])
        .output()
        .expect("run luna lsp --check");
    assert!(
        output.status.success(),
        "luna lsp --check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn literal_suffix_navigation_uses_the_selected_impl() {
    use anar::analysis::WorkspaceAnalyzer;
    use anar::position::LspPosition;

    let tmp = TempDir::new("literal_navigation");
    let path = tmp.join("main.fl");
    fs::write(&path, "").unwrap();
    let src = "pub struct Size { n: i32 }
impl LiteralInto<.px, Size> for Integer {
    pure fn literal_into(comptime value: Integer) -> Size { Size { n: 1i32 } }
}
impl LiteralInto<.px, Size> for Float {
    pure fn literal_into(comptime value: Float) -> Size { Size { n: 2i32 } }
}
pub fn demo() -> Size { let a = 12px; 1.5px }
pure comptime fn initial() -> i32 { 3i32 }
";
    let mut analyzer = WorkspaceAnalyzer::new(Some(repo_library_dir()));
    analyzer.set_semantic_provider(Some(Arc::new(
        LunaFcuSemanticProvider::new().with_cache_dir(shared_cache_dir().to_path_buf()),
    )));
    analyzer.open_document(&path_to_uri(&path), 1, src.to_owned());
    let diagnostics = analyzer.diagnostics_for(&path);
    let line = src.lines().nth(7).unwrap();
    let literals = repo_library_dir().join("builtin/numeric/literals.fl");
    let builtin_src = fs::read_to_string(&literals).unwrap();
    for (row, header) in [
        (2, "impl LiteralInto<.i32, i32> for Integer {"),
        (
            8,
            "comptime impl ComptimeLiteralInto<.i32, i32> for Integer {",
        ),
    ] {
        let column = src.lines().nth(row).unwrap().rfind("i32").unwrap();
        let pos = LspPosition::new(row as u32, column as u32);
        let builtin = analyzer.goto_definition(&path, pos);
        assert_eq!(builtin.len(), 1, "{builtin:?} {diagnostics:?}");
        assert_eq!(
            builtin[0].get_str("uri"),
            Some(path_to_uri(&literals).as_str())
        );
        let target = builtin[0]
            .get("range")
            .unwrap()
            .get("start")
            .unwrap()
            .get_i64("line")
            .unwrap();
        assert_eq!(builtin_src.lines().nth(target as usize), Some(header));
    }
    let impls = analyzer.implementations(&path, LspPosition::new(1, 8));
    for (header, expected) in [
        ("impl LiteralInto<.i32", true),
        ("comptime impl ComptimeLiteralInto<.i32", false),
    ] {
        let row = builtin_src
            .lines()
            .position(|l| l.starts_with(header))
            .unwrap();
        assert_eq!(
            impls.iter().any(
                |loc| loc.get_str("uri") == Some(path_to_uri(&literals).as_str())
                    && loc
                        .get("range")
                        .unwrap()
                        .get("start")
                        .unwrap()
                        .get_i64("line")
                        == Some(row as i64)
            ),
            expected,
            "wrong implementation set for LiteralInto at {header}"
        );
    }
    for (column, expected) in [
        (line.find("px").unwrap(), 1),
        (line.rfind("px").unwrap(), 4),
    ] {
        let pos = LspPosition::new(7, column as u32 + 1);
        for locations in [
            analyzer.goto_definition(&path, pos),
            analyzer.implementations(&path, pos),
        ] {
            assert_eq!(locations.len(), 1, "{locations:?} {diagnostics:?}");
            assert_eq!(
                locations[0].get_str("uri"),
                Some(path_to_uri(&path).as_str())
            );
            assert_eq!(
                locations[0]
                    .get("range")
                    .unwrap()
                    .get("start")
                    .unwrap()
                    .get_i64("line"),
                Some(expected)
            );
        }
    }
    assert!(
        analyzer
            .implementations(&path, LspPosition::new(7, line.find(";").unwrap() as u32))
            .is_empty()
    );
}

#[test]
fn literal_suffix_navigation_across_cached_demo_dependencies() {
    use anar::analysis::WorkspaceAnalyzer;
    use anar::position::LineIndex;

    let root = repo_library_dir().parent().unwrap().to_owned();
    let geometry = root.join("packages/silver_layout/src/geometry.fl");
    let geometry_src = fs::read_to_string(&geometry).unwrap();
    let uri = path_to_uri(&geometry);
    let mut analyzer = WorkspaceAnalyzer::new(Some(repo_library_dir()));
    analyzer.set_semantic_provider(Some(Arc::new(
        LunaFcuSemanticProvider::new().with_cache_dir(shared_cache_dir().to_path_buf()),
    )));

    // Both demos import silver_layout transitively through silver_gui. Opening
    // the second package exercises the already cached dependency on a cold run.
    for (file, suffixes) in [
        ("calculator/src/layout/mod.fl", &["px"][..]),
        ("calculator/src/keys.fl", &["px"][..]),
        ("csv_editor/src/editor/layout.fl", &["px", "pct"][..]),
    ] {
        let path = root.join("demos/silver").join(file);
        let src = fs::read_to_string(&path).unwrap();
        analyzer.open_document(&path_to_uri(&path), 1, src.clone());
        let lines = LineIndex::new(&src);
        for &suffix in suffixes {
            let header = format!("impl LiteralInto<.{suffix}, Dimension> for Integer {{");
            let row = geometry_src
                .lines()
                .position(|line| line == header)
                .unwrap();
            let mut checked = 0;
            for (offset, _) in src.match_indices(suffix) {
                if !src[..offset].ends_with(|c: char| c.is_ascii_digit()) {
                    continue;
                }
                let pos = lines.offset_to_position(&src, offset);
                for locations in [
                    analyzer.goto_definition(&path, pos),
                    analyzer.implementations(&path, pos),
                ] {
                    assert_eq!(locations.len(), 1, "{file} {pos:?} {locations:?}");
                    let loc = &locations[0];
                    assert_eq!(loc.get_str("uri"), Some(uri.as_str()), "{file} {pos:?}");
                    let line = loc
                        .get("range")
                        .unwrap()
                        .get("start")
                        .unwrap()
                        .get_i64("line");
                    assert_eq!(line, Some(row as i64), "{file} {pos:?}");
                }
                checked += 1;
            }
            assert!(checked > 0, "missing {suffix} literals in {file}");
        }
    }
}

#[test]
fn serve_check_overlays_preserve_monorepo_dependencies() {
    let sysroot = repo_library_dir();
    let root = sysroot.parent().unwrap();
    let entry = "packages/toml_cfg/src/lib.fl";
    let original = fs::read_to_string(root.join(entry)).unwrap();
    let mut server = luna::serve_rpc::ServeRpcServer::new(
        root.to_owned(),
        Some(sysroot.clone()),
        Some(shared_cache_dir().clone()),
        4,
        Some(2),
    );
    let mut input =
        String::from("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n");
    for (id, value) in [(2, "true"), (3, "1i32")] {
        let text = JsonValue::from(format!(
            "{original}\npub fn overlay_probe() -> i32 {{ {value} }}\n"
        ));
        input.push_str(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"compiler/check","params":{{"path":"packages/toml_cfg","overlays":{{"{entry}":{text}}}}}}}"#
        ));
        input.push('\n');
    }
    input.push_str("{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"shutdown\"}\n");
    let mut output = Vec::new();
    server.run(&mut Cursor::new(input), &mut output).unwrap();
    let responses: Vec<_> = std::str::from_utf8(&output)
        .unwrap()
        .lines()
        .map(|line| JsonValue::parse(line).unwrap())
        .collect();
    assert_eq!(fs::read_to_string(root.join(entry)).unwrap(), original);
    for (response, ok) in [(&responses[1], false), (&responses[2], true)] {
        let result = response
            .get("result")
            .unwrap_or_else(|| panic!("{response}"));
        assert_eq!(result.get_bool("ok"), Some(ok), "{response}");
        assert_eq!(
            result.get_str("entry_path"),
            root.join("packages/toml_cfg").to_str()
        );
        assert!(
            !response.to_string().contains("luna-overlay-"),
            "{response}"
        );
    }
}

#[test]
fn overlay_mirrors_transitive_paths_from_unsaved_manifests_only() {
    use luna::agent::overlay::{FileOverlays, materialize_overlay_workspace};

    let tmp = TempDir::new("overlay_graph");
    for name in ["apps/main", "libs/middle", "libs/leaf", "unrelated"] {
        fs::create_dir_all(tmp.join(name).join("src")).unwrap();
        fs::write(tmp.join(name).join("src/lib.fl"), "-- disk").unwrap();
    }
    let manifest = |name: &str, deps: &str| {
        format!(
            "pub const PACKAGE = {{ name: \"{name}\", version: \"0.1.0\", entry: \"src/lib.fl\", dependencies: {{ {deps} }} }}"
        )
    };
    let app = tmp.join("apps/main");
    let original = manifest("main", "");
    fs::write(app.join("package.fl"), &original).unwrap();
    fs::write(
        tmp.join("libs/middle/package.fl"),
        manifest("middle", r#"leaf: { path: "../leaf" }"#),
    )
    .unwrap();
    let leaf = tmp.join("libs/leaf/src/lib.fl");
    let mut overlays = FileOverlays::new();
    overlays.insert(
        app.join("package.fl"),
        manifest("main", r#"middle: { path: "../../libs/middle" }"#),
    );
    overlays.insert(&leaf, "-- memory".to_owned());
    overlays.insert(tmp.join("unrelated/src/lib.fl"), "-- ignored".to_owned());
    let mat = materialize_overlay_workspace(&app.join("src/lib.fl"), &overlays).unwrap();
    let dir = mat.temp_root().unwrap();
    let mirrored = dir.join("libs/leaf/src/lib.fl");
    assert_eq!(fs::read_to_string(&mirrored).unwrap(), "-- memory");
    assert_eq!(mat.map_back_path(&mirrored), leaf.canonicalize().unwrap());
    assert_eq!(fs::read_to_string(&leaf).unwrap(), "-- disk");
    assert_eq!(
        fs::read_to_string(app.join("package.fl")).unwrap(),
        original
    );
    assert!(!dir.join("unrelated").exists());
    let graph =
        pkg_manifest::manifest::resolve_graph_for_input(&mat.effective_entry, &Default::default())
            .unwrap()
            .unwrap();
    assert_eq!(graph.nodes.len(), 3);
}
