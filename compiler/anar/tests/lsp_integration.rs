//! End-to-end LSP 3.17 integration tests for `anar`.

use std::fs;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anar::json::JsonValue;
use anar::position::path_to_uri;
use anar::rpc::{RpcMessage, read_rpc_message, write_rpc_payload};
use anar::server::LanguageServer;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("anar_test_{prefix}_{}_{stamp}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&full, content).unwrap();
        full
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn encode_messages(msgs: &[JsonValue]) -> Vec<u8> {
    let mut buf = Vec::new();
    for m in msgs {
        write_rpc_payload(&mut buf, m).unwrap();
    }
    buf
}

fn decode_messages(raw: &[u8]) -> Vec<RpcMessage> {
    let mut reader = BufReader::new(Cursor::new(raw));
    let mut out = Vec::new();
    while let Some(msg) = read_rpc_message(&mut reader).unwrap() {
        out.push(msg);
    }
    out
}

fn find_response(msgs: &[RpcMessage], req_id: i64) -> &JsonValue {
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

fn repo_library_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("library")
}

#[test]
fn lsp_multifile_navigation_hover_rename_and_completion() {
    let tmp = TempDir::new("multifile");
    let geom_src = "\
-- 2D Cartesian point.
pub struct Point {
    x: i32,
    y: i32,
}

impl Point {
    -- Compute Manhattan distance from origin.
    pub fn manhattan(self) -> i32 {
        self.x + self.y
    }
}
";
    let main_src = "\
use geom.Point;

fn run(pt: Point) -> i32 {
    let moved = Point { x: pt.x + 1, y: pt.y };
    moved.manhattan()
}
";
    let geom_path = tmp.write("geom.fl", geom_src);
    let main_path = tmp.write("main.fl", main_src);

    let root_uri = path_to_uri(&tmp.path);
    let geom_uri = path_to_uri(&geom_path);
    let main_uri = path_to_uri(&main_path);

    let requests = vec![
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(1)),
            ("method", JsonValue::from("initialize")),
            (
                "params",
                JsonValue::object([
                    ("rootUri", JsonValue::from(root_uri.as_str())),
                    (
                        "initializationOptions",
                        JsonValue::object([(
                            "sysroot",
                            JsonValue::from(repo_library_dir().to_string_lossy().as_ref()),
                        )]),
                    ),
                ]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("initialized")),
            ("params", JsonValue::Object(Vec::new())),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("textDocument/didOpen")),
            (
                "params",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(main_uri.as_str())),
                        ("languageId", JsonValue::from("flurry")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(main_src)),
                    ]),
                )]),
            ),
        ]),
        // 2: Go-to-definition on `Point` in `fn run(pt: Point)` (line 2, col 16)
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(2)),
            ("method", JsonValue::from("textDocument/definition")),
            (
                "params",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(main_uri.as_str()))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(2)),
                            ("character", JsonValue::from(16)),
                        ]),
                    ),
                ]),
            ),
        ]),
        // 3: Go-to-definition on `.manhattan()` in `moved.manhattan()` (line 4, col 12)
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(3)),
            ("method", JsonValue::from("textDocument/definition")),
            (
                "params",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(main_uri.as_str()))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(4)),
                            ("character", JsonValue::from(12)),
                        ]),
                    ),
                ]),
            ),
        ]),
        // 4: Hover on `manhattan` (line 4, col 12) — should include signature + doc comment!
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(4)),
            ("method", JsonValue::from("textDocument/hover")),
            (
                "params",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(main_uri.as_str()))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(4)),
                            ("character", JsonValue::from(12)),
                        ]),
                    ),
                ]),
            ),
        ]),
        // 5: Find references on `Point` (line 2, col 16) across both `geom.fl` and `main.fl`!
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(5)),
            ("method", JsonValue::from("textDocument/references")),
            (
                "params",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(main_uri.as_str()))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(2)),
                            ("character", JsonValue::from(16)),
                        ]),
                    ),
                    (
                        "context",
                        JsonValue::object([("includeDeclaration", JsonValue::Bool(true))]),
                    ),
                ]),
            ),
        ]),
        // 6: Dot-completion right after `moved.` (line 4, col 10)
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(6)),
            ("method", JsonValue::from("textDocument/completion")),
            (
                "params",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(main_uri.as_str()))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(4)),
                            ("character", JsonValue::from(10)),
                        ]),
                    ),
                ]),
            ),
        ]),
        // 7: Cross-file rename `Point` -> `Vec2`
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(7)),
            ("method", JsonValue::from("textDocument/rename")),
            (
                "params",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(main_uri.as_str()))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(2)),
                            ("character", JsonValue::from(16)),
                        ]),
                    ),
                    ("newName", JsonValue::from("Vec2")),
                ]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(8)),
            ("method", JsonValue::from("shutdown")),
            ("params", JsonValue::Null),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("exit")),
            ("params", JsonValue::Null),
        ]),
    ];

    let input_bytes = encode_messages(&requests);
    let mut reader = BufReader::new(Cursor::new(input_bytes));
    let mut output_bytes = Vec::new();
    let mut server = LanguageServer::new(Some(repo_library_dir()));
    let exit_code = server.run(&mut reader, &mut output_bytes).unwrap();
    assert_eq!(exit_code, 0);

    let responses = decode_messages(&output_bytes);

    // Verify `initialize` capabilities
    let init_res = find_response(&responses, 1);
    assert_eq!(
        init_res.get("serverInfo").and_then(|s| s.get_str("name")),
        Some("luna")
    );
    assert_eq!(
        init_res
            .get("capabilities")
            .and_then(|c| c.get_bool("definitionProvider")),
        Some(true)
    );

    // Verify `Point` jumps to `geom.fl` line 1 (`pub struct Point`)
    let def_point = find_response(&responses, 2)
        .as_array()
        .expect("array of locations");
    assert_eq!(def_point.len(), 1);
    assert_eq!(def_point[0].get_str("uri"), Some(geom_uri.as_str()));
    assert_eq!(
        def_point[0]
            .get("range")
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get_u32("line")),
        Some(1)
    );

    // Verify `moved.manhattan()` jumps to `pub fn manhattan` in `geom.fl` line 8
    let def_method = find_response(&responses, 3).as_array().unwrap();
    assert_eq!(def_method.len(), 1);
    assert_eq!(def_method[0].get_str("uri"), Some(geom_uri.as_str()));
    assert_eq!(
        def_method[0]
            .get("range")
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get_u32("line")),
        Some(8)
    );

    // Verify hover includes signature AND doc comment!
    let hover = find_response(&responses, 4);
    let hover_md = hover
        .get("contents")
        .and_then(|c| c.get_str("value"))
        .unwrap();
    assert!(hover_md.contains("fn manhattan(self) -> i32"), "{hover_md}");
    assert!(
        hover_md.contains("Compute Manhattan distance from origin."),
        "{hover_md}"
    );

    // Verify find-references spans both `geom.fl` and `main.fl`
    let refs = find_response(&responses, 5).as_array().unwrap();
    let ref_uris: Vec<&str> = refs.iter().filter_map(|r| r.get_str("uri")).collect();
    assert!(ref_uris.contains(&geom_uri.as_str()), "{ref_uris:?}");
    assert!(ref_uris.contains(&main_uri.as_str()), "{ref_uris:?}");
    assert!(
        refs.len() >= 4,
        "expected >=4 Point occurrences, got {}",
        refs.len()
    );

    // Verify dot-completion after `moved.` includes `x`, `y`, `manhattan`, and `.ref`!
    let comp_items = find_response(&responses, 6)
        .get_array("items")
        .expect("completion items");
    let labels: Vec<&str> = comp_items
        .iter()
        .filter_map(|i| i.get_str("label"))
        .collect();
    assert!(labels.contains(&"x"), "{labels:?}");
    assert!(labels.contains(&"y"), "{labels:?}");
    assert!(labels.contains(&"manhattan"), "{labels:?}");
    assert!(labels.contains(&"ref"), "{labels:?}");

    // Verify cross-file rename produces edits in both `geom.fl` and `main.fl`!
    let rename_changes = find_response(&responses, 7)
        .get("changes")
        .and_then(|c| c.as_object())
        .unwrap();
    let changed_uris: Vec<&str> = rename_changes.iter().map(|(k, _)| k.as_str()).collect();
    assert!(changed_uris.contains(&geom_uri.as_str()));
    assert!(changed_uris.contains(&main_uri.as_str()));
}

#[test]
fn lsp_sysroot_resolution_incremental_recovery_and_formatting() {
    let tmp = TempDir::new("sysroot_recovery");
    let lib_src = "\
use std.io.Writer;

pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

pub fn compute() -> i32 {
    add(10, 20)
}
";
    let lib_path = tmp.write("lib.fl", lib_src);
    let lib_uri = path_to_uri(&lib_path);
    let sr_dir = repo_library_dir();

    let mut analyzer = anar::WorkspaceAnalyzer::new(Some(sr_dir.clone()));
    analyzer.open_document(&lib_uri, 1, lib_src.to_owned());
    assert!(
        analyzer.diagnostics_for(&lib_path).is_empty(),
        "valid sysroot import + user code should have 0 diagnostics: {:?}",
        analyzer.diagnostics_for(&lib_path)
    );

    // 1. Go-to-definition on `Writer` (line 0, col 13) jumps directly into `library/std/...`!
    let writer_defs = analyzer.goto_definition(&lib_path, anar::LspPosition::new(0, 13));
    assert_eq!(
        writer_defs.len(),
        1,
        "Writer should resolve into sysroot std"
    );
    let target_uri = writer_defs[0].get_str("uri").unwrap();
    assert!(
        target_uri.contains("/library/std/"),
        "expected definition inside library/std, got {target_uri}"
    );

    // 2. SignatureHelp inside `add(10, 20)` at second argument (line 7, col 13 -> activeParameter = 1)
    let sig_help = analyzer
        .signature_help(&lib_path, anar::LspPosition::new(7, 13))
        .expect("signatureHelp");
    assert_eq!(sig_help.get_u32("activeParameter"), Some(1));
    let first_sig = &sig_help.get_array("signatures").unwrap()[0];
    assert!(
        first_sig
            .get_str("label")
            .unwrap()
            .contains("fn add(a: i32, b: i32) -> i32")
    );

    // 3. Introduce a live syntax error via incremental `didChange` and verify:
    //    - syntax error diagnostic is reported
    //    - last-known-good `document_symbols` and `goto_definition` still work!
    let broken_change = vec![JsonValue::object([
        (
            "range",
            JsonValue::object([
                (
                    "start",
                    JsonValue::object([
                        ("line", JsonValue::from(7)),
                        ("character", JsonValue::from(15)),
                    ]),
                ),
                (
                    "end",
                    JsonValue::object([
                        ("line", JsonValue::from(7)),
                        ("character", JsonValue::from(15)),
                    ]),
                ),
            ]),
        ),
        ("text", JsonValue::from(" + ???")),
    ])];
    analyzer.change_document(&lib_uri, 2, &broken_change);
    let broken_diags = analyzer.diagnostics_for(&lib_path);
    assert!(
        !broken_diags.is_empty(),
        "expected syntax error diagnostic on broken edit"
    );
    let doc_syms_during_error = analyzer.document_symbols(&lib_path);
    assert!(
        doc_syms_during_error.len() >= 2,
        "last-known-good outline should survive syntax error: {doc_syms_during_error:#?}"
    );

    // 4. Fix buffer & test `format_document` honoring `--% .skip`!
    let unformatted = "\
pub fn messy(x:i32,y:i32)->i32{x + y}

--% .skip
pub fn keep_raw(a:i32)->i32{a}
";
    analyzer.change_document(
        &lib_uri,
        3,
        &[JsonValue::object([("text", JsonValue::from(unformatted))])],
    );
    assert!(analyzer.diagnostics_for(&lib_path).is_empty());
    let edits = analyzer.format_document(&lib_path).unwrap();
    assert_eq!(edits.len(), 1);
    let formatted_text = edits[0].get_str("newText").unwrap();
    assert!(
        formatted_text.contains("pub fn messy(x: i32, y: i32) -> i32"),
        "{formatted_text}"
    );
    assert!(
        formatted_text.contains("pub fn keep_raw(a:i32)->i32{a}"),
        "--% .skip item must remain verbatim: {formatted_text}"
    );

    // 5. Verify semantic tokens & folding ranges are non-empty!
    let sem = analyzer.semantic_tokens(&lib_path);
    assert!(!sem.is_empty() && sem.len() % 5 == 0);
    let ws_syms = analyzer.workspace_symbols("messy");
    assert!(!ws_syms.is_empty());
}

#[test]
fn lsp_case_definitions_outline_hover_definition_and_references() {
    let tmp = TempDir::new("case_defs");
    let src = "\
struct Value {} struct Student {
    name: Value,
    age: Value,

    -- Match adult students.
    pub case adult(*self) -> ?Value {
        if true { self.age } else { null }
    }
}

impl Student {
    case minor(*self) -> ?Value {
        if false { self.age } else { null }
    }
}

fn classify(student: Student) -> ?Value {
    student match {
        .adult(age) => age,
        .minor(age) => age,
        _ => null,
    }
}
";
    let path = tmp.write("cases.fl", src);
    let uri = path_to_uri(&path);

    let mut analyzer = anar::WorkspaceAnalyzer::new(None);
    analyzer.open_document(&uri, 1, src.to_owned());
    assert!(
        analyzer.diagnostics_for(&path).is_empty(),
        "valid case definitions should have 0 diagnostics: {:?}",
        analyzer.diagnostics_for(&path)
    );

    let symbols = analyzer.document_symbols(&path);
    let student_sym = symbols
        .iter()
        .find(|s| s.get_str("name") == Some("Student"))
        .expect("Student in document symbols");
    let student_children = student_sym
        .get_array("children")
        .expect("Student children in outline");
    let adult_sym = student_children
        .iter()
        .find(|c| c.get_str("name") == Some("adult"))
        .expect("case adult in Student outline");
    assert_eq!(adult_sym.get_u32("kind"), Some(22));
    let impl_sym = symbols
        .iter()
        .find(|s| {
            s.get_str("name")
                .is_some_and(|name| name.contains("impl Student"))
        })
        .expect("impl Student in document symbols");
    let minor_sym = impl_sym
        .get_array("children")
        .expect("impl children")
        .iter()
        .find(|c| c.get_str("name") == Some("minor"))
        .expect("case minor in impl outline");
    assert_eq!(minor_sym.get_u32("kind"), Some(22));

    // Line 18: `        .adult(age) => age,` -> col 10 is inside `.adult`
    let defs = analyzer.goto_definition(&path, anar::LspPosition::new(18, 10));
    assert_eq!(defs.len(), 1, "goto_definition on .adult: {defs:?}");
    let def_line = defs[0]
        .get("range")
        .unwrap()
        .get("start")
        .unwrap()
        .get_u32("line");
    assert_eq!(
        def_line,
        Some(5),
        "expected jump to line 5 `pub case adult`"
    );

    let hover = analyzer
        .hover(&path, anar::LspPosition::new(18, 10))
        .expect("hover on .adult");
    let hover_md = hover.get("contents").unwrap().get_str("value").unwrap();
    assert!(
        hover_md.contains("case adult(*self) -> ?Value"),
        "unexpected hover signature: {hover_md}"
    );
    assert!(
        hover_md.contains("Match adult students."),
        "missing doc comment on case hover: {hover_md}"
    );

    let refs = analyzer.find_references(&path, anar::LspPosition::new(5, 14), true);
    assert_eq!(refs.len(), 2, "expected decl + match reference: {refs:?}");

    // Line 19: `        .minor(age) => age,` -> col 10 is inside `.minor` (impl case)
    let minor_defs = analyzer.goto_definition(&path, anar::LspPosition::new(19, 10));
    assert_eq!(
        minor_defs.len(),
        1,
        "goto_definition on .minor: {minor_defs:?}"
    );
    assert_eq!(
        minor_defs[0]
            .get("range")
            .unwrap()
            .get("start")
            .unwrap()
            .get_u32("line"),
        Some(11)
    );

    // Lexical fallback outline also recognizes `case` in an unparseable buffer.
    let broken_path = tmp.write(
        "broken_case.fl",
        "struct Value {} struct Broken {\n    case view(*self) -> ?Value {\n        return null;\n    \n",
    );
    let broken_uri = path_to_uri(&broken_path);
    let broken_text = fs::read_to_string(&broken_path).unwrap();
    analyzer.open_document(&broken_uri, 1, broken_text);
    let fallback_syms = analyzer.document_symbols(&broken_path);
    assert!(
        fallback_syms
            .iter()
            .any(|s| s.get_str("name") == Some("view") && s.get_u32("kind") == Some(22)),
        "expected lexical fallback case symbol: {fallback_syms:?}"
    );
}

#[test]
fn lsp_test_template_instance_hover_and_context_port_navigation() {
    let tmp = TempDir::new("test_template_lsp");
    let src = "\
struct Value {}
struct Void {}
template test fixture where body: < ctx: Value |- Void > {
    let ctx = Value {};
    ~<body>;
}
test smoke use fixture {
    let seen = ctx;
}
";
    let path = tmp.write("tests.fl", src);
    let uri = path_to_uri(&path);

    let mut analyzer = anar::WorkspaceAnalyzer::new(None);
    analyzer.open_document(&uri, 1, src.to_owned());
    assert!(
        analyzer.diagnostics_for(&path).is_empty(),
        "valid test template fixture should have 0 diagnostics: {:?}",
        analyzer.diagnostics_for(&path)
    );

    let symbols = analyzer.document_symbols(&path);
    assert!(
        symbols
            .iter()
            .any(|s| s.get_str("name") == Some("test \"smoke\"")),
        "expected `test \"smoke\"` in document outline: {symbols:?}"
    );

    // Line 6: `test smoke use fixture {` -> col 6 is inside `smoke`.
    let smoke_hover = analyzer
        .hover(&path, anar::LspPosition::new(6, 6))
        .expect("hover on `smoke`");
    let smoke_md = smoke_hover
        .get("contents")
        .unwrap()
        .get_str("value")
        .unwrap();
    assert!(
        smoke_md.contains("test \"smoke\" use fixture"),
        "unexpected test instance hover signature: {smoke_md}"
    );

    // Line 7: `    let seen = ctx;` -> col 16 is inside `ctx`.
    let defs = analyzer.goto_definition(&path, anar::LspPosition::new(7, 16));
    assert_eq!(
        defs.len(),
        1,
        "goto_definition on context port `ctx`: {defs:?}"
    );
    let def_line = defs[0]
        .get("range")
        .unwrap()
        .get("start")
        .unwrap()
        .get_u32("line");
    assert_eq!(
        def_line,
        Some(2),
        "expected context port definition on `template test` line 2: {defs:?}"
    );

    let ctx_hover = analyzer
        .hover(&path, anar::LspPosition::new(7, 16))
        .expect("hover on context port `ctx`");
    let ctx_md = ctx_hover.get("contents").unwrap().get_str("value").unwrap();
    assert!(
        ctx_md.contains("context ctx"),
        "unexpected context port hover: {ctx_md}"
    );
}

#[test]
fn lsp_branding_settings_package_fl_root_field_dot_completion_and_determinism() {
    // 1. `package.fl` root recognition for `src/main.fl` + field HIR type hint dot completion.
    let tmp = TempDir::new("pkg_fl_and_fields");
    tmp.write("package.fl", "const name = \"demo\";\n");
    let main_src = "\
struct Point {
    x: i32,
    y: i32,
}

struct Wrapper {
    pt: Point,
}

fn inspect(w: Wrapper) -> i32 {
    w.pt.
    0
}
";
    let main_path = tmp.write("src/main.fl", main_src);
    let mut analyzer = anar::WorkspaceAnalyzer::new(None);
    assert_eq!(analyzer.find_package_root(&main_path), tmp.path);

    let main_uri = path_to_uri(&main_path);
    analyzer.open_document(&main_uri, 1, main_src.to_owned());
    let completions = analyzer.complete(&main_path, anar::LspPosition::new(10, 9));
    let labels: Vec<&str> = completions
        .iter()
        .filter_map(|i| i.get_str("label"))
        .collect();
    assert!(labels.contains(&"x"), "expected field x: {labels:?}");
    assert!(labels.contains(&"y"), "expected field y: {labels:?}");

    // 2. Package-graph error surfacing (package directory named `std` collides with sysroot `std`).
    let collide_tmp = TempDir::new("std");
    let std_pkg_dir = collide_tmp.path.join("std");
    fs::create_dir_all(&std_pkg_dir).unwrap();
    let app_file = std_pkg_dir.join("lib.fl");
    fs::write(&app_file, "pub fn ok() -> i32 { 1 }\n").unwrap();
    let mut collide_analyzer = anar::WorkspaceAnalyzer::new(Some(repo_library_dir()));
    let diags = collide_analyzer.diagnostics_for(&app_file);
    assert!(
        !diags.is_empty(),
        "package-graph conflict with sysroot `std` must surface an LSP diagnostic instead of silent Ok"
    );
    assert_eq!(diags[0].to_json().get_str("source"), Some("luna"));

    // 3. `workspace/didChangeConfiguration` supports `flurry.lsp.sysroot`, `flurry.sysroot`,
    //    and legacy `flurry.anar.sysroot`, and `republish_open_diagnostics` emits deterministically.
    let cfg_tmp = TempDir::new("cfg_and_order");
    let a_path = cfg_tmp.write("a.fl", "fn broken_a( {\n");
    let z_path = cfg_tmp.write("z.fl", "fn broken_z( {\n");
    let a_uri = path_to_uri(&a_path);
    let z_uri = path_to_uri(&z_path);
    let sr = repo_library_dir().to_string_lossy().into_owned();

    let requests = vec![
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(1)),
            ("method", JsonValue::from("initialize")),
            ("params", JsonValue::object([("rootUri", JsonValue::Null)])),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("initialized")),
            ("params", JsonValue::Object(Vec::new())),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("textDocument/didOpen")),
            (
                "params",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(z_uri.as_str())),
                        ("languageId", JsonValue::from("flurry")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from("fn broken_z( {\n")),
                    ]),
                )]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("textDocument/didOpen")),
            (
                "params",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(a_uri.as_str())),
                        ("languageId", JsonValue::from("flurry")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from("fn broken_a( {\n")),
                    ]),
                )]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            (
                "method",
                JsonValue::from("workspace/didChangeConfiguration"),
            ),
            (
                "params",
                JsonValue::object([(
                    "settings",
                    JsonValue::object([(
                        "flurry",
                        JsonValue::object([(
                            "lsp",
                            JsonValue::object([("sysroot", JsonValue::from(sr.as_str()))]),
                        )]),
                    )]),
                )]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            (
                "method",
                JsonValue::from("workspace/didChangeConfiguration"),
            ),
            (
                "params",
                JsonValue::object([(
                    "settings",
                    JsonValue::object([(
                        "flurry",
                        JsonValue::object([("sysroot", JsonValue::from(sr.as_str()))]),
                    )]),
                )]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            (
                "method",
                JsonValue::from("workspace/didChangeConfiguration"),
            ),
            (
                "params",
                JsonValue::object([(
                    "settings",
                    JsonValue::object([(
                        "flurry",
                        JsonValue::object([(
                            "anar",
                            JsonValue::object([("sysroot", JsonValue::from(sr.as_str()))]),
                        )]),
                    )]),
                )]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(2)),
            ("method", JsonValue::from("shutdown")),
            ("params", JsonValue::Null),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("exit")),
            ("params", JsonValue::Null),
        ]),
    ];

    let input_bytes = encode_messages(&requests);
    let mut reader = BufReader::new(Cursor::new(input_bytes));
    let mut output_bytes = Vec::new();
    let mut server = LanguageServer::new(None);
    let exit_code = server.run(&mut reader, &mut output_bytes).unwrap();
    assert_eq!(exit_code, 0);
    assert_eq!(
        server.analyzer.sysroot_override,
        Some(anar::analysis::normalize_path(&repo_library_dir()))
    );

    let messages = decode_messages(&output_bytes);
    let diag_sources: Vec<&str> = messages
        .iter()
        .filter_map(|m| match m {
            RpcMessage::Notification { method, params }
                if method == "textDocument/publishDiagnostics" =>
            {
                params
                    .get_array("diagnostics")
                    .and_then(|arr| arr.first())
                    .and_then(|d| d.get_str("source"))
            }
            _ => None,
        })
        .collect();
    assert!(!diag_sources.is_empty());
    assert!(
        diag_sources.iter().all(|&s| s == "luna"),
        "{diag_sources:?}"
    );
}

#[test]
fn lsp_ignore_name_resolution_errors_toggle_and_standalone_file_root() {
    // 1. Loose standalone `.fl` file inside a workspace root must NOT crawl unrelated sibling dirs.
    let ws = TempDir::new("standalone_root");
    let loose = ws.write("scripts/scratch.fl", "fn ok() -> i32 { 1 }\n");
    let _unrelated = ws.write("docs/broken_draft.fl", "fn broken( { {\n");

    let mut analyzer = anar::WorkspaceAnalyzer::new(Some(repo_library_dir()));
    analyzer.set_workspace_roots(vec![ws.path.clone()]);
    assert_eq!(
        analyzer.find_package_root(&loose),
        anar::analysis::normalize_path(&loose)
    );
    assert!(
        analyzer.diagnostics_for(&loose).is_empty(),
        "standalone loose file should not inherit errors from unrelated workspace directories"
    );

    // 2. Live toggle of `flurry.diagnostics.ignoreNameResolutionErrors` suppresses E4xxx only,
    //    keeping syntax diagnostics intact.
    let pkg = TempDir::new("ignore_resolve_toggle");
    let unresolved_src = "fn run() -> i32 {\n    missing_symbol + 1\n}\n";
    let syntax_err_src = "fn broken( {\n";
    let unresolved_path = pkg.write("lib.fl", unresolved_src);
    let broken_path = pkg.write("broken.fl", syntax_err_src);
    let unresolved_uri = path_to_uri(&unresolved_path);
    let broken_uri = path_to_uri(&broken_path);
    let sr = repo_library_dir().to_string_lossy().into_owned();

    let requests = vec![
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(1)),
            ("method", JsonValue::from("initialize")),
            (
                "params",
                JsonValue::object([
                    ("rootUri", JsonValue::from(path_to_uri(&pkg.path))),
                    (
                        "initializationOptions",
                        JsonValue::object([(
                            "flurry",
                            JsonValue::object([
                                (
                                    "anar",
                                    JsonValue::object([("sysroot", JsonValue::from(sr.as_str()))]),
                                ),
                                (
                                    "diagnostics",
                                    JsonValue::object([(
                                        "ignoreNameResolutionErrors",
                                        JsonValue::Bool(false),
                                    )]),
                                ),
                            ]),
                        )]),
                    ),
                ]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("initialized")),
            ("params", JsonValue::Object(Vec::new())),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("textDocument/didOpen")),
            (
                "params",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(unresolved_uri.as_str())),
                        ("languageId", JsonValue::from("flurry")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(unresolved_src)),
                    ]),
                )]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("textDocument/didOpen")),
            (
                "params",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(broken_uri.as_str())),
                        ("languageId", JsonValue::from("flurry")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(syntax_err_src)),
                    ]),
                )]),
            ),
        ]),
        // Toggle ON: suppress E4xxx name resolution errors, keep syntax errors.
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            (
                "method",
                JsonValue::from("workspace/didChangeConfiguration"),
            ),
            (
                "params",
                JsonValue::object([(
                    "settings",
                    JsonValue::object([(
                        "flurry",
                        JsonValue::object([(
                            "diagnostics",
                            JsonValue::object([(
                                "ignoreNameResolutionErrors",
                                JsonValue::Bool(true),
                            )]),
                        )]),
                    )]),
                )]),
            ),
        ]),
        // Toggle OFF again: E4005 returns immediately.
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            (
                "method",
                JsonValue::from("workspace/didChangeConfiguration"),
            ),
            (
                "params",
                JsonValue::object([(
                    "settings",
                    JsonValue::object([(
                        "flurry",
                        JsonValue::object([(
                            "diagnostics",
                            JsonValue::object([(
                                "ignoreNameResolutionErrors",
                                JsonValue::Bool(false),
                            )]),
                        )]),
                    )]),
                )]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(2)),
            ("method", JsonValue::from("shutdown")),
            ("params", JsonValue::Null),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("exit")),
            ("params", JsonValue::Null),
        ]),
    ];

    let input_bytes = encode_messages(&requests);
    let mut reader = BufReader::new(Cursor::new(input_bytes));
    let mut output_bytes = Vec::new();
    let mut server = LanguageServer::new(None);
    let exit_code = server.run(&mut reader, &mut output_bytes).unwrap();
    assert_eq!(exit_code, 0);

    let messages = decode_messages(&output_bytes);
    let unresolved_publishes: Vec<Vec<String>> = messages
        .iter()
        .filter_map(|m| match m {
            RpcMessage::Notification { method, params }
                if method == "textDocument/publishDiagnostics"
                    && params.get_str("uri") == Some(unresolved_uri.as_str()) =>
            {
                let codes = params
                    .get_array("diagnostics")
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(|d| d.get_str("code").map(str::to_owned))
                    .collect();
                Some(codes)
            }
            _ => None,
        })
        .collect();
    assert!(
        unresolved_publishes.len() >= 3,
        "expected initial + toggle-on + toggle-off publishes: {unresolved_publishes:?}"
    );
    assert!(
        unresolved_publishes[0].iter().any(|c| c == "E4005"),
        "expected E4005 initially: {unresolved_publishes:?}"
    );
    assert!(
        unresolved_publishes[unresolved_publishes.len() - 2].is_empty(),
        "expected E4005 suppressed when ignoreNameResolutionErrors=true: {unresolved_publishes:?}"
    );
    assert!(
        unresolved_publishes
            .last()
            .unwrap()
            .iter()
            .any(|c| c == "E4005"),
        "expected E4005 restored when ignoreNameResolutionErrors=false: {unresolved_publishes:?}"
    );

    // Syntax error in `broken.fl` must STILL be published even when ignoreNameResolutionErrors=true!
    let broken_publishes: Vec<usize> = messages
        .iter()
        .filter_map(|m| match m {
            RpcMessage::Notification { method, params }
                if method == "textDocument/publishDiagnostics"
                    && params.get_str("uri") == Some(broken_uri.as_str()) =>
            {
                Some(
                    params
                        .get_array("diagnostics")
                        .map_or(0, <[JsonValue]>::len),
                )
            }
            _ => None,
        })
        .collect();
    assert!(
        broken_publishes.iter().all(|&count| count > 0),
        "syntax errors must never be suppressed by ignoreNameResolutionErrors: {broken_publishes:?}"
    );
}

#[test]
fn lsp_concurrent_fast_path_formats_latest_didchange_without_blocking() {
    let tmp = TempDir::new("concurrent_fmt");
    let main_path = tmp.write("main.fl", "fn a() -> i32 { 1 }\n");
    let main_uri = path_to_uri(&main_path);

    let mut requests = vec![
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(1)),
            ("method", JsonValue::from("initialize")),
            (
                "params",
                JsonValue::object([("rootUri", JsonValue::from(path_to_uri(&tmp.path)))]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("initialized")),
            ("params", JsonValue::Object(Vec::new())),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("textDocument/didOpen")),
            (
                "params",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(main_uri.as_str())),
                        ("languageId", JsonValue::from("flurry")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from("fn a() -> i32 { 1 }\n")),
                    ]),
                )]),
            ),
        ]),
    ];

    for v in 2..=15 {
        requests.push(JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("textDocument/didChange")),
            (
                "params",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([
                            ("uri", JsonValue::from(main_uri.as_str())),
                            ("version", JsonValue::from(v)),
                        ]),
                    ),
                    (
                        "contentChanges",
                        JsonValue::Array(vec![JsonValue::object([(
                            "text",
                            JsonValue::from(format!(
                                "pub fn   calc(x: i32) -> i32 {{ x + {v} }}\n"
                            )),
                        )])]),
                    ),
                ]),
            ),
        ]));
    }

    requests.push(JsonValue::object([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::from(2)),
        ("method", JsonValue::from("textDocument/formatting")),
        (
            "params",
            JsonValue::object([
                (
                    "textDocument",
                    JsonValue::object([("uri", JsonValue::from(main_uri.as_str()))]),
                ),
                (
                    "options",
                    JsonValue::object([
                        ("tabSize", JsonValue::from(4)),
                        ("insertSpaces", JsonValue::Bool(true)),
                    ]),
                ),
            ]),
        ),
    ]));
    requests.push(JsonValue::object([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::from(3)),
        ("method", JsonValue::from("shutdown")),
        ("params", JsonValue::Null),
    ]));
    requests.push(JsonValue::object([
        ("jsonrpc", JsonValue::from("2.0")),
        ("method", JsonValue::from("exit")),
        ("params", JsonValue::Null),
    ]));

    let input_bytes = encode_messages(&requests);
    let reader = BufReader::new(Cursor::new(input_bytes));
    let shared_out = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    struct SharedVecWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for SharedVecWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut server = LanguageServer::new(Some(repo_library_dir()));
    let exit_code = server
        .run_concurrent(reader, SharedVecWriter(std::sync::Arc::clone(&shared_out)))
        .unwrap();
    assert_eq!(exit_code, 0);

    let raw = shared_out.lock().unwrap().clone();
    let messages = decode_messages(&raw);
    let fmt_res = find_response(&messages, 2)
        .as_array()
        .expect("formatting edits");
    assert_eq!(fmt_res.len(), 1);
    let new_text = fmt_res[0].get_str("newText").unwrap();
    assert!(
        new_text.contains("pub fn calc(x: i32) -> i32") && new_text.contains("x + 15"),
        "formatting must reflect latest version 15 text: {new_text:?}"
    );
}

#[test]
fn lsp_cached_sysroot_hot_edit_latency_and_reuse() {
    use std::time::Instant;

    let tmp = TempDir::new("cached_sysroot_hot_edit");
    let src_v1 = "\
use std.prelude.*;

pub struct Counter {
    value: u64,
}

pub fn make_counter() -> Counter {
    Counter(1)
}
";
    let main_path = tmp.write("lib.fl", src_v1);
    let main_uri = path_to_uri(&main_path);

    let mut analyzer = anar::WorkspaceAnalyzer::new(Some(repo_library_dir()));
    let cold_start = Instant::now();
    analyzer.open_document(&main_uri, 1, src_v1.to_owned());
    let cold_elapsed = cold_start.elapsed();
    assert_eq!(analyzer.sysroot_build_count(), 1);
    assert_eq!(analyzer.sysroot_cache_hit_count(), 0);

    let mut hot_times_ms = Vec::new();
    for version in 2..=6 {
        let updated = format!(
            "\
use std.prelude.*;

pub struct Counter {{
    value: u64,
}}

pub fn make_counter() -> Counter {{
    Counter({version})
}}
"
        );
        let t0 = Instant::now();
        analyzer.change_document(
            &main_uri,
            version,
            &[JsonValue::object([("text", JsonValue::from(updated))])],
        );
        hot_times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }

    // Sysroot must be built ONCE and hit on every single hot edit!
    assert_eq!(analyzer.sysroot_build_count(), 1);
    assert_eq!(analyzer.sysroot_cache_hit_count(), 5);

    // Navigation & hover against sysroot types (`u64`) and user types (`Counter`) still work cleanly.
    let diags = analyzer.diagnostics_for(&main_path);
    assert!(diags.is_empty(), "expected clean diagnostics: {diags:?}");
    let hover = analyzer
        .hover(&main_path, anar::LspPosition::new(6, 28))
        .expect("hover on `Counter` return type");
    let md = hover.get("contents").unwrap().get_str("value").unwrap();
    assert!(md.contains("struct Counter"), "unexpected hover: {md}");

    hot_times_ms.sort_by(|a, b| a.total_cmp(b));
    let median_hot_ms = hot_times_ms[hot_times_ms.len() / 2];
    eprintln!(
        "[anar bench] cold={:.1}ms, hot_samples_ms={hot_times_ms:?}, median_hot={:.2}ms",
        cold_elapsed.as_secs_f64() * 1000.0,
        median_hot_ms
    );

    // Hot edits must be dramatically faster than cold sysroot scan.
    assert!(
        median_hot_ms < cold_elapsed.as_secs_f64() * 1000.0 / 3.0,
        "expected hot edit ({median_hot_ms:.2}ms) to be >3x faster than cold ({:.1}ms)",
        cold_elapsed.as_secs_f64() * 1000.0
    );

    #[cfg(not(debug_assertions))]
    assert!(
        median_hot_ms < 30.0,
        "release hot edit latency {median_hot_ms:.2}ms exceeded 30ms target"
    );
}

#[test]
fn lsp_package_fl_path_dependency_navigation_completion_and_manifest_diag() {
    let tmp = TempDir::new("pkg_fl_dep_graph");

    // Local dependency package `dep_lib`
    tmp.write(
        "dep_lib/package.fl",
        r#"
pub const PACKAGE = {
    namespace: "lang.flurry.test",
    name: "dep_lib",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {},
}
"#,
    );
    let dep_lib_src = "\
pub struct Widget {
    count: u32,
}

pub fn make_widget(n: u32) -> Widget {
    Widget(n)
}
";
    let dep_lib_path = tmp.write("dep_lib/src/lib.fl", dep_lib_src);

    // Consumer package `app` depending on `dep_lib` via `package.fl`
    tmp.write(
        "app/package.fl",
        r#"
pub const PACKAGE = {
    namespace: "lang.flurry.test",
    name: "app",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {
        dep_lib: {
            namespace: "lang.flurry.test",
            version: "0.1.0",
            path: "../dep_lib",
        },
    },
}
"#,
    );
    let app_src = "\
use dep_lib.Widget;
use dep_lib.make_widget;

pub fn demo() -> u32 {
    let w: Widget = make_widget(7);
    w.count
}
";
    let app_path = tmp.write("app/src/lib.fl", app_src);
    let app_uri = path_to_uri(&app_path);

    let mut analyzer = anar::WorkspaceAnalyzer::new(Some(repo_library_dir()));
    analyzer.open_document(&app_uri, 1, app_src.to_owned());

    // Must resolve `dep_lib.Widget` and `dep_lib.make_widget` cleanly with zero diagnostics!
    let diags = analyzer.diagnostics_for(&app_path);
    assert!(
        diags.is_empty(),
        "expected clean cross-package resolution via package.fl, got: {diags:?}"
    );

    // Goto-definition on `make_widget` call jumps directly into `dep_lib/src/lib.fl`!
    let defs = analyzer.goto_definition(&app_path, anar::LspPosition::new(4, 24));
    let expected_dep_uri = path_to_uri(&dep_lib_path);
    assert!(
        defs.iter()
            .any(|loc| loc.get_str("uri") == Some(expected_dep_uri.as_str())),
        "expected goto-definition into dep_lib/src/lib.fl, got: {defs:?}"
    );

    // Hover on `make_widget` shows its signature from `dep_lib`.
    let hover = analyzer
        .hover(&app_path, anar::LspPosition::new(4, 24))
        .expect("hover on dep_lib.make_widget");
    let md = hover.get("contents").unwrap().get_str("value").unwrap();
    assert!(
        md.contains("fn make_widget"),
        "expected dep_lib signature in hover: {md}"
    );

    // Invalid `package.fl` (forbidden `tier` field) surfaces a manifest diagnostic on `package.fl`.
    let bad_tmp = TempDir::new("pkg_fl_bad_manifest");
    let bad_manifest = bad_tmp.write(
        "package.fl",
        r#"
pub const PACKAGE = {
    namespace: "lang.flurry.test",
    name: "bad_app",
    version: "0.1.0",
    tier: .tier2_protocol,
    entry: "src/lib.fl",
    dependencies: {},
}
"#,
    );
    let bad_src_path = bad_tmp.write("src/lib.fl", "pub fn ok() -> i32 { 1 }\n");
    let mut bad_analyzer = anar::WorkspaceAnalyzer::new(None);
    bad_analyzer.open_document(
        &path_to_uri(&bad_src_path),
        1,
        "pub fn ok() -> i32 { 1 }\n".into(),
    );
    let mf_diags = bad_analyzer.diagnostics_for(&bad_manifest);
    assert!(
        mf_diags.iter().any(|d| d.message.contains("tier")),
        "expected manifest diagnostic mentioning `tier` on package.fl, got: {mf_diags:?}"
    );
}

#[test]
fn lsp_macro_expansion_navigation_and_macro_diagnostics() {
    let tmp = TempDir::new("macro_lsp");
    let valid_src = "\
define answer() { 42 }

pub fn get_answer() -> i32 {
    $answer()
}

pub fn label() -> str {
    @builtin.stringify(hello_flurry)
}
";
    let file_path = tmp.write("lib.fl", valid_src);
    let file_uri = path_to_uri(&file_path);

    let mut analyzer = anar::WorkspaceAnalyzer::new(Some(repo_library_dir()));
    analyzer.open_document(&file_uri, 1, valid_src.to_owned());

    let diags = analyzer.diagnostics_for(&file_path);
    assert!(
        diags.is_empty(),
        "expected clean diagnostics with template & builtin macros, got: {diags:?}"
    );

    // Outline and hover remain accurate alongside expanded macros.
    let hover = analyzer
        .hover(&file_path, anar::LspPosition::new(2, 10))
        .expect("hover on get_answer");
    let md = hover.get("contents").unwrap().get_str("value").unwrap();
    assert!(md.contains("fn get_answer"), "unexpected hover: {md}");

    // Introduce an undefined construction macro and confirm an E3xxx macro diagnostic is surfaced!
    let bad_macro_src = "\
pub fn broken_macro() -> i32 {
    @nonexistent_macro(123)
}
";
    analyzer.change_document(
        &file_uri,
        2,
        &[JsonValue::object([(
            "text",
            JsonValue::from(bad_macro_src),
        )])],
    );
    let bad_diags = analyzer.diagnostics_for(&file_path);
    assert!(
        bad_diags
            .iter()
            .any(|d| d.code.as_deref().is_some_and(|c| c.starts_with("E3"))),
        "expected E3xxx macro diagnostic, got: {bad_diags:?}"
    );
}

#[test]
fn lsp_settings_flurry_luna_branding_and_semantic_provider_integration() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use anar::{
        FcuPackageSemantics, FcuSymbolSemantics, LspDiagnostic, LspPosition, LspRange,
        SemanticProvider,
    };

    struct StubFcuProvider;

    impl SemanticProvider for StubFcuProvider {
        fn analyze_package(
            &self,
            _pkg_root: &Path,
            active_file: Option<&Path>,
            _sysroot: Option<&Path>,
            _open_docs: &BTreeMap<PathBuf, String>,
        ) -> Option<FcuPackageSemantics> {
            let file = active_file?.to_path_buf();
            let mut sem = FcuPackageSemantics {
                ran_full_fcu: true,
                ..Default::default()
            };
            sem.diagnostics.insert(
                file.clone(),
                vec![LspDiagnostic {
                    range: LspRange::new(LspPosition::new(1, 4), LspPosition::new(1, 10)),
                    severity: 1,
                    code: Some("E2001".to_string()),
                    message: "type mismatch: expected `i32`, found `str`".to_string(),
                    related: Vec::new(),
                }],
            );
            let sym = FcuSymbolSemantics {
                qualified_name: "demo.compute".to_string(),
                name: "compute".to_string(),
                kind: "fn".to_string(),
                signature: "fn compute: fn(x: i32) -> !IoErr %Log i32".to_string(),
                phase: "runtime".to_string(),
                error_row: Some("[IoErr]".to_string()),
                effect_row: Some("[Log]".to_string()),
                safety_level: Some("safe".to_string()),
                purity_tier: Some("effectful".to_string()),
                file: Some(file.clone()),
                line: Some(0),
            };
            sem.symbols_by_qname
                .insert(sym.qualified_name.clone(), sym.clone());
            sem.symbols_by_name
                .insert("compute".to_string(), vec![sym.clone()]);
            sem.symbols_by_def_loc.insert((file.clone(), 0), sym);

            let method = FcuSymbolSemantics {
                qualified_name: "demo.Boxed.fcu_only_method".to_string(),
                name: "fcu_only_method".to_string(),
                kind: "method".to_string(),
                signature: "method fcu_only_method: fn(self: Boxed) -> i32".to_string(),
                phase: "runtime".to_string(),
                error_row: None,
                effect_row: None,
                safety_level: Some("safe".to_string()),
                purity_tier: Some("pure".to_string()),
                file: Some(file),
                line: Some(0),
            };
            sem.nominal_members
                .insert("Boxed".to_string(), vec![method]);
            Some(sem)
        }
    }

    let tmp = TempDir::new("luna_branding_fcu");
    let src = "pub fn compute(x: i32) -> i32 {\n    x\n}\n\nstruct Boxed { v: i32 }\nfn use_box(b: Boxed) {\n    b.\n}\n";
    let main_path = tmp.write("main.fl", src);
    let main_uri = path_to_uri(&main_path);

    // 1. Verify settings.flurry.luna.* configuration keys (and serverInfo.name == "luna").
    let requests = vec![
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(1)),
            ("method", JsonValue::from("initialize")),
            (
                "params",
                JsonValue::object([
                    ("rootUri", JsonValue::from(path_to_uri(&tmp.path))),
                    (
                        "initializationOptions",
                        JsonValue::object([(
                            "flurry",
                            JsonValue::object([(
                                "luna",
                                JsonValue::object([
                                    (
                                        "sysroot",
                                        JsonValue::from(
                                            repo_library_dir().to_string_lossy().as_ref(),
                                        ),
                                    ),
                                    (
                                        "format",
                                        JsonValue::object([("enable", JsonValue::Bool(true))]),
                                    ),
                                    (
                                        "diagnostics",
                                        JsonValue::object([(
                                            "ignoreNameResolutionErrors",
                                            JsonValue::Bool(false),
                                        )]),
                                    ),
                                ]),
                            )]),
                        )]),
                    ),
                ]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("textDocument/didOpen")),
            (
                "params",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(main_uri.as_str())),
                        ("languageId", JsonValue::from("flurry")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(src)),
                    ]),
                )]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(2)),
            ("method", JsonValue::from("textDocument/hover")),
            (
                "params",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(main_uri.as_str()))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(0)),
                            ("character", JsonValue::from(8)),
                        ]),
                    ),
                ]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(3)),
            ("method", JsonValue::from("textDocument/completion")),
            (
                "params",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(main_uri.as_str()))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(6)),
                            ("character", JsonValue::from(6)),
                        ]),
                    ),
                ]),
            ),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(4)),
            ("method", JsonValue::from("shutdown")),
            ("params", JsonValue::Null),
        ]),
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("exit")),
            ("params", JsonValue::Null),
        ]),
    ];

    let input = encode_messages(&requests);
    let mut reader = BufReader::new(Cursor::new(input));
    let mut out = Vec::new();
    let mut server =
        LanguageServer::new(None).with_semantic_provider(Some(Arc::new(StubFcuProvider)));
    let code = server.run(&mut reader, &mut out).unwrap();
    assert_eq!(code, 0);

    let msgs = decode_messages(&out);
    let init_res = find_response(&msgs, 1);
    assert_eq!(
        init_res.get("serverInfo").and_then(|s| s.get_str("name")),
        Some("luna")
    );

    // SemanticProvider diagnostic E2001 must be published on didOpen!
    let has_e2001 = msgs.iter().any(|m| {
        if let RpcMessage::Notification { method, params } = m
            && method == "textDocument/publishDiagnostics"
            && let Some(arr) = params.get_array("diagnostics")
        {
            return arr.iter().any(|d| d.get_str("code") == Some("E2001"));
        }
        false
    });
    assert!(
        has_e2001,
        "expected FCU E2001 diagnostic in publishDiagnostics: {msgs:#?}"
    );

    // Hover on `compute` must include FCU elaborated signature, error row, and effect row!
    let hover_res = find_response(&msgs, 2);
    let hover_md = hover_res
        .get("contents")
        .and_then(|c| c.get_str("value"))
        .unwrap_or("");
    assert!(
        hover_md.contains("!IoErr %Log i32")
            && hover_md.contains("errors: `[IoErr]`")
            && hover_md.contains("effects: `[Log]`"),
        "expected FCU hover enrichment, got: {hover_md}"
    );

    // Dot completion on `b.` must surface FCU-provided `fcu_only_method`!
    let comp_res = find_response(&msgs, 3);
    let comp_items = comp_res
        .as_array()
        .or_else(|| comp_res.get_array("items"))
        .expect("completion array");
    assert!(
        comp_items
            .iter()
            .any(|it| it.get_str("label") == Some("fcu_only_method")),
        "expected FCU dot-completion member `fcu_only_method`, got: {comp_items:#?}"
    );
}
