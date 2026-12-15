//! Resident JSON-RPC 2.0 compiler daemon for `luna serve rpc`.
//!
//! Keeps a single long-lived process with:
//! - a warm `anar::WorkspaceAnalyzer` (sysroot `PackageSetBase` + `SymbolIndex`
//!   + package snapshots shared across requests),
//! - a shared on-disk `.flimg` cache directory, and
//! - a bounded content-addressed in-memory LRU cache for `compiler/check` and
//!   `compiler/dump` responses keyed by SHA-256 input + overlay fingerprints.
//!
//! Transport contract:
//! - Accepts both newline-delimited JSON-RPC 2.0 (NDJSON) and LSP-style
//!   `Content-Length` framed JSON-RPC 2.0 requests on `stdin`.
//! - Writes strictly JSON-RPC 2.0 responses to `stdout`; all logs go to `stderr`.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anar::analysis::{format_text, normalize_path};
use anar::json::JsonValue;
use anar::rpc::{RequestId, RpcMessage};
use flurry_hash::Sha256;

use crate::agent::explain::{explain_to_json, list_codes_to_json};
use crate::agent::format::check_report_to_json;
use crate::agent::inspect::{eval_expression, filter_dump_by_item, inspect_item, inspect_verify};
use crate::agent::outline::{OutlineOptions, outline_path, render_outline_flurry};
use crate::agent::overlay::{FileOverlays, materialize_overlay_workspace};
use crate::agent::query::{query_def, query_impls, query_refs, query_symbol, query_type};
use crate::agent::test_render::test_report_to_json;
use crate::fcu_driver::{
    FcuBuildOptions, FlimgBuildContext, build_path_fcu, check_path_fcu_with_context,
    dump_ast_or_hir, dump_iir_path_fcu_with_options, test_path_fcu,
};
use crate::mcp::McpSession;
use crate::mcp::protocol::{
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE, IncomingMessage,
    read_mcp_message, send_error, send_response,
};
use crate::package_stream::fingerprint_inputs;

pub const SERVE_RPC_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_RPC_CACHE_ENTRIES: usize = 16;

#[derive(Clone)]
struct RpcCacheEntry {
    fingerprint: [u8; 32],
    payload: JsonValue,
}

struct RpcLruCache {
    capacity: usize,
    entries: VecDeque<RpcCacheEntry>,
    hits: u64,
    misses: u64,
}

impl RpcLruCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: VecDeque::with_capacity(capacity.min(64)),
            hits: 0,
            misses: 0,
        }
    }

    fn get(&mut self, fingerprint: &[u8; 32]) -> Option<JsonValue> {
        if self.capacity == 0 {
            self.misses += 1;
            return None;
        }
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| &e.fingerprint == fingerprint)
        {
            let entry = self.entries.remove(pos)?;
            let val = entry.payload.clone();
            self.entries.push_front(entry);
            self.hits += 1;
            Some(val)
        } else {
            self.misses += 1;
            None
        }
    }

    fn insert(&mut self, fingerprint: [u8; 32], payload: JsonValue) {
        if self.capacity == 0 {
            return;
        }
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.fingerprint == fingerprint)
        {
            self.entries.remove(pos);
        }
        while self.entries.len() >= self.capacity {
            self.entries.pop_back();
        }
        self.entries.push_front(RpcCacheEntry {
            fingerprint,
            payload,
        });
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Resident JSON-RPC 2.0 compiler server for `luna serve rpc`.
pub struct ServeRpcServer {
    pub session: McpSession,
    cache: RpcLruCache,
    started_at: Instant,
    requests_served: u64,
    initialized: bool,
    shutdown_requested: bool,
}

impl ServeRpcServer {
    pub fn new(
        workspace_root: PathBuf,
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
        cache_entries: usize,
        jobs: Option<usize>,
    ) -> Self {
        let mut session = McpSession::new(workspace_root, sysroot, cache_dir);
        if let Some(j) = jobs {
            session.jobs = j.max(1);
        }
        Self {
            session,
            cache: RpcLruCache::new(cache_entries),
            started_at: Instant::now(),
            requests_served: 0,
            initialized: false,
            shutdown_requested: false,
        }
    }

    /// Run the resident JSON-RPC 2.0 server loop over `stdin`/`stdout`.
    pub fn run_stdio(&mut self) -> io::Result<i32> {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut reader = BufReader::new(stdin.lock());
        let mut writer = BufWriter::new(stdout.lock());
        self.run(&mut reader, &mut writer)
    }

    /// Run the deterministic JSON-RPC 2.0 loop over generic streams.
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
                IncomingMessage::Message(RpcMessage::Response { .. }) => {}
                IncomingMessage::Message(RpcMessage::Notification { method, params }) => {
                    if self.handle_notification(&method, &params) {
                        return Ok(if self.shutdown_requested { 0 } else { 1 });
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

    fn handle_notification(&mut self, method: &str, params: &JsonValue) -> bool {
        match method {
            "initialized" | "notifications/initialized" => {
                self.initialized = true;
                false
            }
            "workspace/notifyChanged" => {
                self.apply_workspace_changes(params);
                false
            }
            "exit" => true,
            _ => false,
        }
    }

    fn apply_workspace_changes(&mut self, params: &JsonValue) {
        self.cache.clear();
        if let Some(paths) = params.get_array("paths") {
            let mut full_invalidation = false;
            for item in paths {
                let Some(raw) = item.as_str() else {
                    continue;
                };
                let path = self.session.resolve_required_path(raw);
                let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if fname == "package.fl" || fname == "flurry.toml" {
                    full_invalidation = true;
                    break;
                }
                self.session.analyzer.invalidate_file_package(&path);
            }
            if full_invalidation {
                self.session.analyzer.invalidate_snapshots_only();
            }
        } else {
            self.session.analyzer.invalidate_snapshots_only();
        }
    }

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
        self.requests_served += 1;

        match method {
            "initialize" => {
                if let Some(ws) = params.get_str("workspace") {
                    let root = normalize_path(Path::new(ws));
                    self.session.workspace_root = root.clone();
                    self.session.analyzer.set_workspace_roots(vec![root]);
                }
                if let Some(sr) = params.get_str("sysroot") {
                    let norm = normalize_path(Path::new(sr));
                    self.session.sysroot = Some(norm.clone());
                    self.session.analyzer.set_sysroot_override(Some(norm));
                }
                self.initialized = true;
                let res = JsonValue::object([
                    ("protocolVersion", JsonValue::from("luna-serve-rpc/1")),
                    (
                        "serverInfo",
                        JsonValue::object([
                            ("name", JsonValue::from("luna")),
                            ("version", JsonValue::from(SERVE_RPC_VERSION)),
                        ]),
                    ),
                    (
                        "capabilities",
                        JsonValue::object([
                            ("check", JsonValue::Bool(true)),
                            ("build", JsonValue::Bool(true)),
                            ("test", JsonValue::Bool(true)),
                            ("dump", JsonValue::Bool(true)),
                            ("outline", JsonValue::Bool(true)),
                            ("query", JsonValue::Bool(true)),
                            ("inspect", JsonValue::Bool(true)),
                            ("eval", JsonValue::Bool(true)),
                            ("format", JsonValue::Bool(true)),
                            ("explain", JsonValue::Bool(true)),
                            ("overlays", JsonValue::Bool(true)),
                            ("lruCache", JsonValue::Bool(self.cache.capacity > 0)),
                        ]),
                    ),
                ]);
                send_response(writer, id, res)?;
                Ok(false)
            }
            "ping" => {
                send_response(
                    writer,
                    id,
                    JsonValue::object([("ok", JsonValue::Bool(true))]),
                )?;
                Ok(false)
            }
            "stats" => {
                let res = JsonValue::object([
                    ("ok", JsonValue::Bool(true)),
                    (
                        "requests_served",
                        JsonValue::Int(self.requests_served as i64),
                    ),
                    ("cache_capacity", JsonValue::from(self.cache.capacity)),
                    ("cache_entries", JsonValue::from(self.cache.entries.len())),
                    ("cache_hits", JsonValue::Int(self.cache.hits as i64)),
                    ("cache_misses", JsonValue::Int(self.cache.misses as i64)),
                    (
                        "sysroot_builds",
                        JsonValue::from(self.session.analyzer.sysroot_build_count()),
                    ),
                    (
                        "sysroot_cache_hits",
                        JsonValue::from(self.session.analyzer.sysroot_cache_hit_count()),
                    ),
                    (
                        "uptime_ms",
                        JsonValue::Float(self.started_at.elapsed().as_secs_f64() * 1000.0),
                    ),
                ]);
                send_response(writer, id, res)?;
                Ok(false)
            }
            "cache/clear" => {
                self.cache.clear();
                self.session.analyzer.invalidate_snapshots_only();
                send_response(
                    writer,
                    id,
                    JsonValue::object([("ok", JsonValue::Bool(true))]),
                )?;
                Ok(false)
            }
            "workspace/notifyChanged" => {
                self.apply_workspace_changes(params);
                send_response(
                    writer,
                    id,
                    JsonValue::object([("ok", JsonValue::Bool(true))]),
                )?;
                Ok(false)
            }
            "shutdown" => {
                self.shutdown_requested = true;
                send_response(
                    writer,
                    id,
                    JsonValue::object([("ok", JsonValue::Bool(true))]),
                )?;
                Ok(true)
            }
            "compiler/check" => {
                match self.handle_check(params) {
                    Ok(v) => send_response(writer, id, v)?,
                    Err((code, msg)) => send_error(writer, id, code, msg)?,
                }
                Ok(false)
            }
            "compiler/build" => {
                match self.handle_build(params) {
                    Ok(v) => send_response(writer, id, v)?,
                    Err((code, msg)) => send_error(writer, id, code, msg)?,
                }
                Ok(false)
            }
            "compiler/test" => {
                match self.handle_test(params) {
                    Ok(v) => send_response(writer, id, v)?,
                    Err((code, msg)) => send_error(writer, id, code, msg)?,
                }
                Ok(false)
            }
            "compiler/dump" => {
                match self.handle_dump(params) {
                    Ok(v) => send_response(writer, id, v)?,
                    Err((code, msg)) => send_error(writer, id, code, msg)?,
                }
                Ok(false)
            }
            "compiler/outline" => {
                match self.handle_outline(params) {
                    Ok(v) => send_response(writer, id, v)?,
                    Err((code, msg)) => send_error(writer, id, code, msg)?,
                }
                Ok(false)
            }
            "compiler/query" => {
                match self.handle_query(params) {
                    Ok(v) => send_response(writer, id, v)?,
                    Err((code, msg)) => send_error(writer, id, code, msg)?,
                }
                Ok(false)
            }
            "compiler/inspect" => {
                match self.handle_inspect(params) {
                    Ok(v) => send_response(writer, id, v)?,
                    Err((code, msg)) => send_error(writer, id, code, msg)?,
                }
                Ok(false)
            }
            "compiler/eval" => {
                match self.handle_eval(params) {
                    Ok(v) => send_response(writer, id, v)?,
                    Err((code, msg)) => send_error(writer, id, code, msg)?,
                }
                Ok(false)
            }
            "compiler/format" => {
                match self.handle_format(params) {
                    Ok(v) => send_response(writer, id, v)?,
                    Err((code, msg)) => send_error(writer, id, code, msg)?,
                }
                Ok(false)
            }
            "compiler/explain" => {
                match self.handle_explain(params) {
                    Ok(v) => send_response(writer, id, v)?,
                    Err((code, msg)) => send_error(writer, id, code, msg)?,
                }
                Ok(false)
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

    fn parse_overlays(&self, params: &JsonValue) -> Result<FileOverlays, (i64, String)> {
        let mut overlays = FileOverlays::new();
        let Some(val) = params.get("overlays") else {
            return Ok(overlays);
        };
        if matches!(val, JsonValue::Null) {
            return Ok(overlays);
        }
        if let Some(entries) = val.as_object() {
            for (k, v) in entries {
                let Some(text) = v.as_str() else {
                    return Err((
                        ERR_INVALID_PARAMS,
                        format!("overlay content for '{k}' must be a string"),
                    ));
                };
                overlays.insert(self.session.resolve_required_path(k), text.to_owned());
            }
            return Ok(overlays);
        }
        if let Some(arr) = val.as_array() {
            for item in arr {
                let Some(path) = item.get_str("path") else {
                    return Err((
                        ERR_INVALID_PARAMS,
                        "overlay array item requires string 'path'".into(),
                    ));
                };
                let Some(content) = item.get_str("content") else {
                    return Err((
                        ERR_INVALID_PARAMS,
                        "overlay array item requires string 'content'".into(),
                    ));
                };
                overlays.insert(self.session.resolve_required_path(path), content.to_owned());
            }
            return Ok(overlays);
        }
        Err((
            ERR_INVALID_PARAMS,
            "'overlays' must be a JSON object or array of {path, content}".into(),
        ))
    }

    fn compute_cache_key(
        &self,
        entry: &Path,
        tag: &str,
        sysroot: Option<&Path>,
        overlays: &FileOverlays,
        extra: &str,
    ) -> Result<[u8; 32], String> {
        let (base_fp, _) = fingerprint_inputs(entry, &[], tag, sysroot)?;
        let mut hasher = Sha256::new();
        hasher.update(&base_fp);
        hasher.update(b"\0extra:");
        hasher.update(extra.as_bytes());
        hasher.update(b"\0overlays:");
        for (p, text) in &overlays.entries {
            hasher.update(p.to_string_lossy().as_bytes());
            hasher.update(b"\0");
            hasher.update(&(text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
        Ok(hasher.finalize())
    }

    fn handle_check(&mut self, params: &JsonValue) -> Result<JsonValue, (i64, String)> {
        let target = self.session.resolve_path(params.get_str("path"));
        let overlays = self.parse_overlays(params)?;
        let max_diagnostics = params
            .get_i64("max_diagnostics")
            .and_then(|v| usize::try_from(v).ok());
        let sysroot = self
            .session
            .resolve_effective_sysroot(&target)
            .map_err(|e| (ERR_INVALID_PARAMS, e))?;

        let extra_key = format!("max_diag={max_diagnostics:?}");
        let fp = self
            .compute_cache_key(&target, "rpc:check", Some(&sysroot), &overlays, &extra_key)
            .map_err(|e| (ERR_INVALID_PARAMS, e))?;

        let t0 = Instant::now();
        if let Some(cached) = self.cache.get(&fp) {
            return Ok(inject_reuse_fields(
                cached,
                true,
                t0.elapsed().as_secs_f64() * 1000.0,
            ));
        }

        let mat = if !overlays.is_empty() {
            Some(
                materialize_overlay_workspace(&target, &overlays)
                    .map_err(|e| (ERR_INVALID_PARAMS, e))?,
            )
        } else {
            None
        };
        let effective = mat
            .as_ref()
            .map(|m| m.effective_entry.as_path())
            .unwrap_or(target.as_path());
        let build_ctx = FlimgBuildContext::default();
        let report = check_path_fcu_with_context(
            effective,
            &sysroot,
            &self.session.cache_dir,
            self.session.jobs,
            None,
            &build_ctx,
        )
        .map_err(|e| (ERR_INVALID_PARAMS, e))?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let payload = check_report_to_json(&report, max_diagnostics);
        self.cache.insert(fp, payload.clone());
        Ok(inject_reuse_fields(payload, false, elapsed_ms))
    }

    fn handle_build(&mut self, params: &JsonValue) -> Result<JsonValue, (i64, String)> {
        let target = self.session.resolve_path(params.get_str("path"));
        let overlays = self.parse_overlays(params)?;
        let Some(output_raw) = params.get_str("output") else {
            return Err((
                ERR_INVALID_PARAMS,
                "compiler/build requires string 'output'".into(),
            ));
        };
        let output = self.session.resolve_required_path(output_raw);
        let entry_name = params.get_str("entry").unwrap_or("main");
        let opt_level = match params.get_i64("opt_level").unwrap_or(0) {
            0 => fcu_iir::OptimizationLevel::O0,
            1 => fcu_iir::OptimizationLevel::O1,
            2 => fcu_iir::OptimizationLevel::O2,
            3 => fcu_iir::OptimizationLevel::O3,
            other => {
                return Err((
                    ERR_INVALID_PARAMS,
                    format!("invalid opt_level `{other}` (expected 0..=3)"),
                ));
            }
        };
        let sysroot = self
            .session
            .resolve_effective_sysroot(&target)
            .map_err(|e| (ERR_INVALID_PARAMS, e))?;

        let mat = if !overlays.is_empty() {
            Some(
                materialize_overlay_workspace(&target, &overlays)
                    .map_err(|e| (ERR_INVALID_PARAMS, e))?,
            )
        } else {
            None
        };
        let effective = mat
            .as_ref()
            .map(|m| m.effective_entry.as_path())
            .unwrap_or(target.as_path());
        let t0 = Instant::now();
        let opts = FcuBuildOptions {
            entry_fn: Some(entry_name.to_owned()),
            opt_level,
            jobs: self.session.jobs,
            ..Default::default()
        };
        match build_path_fcu(effective, &sysroot, &self.session.cache_dir, &output, opts) {
            Ok(report) => Ok(JsonValue::object([
                ("ok", JsonValue::Bool(true)),
                (
                    "output",
                    JsonValue::from(report.output_path.to_string_lossy().into_owned()),
                ),
                ("cgu_count", JsonValue::from(report.cgu_count)),
                (
                    "monomorphized_fns",
                    JsonValue::from(report.mono_units_count),
                ),
                (
                    "elapsed_ms",
                    JsonValue::Float(t0.elapsed().as_secs_f64() * 1000.0),
                ),
            ])),
            Err(err) => Ok(JsonValue::object([
                ("ok", JsonValue::Bool(false)),
                ("error", JsonValue::from(err)),
                (
                    "elapsed_ms",
                    JsonValue::Float(t0.elapsed().as_secs_f64() * 1000.0),
                ),
            ])),
        }
    }

    fn handle_test(&mut self, params: &JsonValue) -> Result<JsonValue, (i64, String)> {
        let target = self.session.resolve_path(params.get_str("path"));
        let overlays = self.parse_overlays(params)?;
        let filter = params.get_str("filter");
        let list_only = params.get_bool("list_only").unwrap_or(false);
        let opt_level = match params.get_i64("opt_level").unwrap_or(0) {
            0 => fcu_iir::OptimizationLevel::O0,
            1 => fcu_iir::OptimizationLevel::O1,
            2 => fcu_iir::OptimizationLevel::O2,
            3 => fcu_iir::OptimizationLevel::O3,
            other => {
                return Err((
                    ERR_INVALID_PARAMS,
                    format!("invalid opt_level `{other}` (expected 0..=3)"),
                ));
            }
        };
        let sysroot = self
            .session
            .resolve_effective_sysroot(&target)
            .map_err(|e| (ERR_INVALID_PARAMS, e))?;

        let mat = if !overlays.is_empty() {
            Some(
                materialize_overlay_workspace(&target, &overlays)
                    .map_err(|e| (ERR_INVALID_PARAMS, e))?,
            )
        } else {
            None
        };
        let effective = mat
            .as_ref()
            .map(|m| m.effective_entry.as_path())
            .unwrap_or(target.as_path());
        let opts = FcuBuildOptions {
            opt_level,
            jobs: self.session.jobs,
            filter: filter.map(str::to_owned),
            list_only,
            ..Default::default()
        };
        let test_out_dir = self.session.cache_dir.join("serve_rpc_tests");
        let _ = fs::create_dir_all(&test_out_dir);
        match test_path_fcu(
            effective,
            &sysroot,
            &self.session.cache_dir,
            &test_out_dir,
            opts,
        ) {
            Ok(report) => Ok(test_report_to_json(&report, list_only)),
            Err(err) => Ok(JsonValue::object([
                ("ok", JsonValue::Bool(false)),
                ("error", JsonValue::from(err)),
            ])),
        }
    }

    fn handle_dump(&mut self, params: &JsonValue) -> Result<JsonValue, (i64, String)> {
        let target = self.session.resolve_path(params.get_str("path"));
        let overlays = self.parse_overlays(params)?;
        let emit = params.get_str("emit").unwrap_or("hir");
        if !matches!(emit, "ast" | "hir" | "iir") {
            return Err((
                ERR_INVALID_PARAMS,
                format!("unsupported dump emit `{emit}`; expected ast, hir, or iir"),
            ));
        }
        let item = params.get_str("item");
        let max_lines = params
            .get_i64("max_lines")
            .and_then(|v| usize::try_from(v).ok());
        let sysroot = if emit == "iir" {
            Some(
                self.session
                    .resolve_effective_sysroot(&target)
                    .map_err(|e| (ERR_INVALID_PARAMS, e))?,
            )
        } else {
            self.session.sysroot.clone()
        };
        let extra = format!("emit={emit}|item={item:?}|max={max_lines:?}");
        let fp = self
            .compute_cache_key(&target, "rpc:dump", sysroot.as_deref(), &overlays, &extra)
            .map_err(|e| (ERR_INVALID_PARAMS, e))?;

        let t0 = Instant::now();
        if let Some(cached) = self.cache.get(&fp) {
            return Ok(inject_reuse_fields(
                cached,
                true,
                t0.elapsed().as_secs_f64() * 1000.0,
            ));
        }

        let mat = if !overlays.is_empty() {
            Some(
                materialize_overlay_workspace(&target, &overlays)
                    .map_err(|e| (ERR_INVALID_PARAMS, e))?,
            )
        } else {
            None
        };
        let effective = mat
            .as_ref()
            .map(|m| m.effective_entry.as_path())
            .unwrap_or(target.as_path());
        let raw_dump = match emit {
            "ast" => dump_ast_or_hir(effective, true),
            "hir" => dump_ast_or_hir(effective, false),
            "iir" => {
                let build_ctx = FlimgBuildContext::default();
                dump_iir_path_fcu_with_options(
                    effective,
                    sysroot.as_deref().unwrap(),
                    &self.session.cache_dir,
                    self.session.jobs,
                    None,
                    &build_ctx,
                )
            }
            _ => unreachable!(),
        };
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        match raw_dump {
            Ok(text) => {
                let (filtered, truncated) = filter_dump_by_item(emit, &text, item, max_lines);
                let payload = JsonValue::object([
                    ("ok", JsonValue::Bool(true)),
                    ("emit", JsonValue::from(emit)),
                    ("truncated", JsonValue::Bool(truncated)),
                    ("content", JsonValue::from(filtered)),
                ]);
                self.cache.insert(fp, payload.clone());
                Ok(inject_reuse_fields(payload, false, elapsed_ms))
            }
            Err(err) => Ok(JsonValue::object([
                ("ok", JsonValue::Bool(false)),
                ("emit", JsonValue::from(emit)),
                ("error", JsonValue::from(err)),
                ("reused", JsonValue::Bool(false)),
                ("elapsed_ms", JsonValue::Float(elapsed_ms)),
            ])),
        }
    }

    fn handle_outline(&mut self, params: &JsonValue) -> Result<JsonValue, (i64, String)> {
        let target = self.session.resolve_path(params.get_str("path"));
        let overlays = self.parse_overlays(params)?;
        let opts = OutlineOptions {
            include_private: params.get_bool("include_private").unwrap_or(false),
            max_items: params
                .get_i64("max_items")
                .and_then(|v| usize::try_from(v).ok()),
            expand_macros: params.get_bool("expand_macros").unwrap_or(true),
        };
        let format = params.get_str("format").unwrap_or("json");
        let json = outline_path(&target, &overlays, &opts).map_err(|e| (ERR_INVALID_PARAMS, e))?;
        if format == "flurry" {
            let rendered = render_outline_flurry(&json);
            Ok(JsonValue::object([
                ("ok", JsonValue::Bool(true)),
                ("format", JsonValue::from("flurry")),
                ("outline", JsonValue::from(rendered)),
            ]))
        } else {
            Ok(json)
        }
    }

    fn handle_query(&mut self, params: &JsonValue) -> Result<JsonValue, (i64, String)> {
        let Some(kind) = params.get_str("kind") else {
            return Err((
                ERR_INVALID_PARAMS,
                "compiler/query requires 'kind' (symbol|def|refs|impls|type)".into(),
            ));
        };
        let overlays = self.parse_overlays(params)?;
        let overlay_map: BTreeMap<PathBuf, String> = overlays.entries.clone();
        match kind {
            "symbol" => {
                let pattern = params.get_str("pattern").unwrap_or("");
                let root = self.session.resolve_path(params.get_str("path"));
                let max_results = params
                    .get_i64("max_results")
                    .and_then(|v| usize::try_from(v).ok());
                self.session
                    .with_analyzer_overlays(&overlay_map, |sess| {
                        query_symbol(&mut sess.analyzer, &root, pattern, max_results)
                    })
                    .map_err(|e| (ERR_INVALID_PARAMS, e))
            }
            "def" => {
                let Some(file_raw) = params.get_str("file") else {
                    return Err((ERR_INVALID_PARAMS, "query def requires 'file'".into()));
                };
                let line = params.get_i64("line").unwrap_or(1).max(1) as usize;
                let col = params.get_i64("col").unwrap_or(1).max(1) as usize;
                let file = self.session.resolve_required_path(file_raw);
                query_def(&mut self.session.analyzer, &file, line, col, &overlays)
                    .map_err(|e| (ERR_INVALID_PARAMS, e))
            }
            "refs" => {
                let Some(target) = params.get_str("target") else {
                    return Err((ERR_INVALID_PARAMS, "query refs requires 'target'".into()));
                };
                let root = self.session.resolve_path(params.get_str("path"));
                let max_results = params
                    .get_i64("max_results")
                    .and_then(|v| usize::try_from(v).ok());
                query_refs(
                    &mut self.session.analyzer,
                    &root,
                    target,
                    max_results,
                    &overlays,
                )
                .map_err(|e| (ERR_INVALID_PARAMS, e))
            }
            "impls" => {
                let Some(target) = params.get_str("target") else {
                    return Err((ERR_INVALID_PARAMS, "query impls requires 'target'".into()));
                };
                let root = self.session.resolve_path(params.get_str("path"));
                let why_not = params.get_str("why_not");
                let sysroot = self.session.resolve_effective_sysroot(&root).ok();
                let cache_dir = self.session.cache_dir.clone();
                query_impls(
                    &mut self.session.analyzer,
                    &root,
                    target,
                    why_not,
                    sysroot.as_deref(),
                    Some(cache_dir.as_path()),
                    &overlays,
                )
                .map_err(|e| (ERR_INVALID_PARAMS, e))
            }
            "type" => {
                let Some(file_raw) = params.get_str("file") else {
                    return Err((ERR_INVALID_PARAMS, "query type requires 'file'".into()));
                };
                let line = params.get_i64("line").unwrap_or(1).max(1) as usize;
                let col = params.get_i64("col").unwrap_or(1).max(1) as usize;
                let file = self.session.resolve_required_path(file_raw);
                let sysroot = self.session.resolve_effective_sysroot(&file).ok();
                let cache_dir = self.session.cache_dir.clone();
                query_type(
                    &mut self.session.analyzer,
                    &file,
                    line,
                    col,
                    sysroot.as_deref(),
                    Some(cache_dir.as_path()),
                    &overlays,
                )
                .map_err(|e| (ERR_INVALID_PARAMS, e))
            }
            other => Err((
                ERR_INVALID_PARAMS,
                format!("unsupported query kind `{other}`"),
            )),
        }
    }

    fn handle_inspect(&mut self, params: &JsonValue) -> Result<JsonValue, (i64, String)> {
        let Some(kind) = params.get_str("kind") else {
            return Err((
                ERR_INVALID_PARAMS,
                "compiler/inspect requires 'kind' (item|verify)".into(),
            ));
        };
        let Some(target) = params.get_str("target") else {
            return Err((
                ERR_INVALID_PARAMS,
                "compiler/inspect requires 'target'".into(),
            ));
        };
        let root = self.session.resolve_path(params.get_str("path"));
        let overlays = self.parse_overlays(params)?;
        let sysroot = self
            .session
            .resolve_effective_sysroot(&root)
            .map_err(|e| (ERR_INVALID_PARAMS, e))?;
        match kind {
            "item" => inspect_item(&root, target, &sysroot, &self.session.cache_dir, &overlays)
                .map_err(|e| (ERR_INVALID_PARAMS, e)),
            "verify" => inspect_verify(&root, target, &sysroot, &self.session.cache_dir, &overlays)
                .map_err(|e| (ERR_INVALID_PARAMS, e)),
            other => Err((
                ERR_INVALID_PARAMS,
                format!("unsupported inspect kind `{other}`"),
            )),
        }
    }

    fn handle_eval(&mut self, params: &JsonValue) -> Result<JsonValue, (i64, String)> {
        let Some(expr) = params.get_str("expr") else {
            return Err((
                ERR_INVALID_PARAMS,
                "compiler/eval requires string 'expr'".into(),
            ));
        };
        let pkg = params
            .get_str("pkg")
            .map(|p| self.session.resolve_required_path(p));
        let comptime = params.get_bool("comptime").unwrap_or(false);
        let layout = params.get_bool("layout").unwrap_or(false);
        let overlays = self.parse_overlays(params)?;
        let anchor = pkg
            .as_deref()
            .unwrap_or(self.session.workspace_root.as_path());
        let sysroot = self
            .session
            .resolve_effective_sysroot(anchor)
            .map_err(|e| (ERR_INVALID_PARAMS, e))?;
        eval_expression(
            expr,
            pkg.as_deref(),
            comptime,
            layout,
            &sysroot,
            &self.session.cache_dir,
            &overlays,
        )
        .map_err(|e| (ERR_INVALID_PARAMS, e))
    }

    fn handle_format(&self, params: &JsonValue) -> Result<JsonValue, (i64, String)> {
        let path = self.session.resolve_path(params.get_str("path"));
        let text = if let Some(inline) = params.get_str("text") {
            inline.to_owned()
        } else {
            fs::read_to_string(&path).map_err(|e| {
                (
                    ERR_INVALID_PARAMS,
                    format!("cannot read '{}': {e}", path.display()),
                )
            })?
        };
        let edits = format_text(&path, &text).map_err(|e| (ERR_INVALID_PARAMS, e))?;
        let formatted = if let Some(first) = edits.first() {
            first.get_str("newText").unwrap_or(&text).to_owned()
        } else {
            text.clone()
        };
        Ok(JsonValue::object([
            ("ok", JsonValue::Bool(true)),
            ("changed", JsonValue::Bool(formatted != text)),
            ("formatted", JsonValue::from(formatted)),
        ]))
    }

    fn handle_explain(&self, params: &JsonValue) -> Result<JsonValue, (i64, String)> {
        if params.get_bool("list").unwrap_or(false) || params.get_str("code").is_none() {
            Ok(list_codes_to_json(params.get_str("stage")))
        } else {
            let code = params.get_str("code").unwrap_or("");
            explain_to_json(code).map_err(|e| (ERR_INVALID_PARAMS, e))
        }
    }
}

fn inject_reuse_fields(val: JsonValue, reused: bool, elapsed_ms: f64) -> JsonValue {
    match val {
        JsonValue::Object(mut fields) => {
            fields.retain(|(k, _)| k != "reused" && k != "elapsed_ms");
            fields.push(("reused".to_owned(), JsonValue::Bool(reused)));
            fields.push(("elapsed_ms".to_owned(), JsonValue::Float(elapsed_ms)));
            JsonValue::Object(fields)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn send_ndjson(server: &mut ServeRpcServer, lines: &[&str]) -> Vec<JsonValue> {
        let mut input = String::new();
        for l in lines {
            input.push_str(l);
            input.push('\n');
        }
        let mut out = Vec::new();
        let code = server
            .run(&mut Cursor::new(input.into_bytes()), &mut out)
            .unwrap();
        assert_eq!(code, 0);
        let text = String::from_utf8(out).unwrap();
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| JsonValue::parse(l).expect("valid JSON response"))
            .collect()
    }

    #[test]
    fn serve_rpc_lifecycle_dump_cache_and_invalidation() {
        let dir = std::env::temp_dir().join(format!("luna_serve_rpc_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("main.fl");
        fs::write(&src, "pub fn answer() -> i32 { 42i32 }\n").unwrap();
        let src_escaped = src.to_string_lossy().replace('\\', "\\\\");

        let mut server = ServeRpcServer::new(dir.clone(), None, None, 8, Some(1));
        let reqs = vec![
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_owned(),
            r#"{"jsonrpc":"2.0","id":2,"method":"ping","params":{}}"#.to_owned(),
            format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"compiler/dump","params":{{"path":"{src_escaped}","emit":"ast"}}}}"#
            ),
            format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"compiler/dump","params":{{"path":"{src_escaped}","emit":"ast"}}}}"#
            ),
            r#"{"jsonrpc":"2.0","id":5,"method":"stats","params":{}}"#.to_owned(),
            format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"compiler/format","params":{{"path":"{src_escaped}"}}}}"#
            ),
            r#"{"jsonrpc":"2.0","id":7,"method":"compiler/explain","params":{"list":true}}"#
                .to_owned(),
            r#"{"jsonrpc":"2.0","id":8,"method":"shutdown","params":{}}"#.to_owned(),
        ];
        let refs: Vec<&str> = reqs.iter().map(String::as_str).collect();
        let resps = send_ndjson(&mut server, &refs);
        assert_eq!(resps.len(), 8);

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
            resps[2].get("result").and_then(|r| r.get_bool("reused")),
            Some(false)
        );
        assert_eq!(
            resps[3].get("result").and_then(|r| r.get_bool("reused")),
            Some(true)
        );
        assert_eq!(
            resps[4].get("result").and_then(|r| r.get_i64("cache_hits")),
            Some(1)
        );
        assert_eq!(
            resps[5].get("result").and_then(|r| r.get_bool("ok")),
            Some(true)
        );
        assert!(resps[6].get("result").is_some());
        assert_eq!(
            resps[7].get("result").and_then(|r| r.get_bool("ok")),
            Some(true)
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
