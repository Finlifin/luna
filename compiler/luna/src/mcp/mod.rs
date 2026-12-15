//! Native stdio MCP (Model Context Protocol) server for `luna mcp`.
//!
//! Shares the same warm `anar::WorkspaceAnalyzer`, `.flimg` package cache, and
//! pure-FCU analysis/query/test/refactor engine as `luna lsp` and the Luna Agent CLI.
//!
//! Transport contract:
//! - `stdout` is strictly reserved for newline-delimited JSON-RPC 2.0 (NDJSON) responses.
//! - All diagnostic or lifecycle log lines go exclusively to `stderr`.

pub mod protocol;
pub mod tools;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anar::analysis::{DocumentState, WorkspaceAnalyzer, normalize_path};
use anar::json::JsonValue;
use anar::position::path_to_uri;
use anar::rpc::{RequestId, RpcMessage};

use crate::package_cache::{IncrementalConfig, default_cache_dir};
use crate::pkg::sysroot::{SysrootContext, resolve_sysroot};

use self::protocol::{
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE, IncomingMessage,
    initialize_result, negotiate_protocol_version, read_mcp_message, send_error, send_response,
    tool_call_result,
};

pub const LUNA_MCP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Persistent stateful session owned by [`McpServer`].
///
/// Reuses warm in-memory `anar::WorkspaceAnalyzer` snapshots (including the frozen
/// sysroot `PackageSetBase` and `SymbolIndex`) as well as the on-disk `.flimg` cache
/// across repeated MCP tool calls.
pub struct McpSession {
    pub analyzer: WorkspaceAnalyzer,
    pub sysroot: Option<PathBuf>,
    pub workspace_root: PathBuf,
    pub cache_dir: PathBuf,
    pub jobs: usize,
}

impl McpSession {
    pub fn new(
        workspace_root: PathBuf,
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
    ) -> Self {
        let workspace_root = normalize_path(&workspace_root);
        let sysroot = sysroot.map(|p| normalize_path(&p));
        let cache_dir = cache_dir
            .map(|p| normalize_path(&p))
            .unwrap_or_else(default_cache_dir);
        let mut analyzer = WorkspaceAnalyzer::new(sysroot.clone());
        analyzer.set_workspace_roots(vec![workspace_root.clone()]);
        let jobs = IncrementalConfig::default().effective_jobs();
        Self {
            analyzer,
            sysroot,
            workspace_root,
            cache_dir,
            jobs,
        }
    }

    /// Resolve an optional tool path argument relative to `self.workspace_root`.
    pub fn resolve_path(&self, raw: Option<&str>) -> PathBuf {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => {
                let path = Path::new(p);
                if path.is_absolute() {
                    normalize_path(path)
                } else {
                    normalize_path(&self.workspace_root.join(path))
                }
            }
            None => self.workspace_root.clone(),
        }
    }

    /// Resolve a required path string relative to `self.workspace_root`.
    pub fn resolve_required_path(&self, raw: &str) -> PathBuf {
        let path = Path::new(raw);
        if path.is_absolute() {
            normalize_path(path)
        } else {
            normalize_path(&self.workspace_root.join(path))
        }
    }

    /// Resolve the effective Flurry sysroot directory for FCU operations.
    pub fn resolve_effective_sysroot(&self, anchor: &Path) -> Result<PathBuf, String> {
        if let Some(ref explicit) = self.sysroot {
            return Ok(explicit.clone());
        }
        if let Some(found) = resolve_sysroot(None, false, SysrootContext::Package, Some(anchor))? {
            return Ok(found);
        }
        if let Some(found) = resolve_sysroot(
            None,
            false,
            SysrootContext::Package,
            Some(&self.workspace_root),
        )? {
            return Ok(found);
        }
        Err(
            "unable to locate Flurry sysroot (`library/language-items.conf`); pass `--sysroot <DIR>` or set `LUNA_SYSROOT`"
                .to_owned(),
        )
    }

    /// Run a closure with temporary in-memory overlays applied to `self.analyzer`, then
    /// restore the prior `open_docs` state and invalidate affected snapshots so speculative
    /// overlays never pollute subsequent tool calls while keeping the sysroot cache hot.
    pub fn with_analyzer_overlays<T, F>(&mut self, overlays: &BTreeMap<PathBuf, String>, f: F) -> T
    where
        F: FnOnce(&mut Self) -> T,
    {
        if overlays.is_empty() {
            return f(self);
        }

        let mut saved: Vec<(PathBuf, Option<DocumentState>)> = Vec::with_capacity(overlays.len());
        for (raw_path, content) in overlays {
            let norm = normalize_path(raw_path);
            let prev = self.analyzer.open_docs.get(&norm).cloned();
            saved.push((norm.clone(), prev));
            let uri = path_to_uri(&norm);
            self.analyzer.apply_open_document(&uri, 1, content.clone());
            self.analyzer.invalidate_file_package(&norm);
        }

        let result = f(self);

        for (norm, prev) in saved {
            match prev {
                Some(doc) => {
                    self.analyzer.open_docs.insert(norm.clone(), doc);
                }
                None => {
                    self.analyzer.open_docs.remove(&norm);
                }
            }
            self.analyzer.invalidate_file_package(&norm);
        }

        result
    }
}

/// Native MCP JSON-RPC 2.0 server over stdio (or generic `BufRead`/`Write` streams for tests).
pub struct McpServer {
    pub session: McpSession,
    initialized: bool,
    client_initialized: bool,
    shutdown_requested: bool,
}

impl McpServer {
    pub fn new(
        workspace_root: PathBuf,
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            session: McpSession::new(workspace_root, sysroot, cache_dir),
            initialized: false,
            client_initialized: false,
            shutdown_requested: false,
        }
    }

    /// Run the MCP stdio loop using `stdin`/`stdout`.
    /// Never writes log output to `stdout`.
    pub fn run_stdio(&mut self) -> io::Result<i32> {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut reader = BufReader::new(stdin.lock());
        let mut writer = BufWriter::new(stdout.lock());
        self.run(&mut reader, &mut writer)
    }

    /// Run the deterministic MCP JSON-RPC 2.0 message loop over generic streams.
    pub fn run<R: BufRead, W: Write>(&mut self, reader: &mut R, writer: &mut W) -> io::Result<i32> {
        while let Some(incoming) = read_mcp_message(reader)? {
            match incoming {
                IncomingMessage::ParseError(msg) => {
                    send_error(writer, RequestId::Null, ERR_PARSE, msg)?;
                }
                IncomingMessage::InvalidRequest { id, message } => {
                    send_error(
                        writer,
                        id.unwrap_or(RequestId::Null),
                        ERR_INVALID_REQUEST,
                        message,
                    )?;
                }
                IncomingMessage::Message(RpcMessage::Response { .. }) => {
                    // Ignore unsolicited client responses.
                }
                IncomingMessage::Message(RpcMessage::Notification { method, params }) => {
                    if self.handle_notification(&method, &params) {
                        return Ok(0);
                    }
                }
                IncomingMessage::Message(RpcMessage::Request { id, method, params }) => {
                    if self.handle_request(id, &method, &params, writer)? {
                        return Ok(0);
                    }
                }
            }
        }
        Ok(0)
    }

    /// Returns `true` when the notification requests clean server exit.
    fn handle_notification(&mut self, method: &str, _params: &JsonValue) -> bool {
        match method {
            "notifications/initialized" => {
                self.client_initialized = true;
                false
            }
            "notifications/cancelled" => false,
            "exit" => true,
            _ => {
                // MCP / JSON-RPC 2.0: ignore unknown notifications without responding.
                false
            }
        }
    }

    /// Returns `true` when the request requests clean server exit (`shutdown`).
    fn handle_request<W: Write>(
        &mut self,
        id: RequestId,
        method: &str,
        params: &JsonValue,
        writer: &mut W,
    ) -> io::Result<bool> {
        if self.shutdown_requested && method != "shutdown" {
            send_error(writer, id, ERR_INVALID_REQUEST, "server is shutting down")?;
            return Ok(false);
        }

        match method {
            "initialize" => {
                let requested = params.get_str("protocolVersion");
                let negotiated = negotiate_protocol_version(requested);
                self.initialized = true;
                let result = initialize_result(negotiated, LUNA_MCP_VERSION);
                send_response(writer, id, result)?;
                Ok(false)
            }
            "ping" => {
                send_response(
                    writer,
                    id,
                    JsonValue::object(Vec::<(&str, JsonValue)>::new()),
                )?;
                Ok(false)
            }
            "tools/list" => {
                let defs = tools::all_tool_definitions();
                let list = JsonValue::array(defs.iter().map(protocol::ToolDefinition::to_json));
                send_response(writer, id, JsonValue::object([("tools", list)]))?;
                Ok(false)
            }
            "tools/call" => {
                if params.as_object().is_none() {
                    send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "tools/call params must be a JSON object",
                    )?;
                    return Ok(false);
                }
                let Some(tool_name) = params.get_str("name") else {
                    send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "tools/call requires string parameter 'name'",
                    )?;
                    return Ok(false);
                };
                let empty_args = JsonValue::object(Vec::<(&str, JsonValue)>::new());
                let arguments = match params.get("arguments") {
                    None | Some(JsonValue::Null) => &empty_args,
                    Some(v) if v.as_object().is_some() => v,
                    Some(_) => {
                        send_error(
                            writer,
                            id,
                            ERR_INVALID_PARAMS,
                            "tools/call 'arguments' must be a JSON object",
                        )?;
                        return Ok(false);
                    }
                };

                match tools::dispatch_tool(&mut self.session, tool_name, arguments) {
                    Ok(outcome) => {
                        let envelope = tool_call_result(outcome.payload, outcome.is_error);
                        send_response(writer, id, envelope)?;
                    }
                    Err(rpc_err) => {
                        send_error(writer, id, rpc_err.code, rpc_err.message)?;
                    }
                }
                Ok(false)
            }
            "shutdown" => {
                self.shutdown_requested = true;
                send_response(
                    writer,
                    id,
                    JsonValue::object(Vec::<(&str, JsonValue)>::new()),
                )?;
                Ok(true)
            }
            _ => {
                send_error(
                    writer,
                    id,
                    ERR_METHOD_NOT_FOUND,
                    format!("Method not found: {method}"),
                )?;
                Ok(false)
            }
        }
    }

    /// CLI entrypoint for `luna mcp [options]`.
    pub fn run_cli(args: Vec<OsString>) -> ExitCode {
        let request = match parse_cli_args(args) {
            Ok(req) => req,
            Err(err) => {
                eprintln!("luna mcp: {err}");
                return ExitCode::from(2);
            }
        };
        match request {
            CliRequest::Help => {
                print!("{}", mcp_help());
                ExitCode::SUCCESS
            }
            CliRequest::Version => {
                println!("luna mcp {LUNA_MCP_VERSION}");
                ExitCode::SUCCESS
            }
            CliRequest::Serve {
                workspace,
                sysroot,
                cache_dir,
            } => {
                let workspace_root = match workspace {
                    Some(dir) => dir,
                    None => match std::env::current_dir() {
                        Ok(cwd) => cwd,
                        Err(err) => {
                            eprintln!("luna mcp: failed to determine current directory: {err}");
                            return ExitCode::FAILURE;
                        }
                    },
                };
                let mut server = McpServer::new(workspace_root, sysroot, cache_dir);
                match server.run_stdio() {
                    Ok(0) => ExitCode::SUCCESS,
                    Ok(code) => ExitCode::from(code as u8),
                    Err(err) => {
                        eprintln!("luna mcp: fatal I/O error: {err}");
                        ExitCode::FAILURE
                    }
                }
            }
        }
    }
}

pub fn mcp_help() -> String {
    format!(
        "\
Usage: luna mcp [options]
Native Model Context Protocol (MCP) stdio server for Flurry (luna {LUNA_MCP_VERSION})

  --workspace <DIR>        Workspace root directory (default: current directory)
  --sysroot <DIR>          Explicit Flurry library directory
  --cache-dir <DIR>        Explicit `.flimg` / artifact cache directory
  -h, --help               Print help
  -V, --version            Print version

Communicates over stdio using newline-delimited JSON-RPC 2.0 (NDJSON).
All server diagnostics are written exclusively to stderr.\n"
    )
}

#[derive(Debug, PartialEq, Eq)]
enum CliRequest {
    Help,
    Version,
    Serve {
        workspace: Option<PathBuf>,
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
    },
}

fn parse_cli_args(args: Vec<OsString>) -> Result<CliRequest, String> {
    let mut workspace: Option<PathBuf> = None;
    let mut sysroot: Option<PathBuf> = None;
    let mut cache_dir: Option<PathBuf> = None;
    let mut iter = args.into_iter();

    while let Some(arg) = iter.next() {
        match arg.to_str() {
            Some("-h" | "--help") => return Ok(CliRequest::Help),
            Some("-V" | "--version") => return Ok(CliRequest::Version),
            Some(flag @ ("--workspace" | "--sysroot" | "--cache-dir")) => {
                let value = iter
                    .next()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| format!("{flag} requires a directory path"))?;
                let slot = match flag {
                    "--workspace" => &mut workspace,
                    "--sysroot" => &mut sysroot,
                    "--cache-dir" => &mut cache_dir,
                    _ => unreachable!(),
                };
                if slot.replace(PathBuf::from(value)).is_some() {
                    return Err(format!("{flag} may only be specified once"));
                }
            }
            Some(s) if s.starts_with("--workspace=") => {
                let val = &s["--workspace=".len()..];
                if val.is_empty() {
                    return Err("--workspace requires a directory path".into());
                }
                if workspace.replace(PathBuf::from(val)).is_some() {
                    return Err("--workspace may only be specified once".into());
                }
            }
            Some(s) if s.starts_with("--sysroot=") => {
                let val = &s["--sysroot=".len()..];
                if val.is_empty() {
                    return Err("--sysroot requires a directory path".into());
                }
                if sysroot.replace(PathBuf::from(val)).is_some() {
                    return Err("--sysroot may only be specified once".into());
                }
            }
            Some(s) if s.starts_with("--cache-dir=") => {
                let val = &s["--cache-dir=".len()..];
                if val.is_empty() {
                    return Err("--cache-dir requires a directory path".into());
                }
                if cache_dir.replace(PathBuf::from(val)).is_some() {
                    return Err("--cache-dir may only be specified once".into());
                }
            }
            _ => {
                return Err(format!(
                    "unrecognized option {arg:?} (try `luna mcp --help`)"
                ));
            }
        }
    }

    Ok(CliRequest::Serve {
        workspace,
        sysroot,
        cache_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn run_script(lines: &[&str]) -> (i32, Vec<JsonValue>) {
        let mut input = String::new();
        for line in lines {
            input.push_str(line);
            input.push('\n');
        }
        let mut reader = Cursor::new(input.as_bytes());
        let mut writer = Vec::new();
        let mut server = McpServer::new(PathBuf::from("."), None, None);
        let code = server.run(&mut reader, &mut writer).unwrap();
        let out = String::from_utf8(writer).unwrap();
        let responses = out
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| JsonValue::parse(l).expect("valid NDJSON response line"))
            .collect();
        (code, responses)
    }

    #[test]
    fn cli_parses_options_and_rejects_invalid_flags() {
        let parse = |args: &[&str]| parse_cli_args(args.iter().map(OsString::from).collect());

        assert_eq!(
            parse(&[]).unwrap(),
            CliRequest::Serve {
                workspace: None,
                sysroot: None,
                cache_dir: None,
            }
        );
        assert_eq!(
            parse(&[
                "--workspace",
                "/tmp/ws",
                "--sysroot=/tmp/lib",
                "--cache-dir",
                "/tmp/cache",
            ])
            .unwrap(),
            CliRequest::Serve {
                workspace: Some(PathBuf::from("/tmp/ws")),
                sysroot: Some(PathBuf::from("/tmp/lib")),
                cache_dir: Some(PathBuf::from("/tmp/cache")),
            }
        );
        assert_eq!(parse(&["--help"]).unwrap(), CliRequest::Help);
        assert_eq!(parse(&["-h"]).unwrap(), CliRequest::Help);
        assert_eq!(parse(&["--version"]).unwrap(), CliRequest::Version);

        for bad in [
            vec!["--workspace"],
            vec!["--sysroot="],
            vec!["--cache-dir"],
            vec!["--workspace", "a", "--workspace", "b"],
            vec!["--sysroot=a", "--sysroot", "b"],
            vec!["--unknown-flag"],
        ] {
            assert!(parse(&bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn full_mcp_lifecycle_initialize_ping_list_errors_and_shutdown() {
        let (code, responses) = run_script(&[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/unknown_event","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"nonexistent/method"}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"nonexistent_tool","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"shutdown"}"#,
            r#"{"jsonrpc":"2.0","id":8,"method":"ping"}"#,
        ]);

        assert_eq!(code, 0);
        // 7 requests processed before shutdown terminates loop (2 notifications produce 0 responses, id 8 is after shutdown).
        assert_eq!(responses.len(), 7);

        // 1: initialize
        assert_eq!(responses[0].get_i64("id"), Some(1));
        let init_res = responses[0].get("result").unwrap();
        assert_eq!(init_res.get_str("protocolVersion"), Some("2025-03-26"));
        assert_eq!(
            init_res.get("serverInfo").and_then(|s| s.get_str("name")),
            Some("luna")
        );

        // 2: ping -> {}
        assert_eq!(responses[1].get_i64("id"), Some(2));
        assert_eq!(
            responses[1].get("result").and_then(|r| r.as_object()),
            Some(&[][..])
        );

        // 3: tools/list -> 16 tools
        assert_eq!(responses[2].get_i64("id"), Some(3));
        let tools_arr = responses[2]
            .get("result")
            .and_then(|r| r.get_array("tools"))
            .unwrap();
        assert_eq!(tools_arr.len(), 16);

        // 4: unknown method -> -32601
        assert_eq!(responses[3].get_i64("id"), Some(4));
        assert_eq!(
            responses[3].get("error").and_then(|e| e.get_i64("code")),
            Some(ERR_METHOD_NOT_FOUND)
        );

        // 5: unknown tool -> -32602
        assert_eq!(responses[4].get_i64("id"), Some(5));
        assert_eq!(
            responses[4].get("error").and_then(|e| e.get_i64("code")),
            Some(ERR_INVALID_PARAMS)
        );

        // 6: missing tool name -> -32602
        assert_eq!(responses[5].get_i64("id"), Some(6));
        assert_eq!(
            responses[5].get("error").and_then(|e| e.get_i64("code")),
            Some(ERR_INVALID_PARAMS)
        );

        // 7: shutdown -> {}
        assert_eq!(responses[6].get_i64("id"), Some(7));
        assert_eq!(
            responses[6].get("result").and_then(|r| r.as_object()),
            Some(&[][..])
        );
    }

    #[test]
    fn parse_error_recovers_and_serves_next_request() {
        let (code, responses) = run_script(&[
            "{broken json",
            r#"{"jsonrpc":"2.0","id":"ok","method":"ping"}"#,
        ]);
        assert_eq!(code, 0);
        assert_eq!(responses.len(), 2);
        assert_eq!(
            responses[0].get("error").and_then(|e| e.get_i64("code")),
            Some(ERR_PARSE)
        );
        assert_eq!(responses[1].get_str("id"), Some("ok"));
        assert!(responses[1].get("result").is_some());
    }

    #[test]
    fn content_length_framed_requests_work_in_server_loop() {
        let req = r#"{"jsonrpc":"2.0","id":99,"method":"ping"}"#;
        let framed = format!("Content-Length: {}\r\n\r\n{}", req.len(), req);
        let mut reader = Cursor::new(framed.as_bytes());
        let mut writer = Vec::new();
        let mut server = McpServer::new(PathBuf::from("."), None, None);
        let code = server.run(&mut reader, &mut writer).unwrap();
        assert_eq!(code, 0);
        let out = String::from_utf8(writer).unwrap();
        assert!(!out.contains("Content-Length"));
        let resp = JsonValue::parse(out.trim()).unwrap();
        assert_eq!(resp.get_i64("id"), Some(99));
        assert!(resp.get("result").is_some());
    }

    #[test]
    fn analyzer_overlays_do_not_leak_between_calls() {
        let mut session = McpSession::new(PathBuf::from("."), None, None);
        let target = normalize_path(Path::new("/tmp/mcp_overlay_leak_test.fl"));
        let mut overlays = BTreeMap::new();
        overlays.insert(target.clone(), "pub fn foo() -> u64 { 1 }".to_owned());

        let saw_overlay = session.with_analyzer_overlays(&overlays, |s| {
            s.analyzer.open_docs.get(&target).map(|d| d.text.clone())
        });
        assert_eq!(saw_overlay.as_deref(), Some("pub fn foo() -> u64 { 1 }"));
        assert!(
            !session.analyzer.open_docs.contains_key(&target),
            "temporary overlay must be removed after tool invocation"
        );
    }

    #[test]
    fn tools_call_returns_matching_text_and_structured_content() {
        let (code, responses) = run_script(&[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"flurry_explain","arguments":{"code":"E1001"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"shutdown"}"#,
        ]);
        assert_eq!(code, 0);
        assert_eq!(responses.len(), 3);

        let call_res = responses[1].get("result").expect("tools/call result");
        assert_eq!(call_res.get_bool("isError"), Some(false));
        let structured = call_res
            .get("structuredContent")
            .expect("structuredContent present");
        let text = call_res
            .get("content")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|item| item.get_str("text"))
            .expect("content[0].text present");
        let parsed_text = JsonValue::parse(text).expect("content[0].text must be valid JSON");
        assert_eq!(&parsed_text, structured);
    }
}
