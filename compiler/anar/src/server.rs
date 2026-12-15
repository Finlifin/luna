//! LSP 3.17 JSON-RPC 2.0 server dispatcher for `luna lsp`.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::time::{Duration, Instant};

use crate::analysis::{
    LspDiagnostic, SemanticProvider, WorkspaceAnalyzer, folding_ranges_for_text, format_text,
    normalize_path, selection_ranges_for_text,
};
use crate::index::{semantic_token_modifier, semantic_token_type};
use crate::json::JsonValue;
use crate::position::{LspPosition, apply_content_changes, path_to_uri, uri_to_path};
use crate::rpc::{
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, REQUEST_CANCELLED, RequestId,
    RpcMessage, read_rpc_message, send_error, send_notification, send_response,
};

pub const ANAR_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Debounce window for coalescing rapid `didChange` bursts before re-running package analysis.
const DID_CHANGE_DEBOUNCE: Duration = Duration::from_millis(80);

pub struct LanguageServer {
    pub analyzer: WorkspaceAnalyzer,
    initialized: bool,
    shutdown_requested: bool,
    cancelled_ids: HashSet<RequestId>,
    published_files: BTreeSet<PathBuf>,
    format_enabled: bool,
}

impl LanguageServer {
    pub fn new(sysroot_override: Option<PathBuf>) -> Self {
        Self {
            analyzer: WorkspaceAnalyzer::new(sysroot_override),
            initialized: false,
            shutdown_requested: false,
            cancelled_ids: HashSet::new(),
            published_files: BTreeSet::new(),
            format_enabled: true,
        }
    }

    pub fn with_ignore_name_resolution_errors(mut self, ignore: bool) -> Self {
        self.analyzer.set_ignore_name_resolution_errors(ignore);
        self
    }

    pub fn with_semantic_provider(mut self, provider: Option<Arc<dyn SemanticProvider>>) -> Self {
        self.analyzer.set_semantic_provider(provider);
        self
    }

    /// Run the synchronous JSON-RPC message loop until `exit` or EOF (ideal for deterministic tests).
    /// Returns the process exit code (`0` after clean `shutdown`, `1` if `exit` arrived without `shutdown`).
    pub fn run<R: BufRead, W: Write>(&mut self, reader: &mut R, writer: &mut W) -> io::Result<i32> {
        while let Some(msg) = read_rpc_message(reader)? {
            match msg {
                RpcMessage::Notification { method, params } => {
                    if method == "exit" {
                        return Ok(if self.shutdown_requested { 0 } else { 1 });
                    }
                    self.handle_notification(&method, &params, writer)?;
                }
                RpcMessage::Request { id, method, params } => {
                    if self.cancelled_ids.remove(&id) {
                        send_error(writer, id, REQUEST_CANCELLED, "request cancelled")?;
                        continue;
                    }
                    if self.shutdown_requested && method != "exit" {
                        send_error(writer, id, ERR_INVALID_REQUEST, "server is shutting down")?;
                        continue;
                    }
                    self.handle_request(id, &method, &params, writer)?;
                }
                RpcMessage::Response { .. } => {}
            }
        }
        Ok(0)
    }

    /// Run the live stdio LSP server with a dedicated reader/fast-dispatch thread so
    /// `textDocument/formatting`, `textDocument/foldingRange`, and `$/cancelRequest`
    /// never block behind package HIR analysis, and rapid `didChange` bursts coalesce cleanly.
    pub fn run_stdio(&mut self) -> io::Result<i32> {
        let reader = BufReader::new(io::stdin());
        let writer = BufWriter::new(io::stdout());
        self.run_concurrent(reader, writer)
    }

    /// Concurrent two-thread LSP server loop over generic `Send` streams.
    pub fn run_concurrent<R, W>(&mut self, mut reader: R, writer: W) -> io::Result<i32>
    where
        R: BufRead + Send + 'static,
        W: Write + Send + 'static,
    {
        let writer = Arc::new(Mutex::new(writer));
        let live_docs: Arc<RwLock<BTreeMap<PathBuf, String>>> =
            Arc::new(RwLock::new(BTreeMap::new()));
        let format_enabled = Arc::new(AtomicBool::new(self.format_enabled));
        let shutdown_requested = Arc::new(AtomicBool::new(self.shutdown_requested));
        let cancelled_ids: Arc<Mutex<HashSet<RequestId>>> = Arc::new(Mutex::new(HashSet::new()));

        let (tx, rx) = mpsc::channel::<io::Result<RpcMessage>>();

        let r_writer = Arc::clone(&writer);
        let r_live_docs = Arc::clone(&live_docs);
        let r_format_enabled = Arc::clone(&format_enabled);
        let r_shutdown = Arc::clone(&shutdown_requested);
        let r_cancelled = Arc::clone(&cancelled_ids);

        std::thread::spawn(move || {
            loop {
                match read_rpc_message(&mut reader) {
                    Ok(Some(msg)) => {
                        match &msg {
                            RpcMessage::Notification { method, params } => match method.as_str() {
                                "textDocument/didOpen" => {
                                    if let Some(td) = params.get("textDocument")
                                        && let Some(uri) = td.get_str("uri")
                                        && let Some(text) = td.get_str("text")
                                        && let Some(raw_path) = uri_to_path(uri)
                                    {
                                        let path = normalize_path(&raw_path);
                                        if let Ok(mut guard) = r_live_docs.write() {
                                            guard.insert(path, text.to_owned());
                                        }
                                    }
                                }
                                "textDocument/didChange" => {
                                    if let Some(td) = params.get("textDocument")
                                        && let Some(uri) = td.get_str("uri")
                                        && let Some(changes) = params.get_array("contentChanges")
                                        && let Some(raw_path) = uri_to_path(uri)
                                    {
                                        let path = normalize_path(&raw_path);
                                        if let Ok(mut guard) = r_live_docs.write() {
                                            if let Some(text) = guard.get_mut(&path) {
                                                apply_content_changes(text, changes);
                                            } else if let Some(first) =
                                                changes.last().and_then(|c| c.get_str("text"))
                                            {
                                                guard.insert(path, first.to_owned());
                                            }
                                        }
                                    }
                                }
                                "textDocument/didSave" => {
                                    if let Some(td) = params.get("textDocument")
                                        && let Some(uri) = td.get_str("uri")
                                        && let Some(text) = params.get_str("text")
                                        && let Some(raw_path) = uri_to_path(uri)
                                    {
                                        let path = normalize_path(&raw_path);
                                        if let Ok(mut guard) = r_live_docs.write() {
                                            guard.insert(path, text.to_owned());
                                        }
                                    }
                                }
                                "textDocument/didClose" => {
                                    if let Some(td) = params.get("textDocument")
                                        && let Some(uri) = td.get_str("uri")
                                        && let Some(raw_path) = uri_to_path(uri)
                                    {
                                        let path = normalize_path(&raw_path);
                                        if let Ok(mut guard) = r_live_docs.write() {
                                            guard.remove(&path);
                                        }
                                    }
                                }
                                "$/cancelRequest" => {
                                    if let Some(id_val) = params.get("id")
                                        && let Some(id) = RequestId::from_json(id_val)
                                        && let Ok(mut guard) = r_cancelled.lock()
                                    {
                                        guard.insert(id);
                                    }
                                    continue;
                                }
                                "workspace/didChangeConfiguration" => {
                                    if let Some(settings) =
                                        params.get("settings").and_then(|s| s.get("flurry"))
                                        && let Some(fmt_en) = extract_format_enable(settings)
                                    {
                                        r_format_enabled.store(fmt_en, Ordering::SeqCst);
                                    }
                                }
                                "exit" => {
                                    let _ = tx.send(Ok(msg));
                                    break;
                                }
                                _ => {}
                            },
                            RpcMessage::Request { id, method, params } => {
                                match method.as_str() {
                                    "initialize" => {
                                        if let Some(init_opts) = params.get("initializationOptions")
                                            && let Some(fmt_en) =
                                                extract_init_format_enable(init_opts)
                                        {
                                            r_format_enabled.store(fmt_en, Ordering::SeqCst);
                                        }
                                    }
                                    "shutdown" => {
                                        r_shutdown.store(true, Ordering::SeqCst);
                                    }
                                    // Fast-path: formatting and folding only depend on the live
                                    // buffer text, never on HIR/resolve snapshots. Answering on
                                    // the reader thread guarantees format-on-save finishes in a
                                    // few milliseconds and can never stall behind analysis.
                                    "textDocument/formatting" => {
                                        let is_cancelled = r_cancelled
                                            .lock()
                                            .map(|mut set| set.remove(id))
                                            .unwrap_or(false);
                                        let write_res = if is_cancelled {
                                            with_locked_writer(&r_writer, |w| {
                                                send_error(
                                                    w,
                                                    id.clone(),
                                                    REQUEST_CANCELLED,
                                                    "request cancelled",
                                                )
                                            })
                                        } else if r_shutdown.load(Ordering::SeqCst) {
                                            with_locked_writer(&r_writer, |w| {
                                                send_error(
                                                    w,
                                                    id.clone(),
                                                    ERR_INVALID_REQUEST,
                                                    "server is shutting down",
                                                )
                                            })
                                        } else if !r_format_enabled.load(Ordering::SeqCst) {
                                            with_locked_writer(&r_writer, |w| {
                                                send_response(
                                                    w,
                                                    id.clone(),
                                                    JsonValue::Array(Vec::new()),
                                                )
                                            })
                                        } else if let Some(path) = extract_doc_path(params) {
                                            let norm = normalize_path(&path);
                                            let text = r_live_docs
                                                .read()
                                                .ok()
                                                .and_then(|g| g.get(&norm).cloned())
                                                .or_else(|| fs::read_to_string(&norm).ok());
                                            let edits = match text {
                                                Some(src) => {
                                                    format_text(&norm, &src).unwrap_or_default()
                                                }
                                                None => Vec::new(),
                                            };
                                            with_locked_writer(&r_writer, |w| {
                                                send_response(
                                                    w,
                                                    id.clone(),
                                                    JsonValue::Array(edits),
                                                )
                                            })
                                        } else {
                                            with_locked_writer(&r_writer, |w| {
                                                send_error(
                                                    w,
                                                    id.clone(),
                                                    ERR_INVALID_PARAMS,
                                                    "invalid textDocument",
                                                )
                                            })
                                        };
                                        if let Err(err) = write_res {
                                            let _ = tx.send(Err(err));
                                            break;
                                        }
                                        continue;
                                    }
                                    "textDocument/foldingRange" => {
                                        let is_cancelled = r_cancelled
                                            .lock()
                                            .map(|mut set| set.remove(id))
                                            .unwrap_or(false);
                                        let write_res = if is_cancelled {
                                            with_locked_writer(&r_writer, |w| {
                                                send_error(
                                                    w,
                                                    id.clone(),
                                                    REQUEST_CANCELLED,
                                                    "request cancelled",
                                                )
                                            })
                                        } else if r_shutdown.load(Ordering::SeqCst) {
                                            with_locked_writer(&r_writer, |w| {
                                                send_error(
                                                    w,
                                                    id.clone(),
                                                    ERR_INVALID_REQUEST,
                                                    "server is shutting down",
                                                )
                                            })
                                        } else if let Some(path) = extract_doc_path(params) {
                                            let norm = normalize_path(&path);
                                            let text = r_live_docs
                                                .read()
                                                .ok()
                                                .and_then(|g| g.get(&norm).cloned())
                                                .or_else(|| fs::read_to_string(&norm).ok());
                                            let folds = text
                                                .map(|src| folding_ranges_for_text(&src))
                                                .unwrap_or_default();
                                            with_locked_writer(&r_writer, |w| {
                                                send_response(
                                                    w,
                                                    id.clone(),
                                                    JsonValue::Array(folds),
                                                )
                                            })
                                        } else {
                                            with_locked_writer(&r_writer, |w| {
                                                send_error(
                                                    w,
                                                    id.clone(),
                                                    ERR_INVALID_PARAMS,
                                                    "invalid textDocument",
                                                )
                                            })
                                        };
                                        if let Err(err) = write_res {
                                            let _ = tx.send(Err(err));
                                            break;
                                        }
                                        continue;
                                    }
                                    "textDocument/selectionRange" => {
                                        let is_cancelled = r_cancelled
                                            .lock()
                                            .map(|mut set| set.remove(id))
                                            .unwrap_or(false);
                                        let write_res = if is_cancelled {
                                            with_locked_writer(&r_writer, |w| {
                                                send_error(
                                                    w,
                                                    id.clone(),
                                                    REQUEST_CANCELLED,
                                                    "request cancelled",
                                                )
                                            })
                                        } else if r_shutdown.load(Ordering::SeqCst) {
                                            with_locked_writer(&r_writer, |w| {
                                                send_error(
                                                    w,
                                                    id.clone(),
                                                    ERR_INVALID_REQUEST,
                                                    "server is shutting down",
                                                )
                                            })
                                        } else if let Some((path, positions)) =
                                            extract_doc_positions(params)
                                        {
                                            let norm = normalize_path(&path);
                                            let text = r_live_docs
                                                .read()
                                                .ok()
                                                .and_then(|g| g.get(&norm).cloned())
                                                .or_else(|| fs::read_to_string(&norm).ok());
                                            let ranges = text
                                                .map(|src| {
                                                    selection_ranges_for_text(&src, &positions)
                                                })
                                                .unwrap_or_default();
                                            with_locked_writer(&r_writer, |w| {
                                                send_response(
                                                    w,
                                                    id.clone(),
                                                    JsonValue::Array(ranges),
                                                )
                                            })
                                        } else {
                                            with_locked_writer(&r_writer, |w| {
                                                send_error(
                                                    w,
                                                    id.clone(),
                                                    ERR_INVALID_PARAMS,
                                                    "invalid textDocument or positions",
                                                )
                                            })
                                        };
                                        if let Err(err) = write_res {
                                            let _ = tx.send(Err(err));
                                            break;
                                        }
                                        continue;
                                    }
                                    _ => {}
                                }
                            }
                            RpcMessage::Response { .. } => {}
                        }

                        if tx.send(Ok(msg)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        break;
                    }
                }
            }
        });

        let mut queue: VecDeque<RpcMessage> = VecDeque::new();
        let mut dirty_files: BTreeSet<PathBuf> = BTreeSet::new();
        let mut debounce_deadline: Option<Instant> = None;
        let mut eof = false;

        loop {
            // Drain all immediately available messages from the reader thread.
            while !eof {
                match rx.try_recv() {
                    Ok(Ok(msg)) => queue.push_back(msg),
                    Ok(Err(err)) => return Err(err),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        eof = true;
                        break;
                    }
                }
            }

            if queue.is_empty() {
                if !dirty_files.is_empty() {
                    let wait = debounce_deadline
                        .map(|dl| dl.saturating_duration_since(Instant::now()))
                        .unwrap_or(Duration::ZERO);
                    if !wait.is_zero() && !eof {
                        match rx.recv_timeout(wait) {
                            Ok(Ok(msg)) => {
                                queue.push_back(msg);
                                continue;
                            }
                            Ok(Err(err)) => return Err(err),
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
                                eof = true;
                            }
                        }
                    }
                    self.flush_dirty_packages(&mut dirty_files, &writer)?;
                    debounce_deadline = None;
                    if eof {
                        return Ok(0);
                    }
                    continue;
                }

                if eof {
                    return Ok(0);
                }

                match rx.recv() {
                    Ok(Ok(msg)) => queue.push_back(msg),
                    Ok(Err(err)) => return Err(err),
                    Err(_) => return Ok(0),
                }
                continue;
            }

            // Coalesce any leading buffer-update notifications in O(1) before handling requests.
            while let Some(front) = queue.front() {
                let is_buffer_notif = matches!(
                    front,
                    RpcMessage::Notification { method, .. }
                        if matches!(
                            method.as_str(),
                            "textDocument/didOpen"
                                | "textDocument/didChange"
                                | "textDocument/didSave"
                                | "textDocument/didClose"
                                | "initialized"
                                | "$/setTrace"
                        )
                );
                if !is_buffer_notif {
                    break;
                }
                let Some(RpcMessage::Notification { method, params }) = queue.pop_front() else {
                    break;
                };
                match method.as_str() {
                    "initialized" => {
                        self.initialized = true;
                    }
                    "$/setTrace" => {}
                    "textDocument/didOpen" => {
                        if let Some(td) = params.get("textDocument")
                            && let Some(uri) = td.get_str("uri")
                            && let Some(text) = td.get_str("text")
                        {
                            let version = td.get_i64("version").unwrap_or(0);
                            if let Some(path) =
                                self.analyzer
                                    .apply_open_document(uri, version, text.to_owned())
                            {
                                dirty_files.insert(path);
                                debounce_deadline = Some(Instant::now());
                            }
                        }
                    }
                    "textDocument/didChange" => {
                        if let Some(td) = params.get("textDocument")
                            && let Some(uri) = td.get_str("uri")
                            && let Some(changes) = params.get_array("contentChanges")
                        {
                            let version = td.get_i64("version").unwrap_or(0);
                            if let Some(path) =
                                self.analyzer.apply_change_document(uri, version, changes)
                            {
                                dirty_files.insert(path);
                                debounce_deadline = Some(Instant::now() + DID_CHANGE_DEBOUNCE);
                            }
                        }
                    }
                    "textDocument/didSave" => {
                        if let Some(td) = params.get("textDocument")
                            && let Some(uri) = td.get_str("uri")
                        {
                            let text = params.get_str("text").map(str::to_owned);
                            if let Some((path, needs_reanalysis)) =
                                self.analyzer.apply_save_document(uri, text)
                                && needs_reanalysis
                            {
                                dirty_files.insert(path);
                                debounce_deadline = Some(Instant::now());
                            }
                        }
                    }
                    "textDocument/didClose" => {
                        if let Some(td) = params.get("textDocument")
                            && let Some(uri) = td.get_str("uri")
                            && let Some(path) = self.analyzer.apply_close_document(uri)
                        {
                            if path.exists() {
                                dirty_files.insert(path);
                                debounce_deadline = Some(Instant::now());
                            } else {
                                dirty_files.remove(&path);
                                self.published_files.remove(&path);
                                with_locked_writer(&writer, |w| {
                                    self.publish_file_diagnostics(&path, &[], w)
                                })?;
                            }
                        }
                    }
                    _ => {}
                }
            }

            let Some(msg) = queue.pop_front() else {
                continue;
            };

            match msg {
                RpcMessage::Notification { method, params } => {
                    if method == "exit" {
                        return Ok(if self.shutdown_requested { 0 } else { 1 });
                    }
                    match method.as_str() {
                        "workspace/didChangeConfiguration" => {
                            let sysroot_changed = params
                                .get("settings")
                                .and_then(|s| s.get("flurry"))
                                .is_some_and(|f| self.apply_flurry_settings(f));
                            format_enabled.store(self.format_enabled, Ordering::SeqCst);
                            if sysroot_changed {
                                self.analyzer.invalidate_snapshots_only();
                                for p in self.analyzer.open_docs.keys().cloned() {
                                    dirty_files.insert(p);
                                }
                                debounce_deadline = Some(Instant::now());
                            } else {
                                // Only diagnostic filter / format flag changed: republish
                                // immediately from cached snapshots without re-analyzing!
                                with_locked_writer(&writer, |w| {
                                    self.republish_open_diagnostics(w)
                                })?;
                            }
                        }
                        "workspace/didChangeWorkspaceFolders" => {
                            self.apply_workspace_folder_changes(&params);
                            self.analyzer.invalidate_snapshots_only();
                            for p in self.analyzer.open_docs.keys().cloned() {
                                dirty_files.insert(p);
                            }
                            debounce_deadline = Some(Instant::now());
                        }
                        "workspace/didChangeWatchedFiles" => {
                            if self.handle_watched_files_invalidation(&params) {
                                for p in self.analyzer.open_docs.keys().cloned() {
                                    dirty_files.insert(p);
                                }
                                debounce_deadline = Some(Instant::now());
                            }
                        }
                        _ => {
                            with_locked_writer(&writer, |w| {
                                self.handle_notification(&method, &params, w)
                            })?;
                        }
                    }
                }
                RpcMessage::Request { id, method, params } => {
                    let is_cancelled = cancelled_ids
                        .lock()
                        .map(|mut set| set.remove(&id))
                        .unwrap_or(false)
                        || self.cancelled_ids.remove(&id);
                    if is_cancelled {
                        with_locked_writer(&writer, |w| {
                            send_error(w, id, REQUEST_CANCELLED, "request cancelled")
                        })?;
                        continue;
                    }
                    if self.shutdown_requested && method != "exit" {
                        with_locked_writer(&writer, |w| {
                            send_error(w, id, ERR_INVALID_REQUEST, "server is shutting down")
                        })?;
                        continue;
                    }

                    // Before answering a semantic request, flush only the dirty package it targets
                    // (or all dirty packages for `workspace/symbol`).
                    if method == "workspace/symbol" && !dirty_files.is_empty() {
                        self.flush_dirty_packages(&mut dirty_files, &writer)?;
                        debounce_deadline = None;
                    } else if let Some(req_path) = extract_doc_path(&params) {
                        let norm = normalize_path(&req_path);
                        let target_root = self.analyzer.find_package_root(&norm);
                        let target_dirty: Vec<PathBuf> = dirty_files
                            .iter()
                            .filter(|p| self.analyzer.find_package_root(p) == target_root)
                            .cloned()
                            .collect();
                        if !target_dirty.is_empty() {
                            for p in &target_dirty {
                                dirty_files.remove(p);
                            }
                            self.analyzer.reanalyze_for_file(&norm);
                            with_locked_writer(&writer, |w| {
                                self.publish_package_diagnostics(&norm, w)
                            })?;
                        }
                    }

                    // Re-check cancellation right before answering in case a cancel arrived during flush.
                    let cancelled_after_flush = cancelled_ids
                        .lock()
                        .map(|mut set| set.remove(&id))
                        .unwrap_or(false);
                    if cancelled_after_flush {
                        with_locked_writer(&writer, |w| {
                            send_error(w, id, REQUEST_CANCELLED, "request cancelled")
                        })?;
                        continue;
                    }

                    with_locked_writer(&writer, |w| self.handle_request(id, &method, &params, w))?;
                    if method == "initialize" {
                        format_enabled.store(self.format_enabled, Ordering::SeqCst);
                    }
                }
                RpcMessage::Response { .. } => {}
            }
        }
    }

    fn flush_dirty_packages<W: Write>(
        &mut self,
        dirty_files: &mut BTreeSet<PathBuf>,
        writer: &Arc<Mutex<W>>,
    ) -> io::Result<()> {
        let pending: Vec<PathBuf> = std::mem::take(dirty_files).into_iter().collect();
        let mut analyzed_roots: BTreeSet<PathBuf> = BTreeSet::new();
        for file in pending {
            let root = self.analyzer.find_package_root(&file);
            if analyzed_roots.insert(root) {
                self.analyzer.reanalyze_for_file(&file);
                with_locked_writer(writer, |w| self.publish_package_diagnostics(&file, w))?;
            }
        }
        Ok(())
    }

    fn handle_notification<W: Write>(
        &mut self,
        method: &str,
        params: &JsonValue,
        writer: &mut W,
    ) -> io::Result<()> {
        match method {
            "initialized" => {
                self.initialized = true;
            }
            "$/cancelRequest" => {
                if let Some(id_val) = params.get("id")
                    && let Some(id) = RequestId::from_json(id_val)
                {
                    self.cancelled_ids.insert(id);
                }
            }
            "$/setTrace" => {}
            "workspace/didChangeConfiguration" => {
                let sysroot_changed = params
                    .get("settings")
                    .and_then(|s| s.get("flurry"))
                    .is_some_and(|f| self.apply_flurry_settings(f));
                if sysroot_changed {
                    self.analyzer.invalidate_all();
                }
                self.republish_open_diagnostics(writer)?;
            }
            "workspace/didChangeWorkspaceFolders" => {
                self.apply_workspace_folder_changes(params);
                self.analyzer.invalidate_all();
            }
            "workspace/didChangeWatchedFiles" => {
                if self.handle_watched_files_invalidation(params) {
                    self.republish_open_diagnostics(writer)?;
                }
            }
            "textDocument/didOpen" => {
                if let Some(td) = params.get("textDocument")
                    && let Some(uri) = td.get_str("uri")
                    && let Some(text) = td.get_str("text")
                {
                    let version = td.get_i64("version").unwrap_or(0);
                    if let Some(path) = self.analyzer.open_document(uri, version, text.to_owned()) {
                        self.publish_package_diagnostics(&path, writer)?;
                    }
                }
            }
            "textDocument/didChange" => {
                if let Some(td) = params.get("textDocument")
                    && let Some(uri) = td.get_str("uri")
                    && let Some(changes) = params.get_array("contentChanges")
                {
                    let version = td.get_i64("version").unwrap_or(0);
                    if let Some(path) = self.analyzer.change_document(uri, version, changes) {
                        self.publish_package_diagnostics(&path, writer)?;
                    }
                }
            }
            "textDocument/didSave" => {
                if let Some(td) = params.get("textDocument")
                    && let Some(uri) = td.get_str("uri")
                {
                    let text = params.get_str("text").map(str::to_owned);
                    if let Some((path, needs_reanalysis)) =
                        self.analyzer.apply_save_document(uri, text)
                        && needs_reanalysis
                    {
                        self.analyzer.reanalyze_for_file(&path);
                        self.publish_package_diagnostics(&path, writer)?;
                    }
                }
            }
            "textDocument/didClose" => {
                if let Some(td) = params.get("textDocument")
                    && let Some(uri) = td.get_str("uri")
                    && let Some(path) = self.analyzer.close_document(uri)
                {
                    if path.exists() {
                        self.publish_package_diagnostics(&path, writer)?;
                    } else {
                        self.published_files.remove(&path);
                        self.publish_file_diagnostics(&path, &[], writer)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn apply_workspace_folder_changes(&mut self, params: &JsonValue) {
        if let Some(event) = params.get("event") {
            if let Some(removed) = event.get_array("removed") {
                for rem in removed {
                    if let Some(uri) = rem.get_str("uri")
                        && let Some(p) = uri_to_path(uri)
                    {
                        let norm = normalize_path(&p);
                        self.analyzer.workspace_roots.retain(|r| r != &norm);
                    }
                }
            }
            if let Some(added) = event.get_array("added") {
                for add in added {
                    if let Some(uri) = add.get_str("uri")
                        && let Some(p) = uri_to_path(uri)
                    {
                        let norm = normalize_path(&p);
                        if !self.analyzer.workspace_roots.contains(&norm) {
                            self.analyzer.workspace_roots.push(norm);
                        }
                    }
                }
            }
        }
    }

    /// Inspect `workspace/didChangeWatchedFiles` and invalidate only affected snapshots.
    /// Returns `true` if any snapshot was invalidated and open diagnostics should be republished.
    fn handle_watched_files_invalidation(&mut self, params: &JsonValue) -> bool {
        let Some(changes) = params.get_array("changes") else {
            self.analyzer.invalidate_snapshots_only();
            return true;
        };
        let mut invalidated_any = false;
        let sysroot_dir = self.analyzer.sysroot_override.clone();

        for change in changes {
            let Some(uri) = change.get_str("uri") else {
                continue;
            };
            let change_type = change.get_i64("type").unwrap_or(2);
            let Some(raw_path) = uri_to_path(uri) else {
                continue;
            };
            let path = normalize_path(&raw_path);
            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            // `flurryfmt.fl` is read on demand during formatting; it never affects HIR/resolve.
            if fname == "flurryfmt.fl" {
                continue;
            }
            // Saving an open `.fl` buffer already synced via `didChange` / `didSave`.
            if change_type == 2 && self.analyzer.open_docs.contains_key(&path) {
                continue;
            }
            if sysroot_dir.as_ref().is_some_and(|sr| path.starts_with(sr))
                || fname == "package.fl"
                || fname == "flurry.toml"
            {
                self.analyzer.invalidate_snapshots_only();
                return true;
            }
            self.analyzer.invalidate_file_package(&path);
            invalidated_any = true;
        }
        invalidated_any
    }

    /// Apply `flurry` configuration object (`settings.flurry.luna.*`, with backwards-compatible
    /// fallback to `settings.flurry.lsp.*`, `settings.flurry.*`, and legacy `settings.flurry.anar.*`).
    /// Returns `true` if sysroot changed.
    fn apply_flurry_settings(&mut self, settings: &JsonValue) -> bool {
        let prev_sysroot = self.analyzer.sysroot_override.clone();
        if let Some(sr) = settings
            .get("luna")
            .and_then(|l| l.get_str("sysroot"))
            .or_else(|| settings.get("lsp").and_then(|l| l.get_str("sysroot")))
            .or_else(|| settings.get_str("sysroot"))
            .or_else(|| settings.get("anar").and_then(|a| a.get_str("sysroot")))
        {
            let trimmed = sr.trim();
            if trimmed.is_empty() {
                self.analyzer.set_sysroot_override(None);
            } else {
                self.analyzer
                    .set_sysroot_override(Some(PathBuf::from(trimmed)));
            }
        }
        if let Some(fmt_en) = extract_format_enable(settings) {
            self.format_enabled = fmt_en;
        }
        if let Some(ignore_resolve) = extract_ignore_name_resolution_errors(settings) {
            self.analyzer
                .set_ignore_name_resolution_errors(ignore_resolve);
        }
        self.analyzer.sysroot_override != prev_sysroot
    }

    fn handle_request<W: Write>(
        &mut self,
        id: RequestId,
        method: &str,
        params: &JsonValue,
        writer: &mut W,
    ) -> io::Result<()> {
        match method {
            "initialize" => {
                self.apply_initialize_params(params);
                let result = build_initialize_result();
                send_response(writer, id, result)?;
            }
            "shutdown" => {
                self.shutdown_requested = true;
                send_response(writer, id, JsonValue::Null)?;
            }
            "textDocument/definition" | "textDocument/declaration" => {
                let Some((path, pos)) = extract_doc_pos(params) else {
                    return send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "invalid textDocumentPosition",
                    );
                };
                let locs = self.analyzer.goto_definition(&path, pos);
                let resp = if locs.is_empty() {
                    JsonValue::Null
                } else {
                    JsonValue::Array(locs)
                };
                send_response(writer, id, resp)?;
            }
            "textDocument/typeDefinition" => {
                let Some((path, pos)) = extract_doc_pos(params) else {
                    return send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "invalid textDocumentPosition",
                    );
                };
                let locs = self.analyzer.type_definition(&path, pos);
                let resp = if locs.is_empty() {
                    JsonValue::Null
                } else {
                    JsonValue::Array(locs)
                };
                send_response(writer, id, resp)?;
            }
            "textDocument/implementation" => {
                let Some((path, pos)) = extract_doc_pos(params) else {
                    return send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "invalid textDocumentPosition",
                    );
                };
                let locs = self.analyzer.implementations(&path, pos);
                let resp = if locs.is_empty() {
                    JsonValue::Null
                } else {
                    JsonValue::Array(locs)
                };
                send_response(writer, id, resp)?;
            }
            "textDocument/references" => {
                let Some((path, pos)) = extract_doc_pos(params) else {
                    return send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "invalid textDocumentPosition",
                    );
                };
                let include_decl = params
                    .get("context")
                    .and_then(|c| c.get_bool("includeDeclaration"))
                    .unwrap_or(true);
                let refs = self.analyzer.find_references(&path, pos, include_decl);
                send_response(writer, id, JsonValue::Array(refs))?;
            }
            "textDocument/documentHighlight" => {
                let Some((path, pos)) = extract_doc_pos(params) else {
                    return send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "invalid textDocumentPosition",
                    );
                };
                let hl = self.analyzer.document_highlights(&path, pos);
                send_response(writer, id, JsonValue::Array(hl))?;
            }
            "textDocument/hover" => {
                let Some((path, pos)) = extract_doc_pos(params) else {
                    return send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "invalid textDocumentPosition",
                    );
                };
                let hover = self.analyzer.hover(&path, pos).unwrap_or(JsonValue::Null);
                send_response(writer, id, hover)?;
            }
            "textDocument/completion" => {
                let Some((path, pos)) = extract_doc_pos(params) else {
                    return send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "invalid textDocumentPosition",
                    );
                };
                let items = self.analyzer.complete(&path, pos);
                let result = JsonValue::object([
                    ("isIncomplete", JsonValue::Bool(false)),
                    ("items", JsonValue::Array(items)),
                ]);
                send_response(writer, id, result)?;
            }
            "textDocument/signatureHelp" => {
                let Some((path, pos)) = extract_doc_pos(params) else {
                    return send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "invalid textDocumentPosition",
                    );
                };
                let sh = self
                    .analyzer
                    .signature_help(&path, pos)
                    .unwrap_or(JsonValue::Null);
                send_response(writer, id, sh)?;
            }
            "textDocument/documentSymbol" => {
                let Some(path) = extract_doc_path(params) else {
                    return send_error(writer, id, ERR_INVALID_PARAMS, "invalid textDocument");
                };
                let syms = self.analyzer.document_symbols(&path);
                send_response(writer, id, JsonValue::Array(syms))?;
            }
            "workspace/symbol" => {
                let query = params.get_str("query").unwrap_or("");
                let syms = self.analyzer.workspace_symbols(query);
                send_response(writer, id, JsonValue::Array(syms))?;
            }
            "textDocument/prepareRename" => {
                let Some((path, pos)) = extract_doc_pos(params) else {
                    return send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "invalid textDocumentPosition",
                    );
                };
                let prep = self
                    .analyzer
                    .prepare_rename(&path, pos)
                    .unwrap_or(JsonValue::Null);
                send_response(writer, id, prep)?;
            }
            "textDocument/rename" => {
                let Some((path, pos)) = extract_doc_pos(params) else {
                    return send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "invalid textDocumentPosition",
                    );
                };
                let Some(new_name) = params.get_str("newName") else {
                    return send_error(writer, id, ERR_INVALID_PARAMS, "missing newName");
                };
                match self.analyzer.rename(&path, pos, new_name) {
                    Ok(edit) => send_response(writer, id, edit)?,
                    Err(msg) => send_error(writer, id, ERR_INVALID_PARAMS, &msg)?,
                }
            }
            "textDocument/foldingRange" => {
                let Some(path) = extract_doc_path(params) else {
                    return send_error(writer, id, ERR_INVALID_PARAMS, "invalid textDocument");
                };
                let folds = self.analyzer.folding_ranges(&path);
                send_response(writer, id, JsonValue::Array(folds))?;
            }
            "textDocument/selectionRange" => {
                let Some((path, positions)) = extract_doc_positions(params) else {
                    return send_error(
                        writer,
                        id,
                        ERR_INVALID_PARAMS,
                        "invalid textDocument or positions",
                    );
                };
                let ranges = self.analyzer.selection_ranges(&path, &positions);
                send_response(writer, id, JsonValue::Array(ranges))?;
            }
            "textDocument/inlayHint" => {
                let Some(path) = extract_doc_path(params) else {
                    return send_error(writer, id, ERR_INVALID_PARAMS, "invalid textDocument");
                };
                let range = params
                    .get("range")
                    .and_then(crate::position::LspRange::from_json);
                let hints = self.analyzer.inlay_hints(&path, range);
                send_response(writer, id, JsonValue::Array(hints))?;
            }
            "textDocument/codeAction" => {
                let Some(path) = extract_doc_path(params) else {
                    return send_error(writer, id, ERR_INVALID_PARAMS, "invalid textDocument");
                };
                let Some(range) = params
                    .get("range")
                    .and_then(crate::position::LspRange::from_json)
                else {
                    return send_error(writer, id, ERR_INVALID_PARAMS, "invalid range");
                };
                let ctx_diags = params
                    .get("context")
                    .and_then(|c| c.get_array("diagnostics"))
                    .unwrap_or(&[]);
                let only_kinds: Vec<String> = params
                    .get("context")
                    .and_then(|c| c.get_array("only"))
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let actions = self.analyzer.code_actions(
                    &path,
                    range,
                    ctx_diags,
                    &only_kinds,
                    self.format_enabled,
                );
                send_response(writer, id, JsonValue::Array(actions))?;
            }
            "textDocument/diagnostic" => {
                let Some(path) = extract_doc_path(params) else {
                    return send_error(writer, id, ERR_INVALID_PARAMS, "invalid textDocument");
                };
                let report = self.analyzer.pull_diagnostics(&path);
                send_response(writer, id, report)?;
            }
            "textDocument/semanticTokens/full" => {
                let Some(path) = extract_doc_path(params) else {
                    return send_error(writer, id, ERR_INVALID_PARAMS, "invalid textDocument");
                };
                let raw = self.analyzer.semantic_tokens(&path);
                let arr: Vec<JsonValue> = raw.into_iter().map(JsonValue::from).collect();
                send_response(
                    writer,
                    id,
                    JsonValue::object([("data", JsonValue::Array(arr))]),
                )?;
            }
            "textDocument/formatting" => {
                if !self.format_enabled {
                    return send_response(writer, id, JsonValue::Array(Vec::new()));
                }
                let Some(path) = extract_doc_path(params) else {
                    return send_error(writer, id, ERR_INVALID_PARAMS, "invalid textDocument");
                };
                match self.analyzer.format_document(&path) {
                    Ok(edits) => send_response(writer, id, JsonValue::Array(edits))?,
                    // If the document currently has a syntax error, gracefully return empty edits!
                    Err(_) => send_response(writer, id, JsonValue::Array(Vec::new()))?,
                }
            }
            _ => {
                send_error(
                    writer,
                    id,
                    ERR_METHOD_NOT_FOUND,
                    &format!("unsupported method `{method}`"),
                )?;
            }
        }
        Ok(())
    }

    fn apply_initialize_params(&mut self, params: &JsonValue) {
        let mut roots = Vec::new();
        if let Some(folders) = params.get_array("workspaceFolders") {
            for f in folders {
                if let Some(uri) = f.get_str("uri")
                    && let Some(p) = uri_to_path(uri)
                {
                    roots.push(p);
                }
            }
        }
        if roots.is_empty() {
            if let Some(uri) = params.get_str("rootUri")
                && let Some(p) = uri_to_path(uri)
            {
                roots.push(p);
            } else if let Some(rp) = params.get_str("rootPath") {
                roots.push(PathBuf::from(rp));
            }
        }
        if !roots.is_empty() {
            self.analyzer.set_workspace_roots(roots);
        }

        if let Some(init_opts) = params.get("initializationOptions") {
            if let Some(flurry) = init_opts.get("flurry") {
                let _ = self.apply_flurry_settings(flurry);
            }
            if let Some(sr) = init_opts.get_str("sysroot") {
                let trimmed = sr.trim();
                if !trimmed.is_empty() {
                    self.analyzer
                        .set_sysroot_override(Some(PathBuf::from(trimmed)));
                }
            }
            if let Some(fmt_en) = init_opts.get_bool("formatEnable") {
                self.format_enabled = fmt_en;
            }
            if let Some(ignore_resolve) = init_opts.get_bool("ignoreNameResolutionErrors") {
                self.analyzer
                    .set_ignore_name_resolution_errors(ignore_resolve);
            }
        }
    }

    fn publish_package_diagnostics<W: Write>(
        &mut self,
        file: &Path,
        writer: &mut W,
    ) -> io::Result<()> {
        let pkg_root = self.analyzer.find_package_root(file);
        let snap = self.analyzer.ensure_snapshot(file).clone();

        let mut targets: BTreeSet<PathBuf> = snap.diagnostics.keys().cloned().collect();
        for prev in &self.published_files {
            if prev.starts_with(&pkg_root) {
                targets.insert(prev.clone());
            }
        }
        targets.insert(file.to_path_buf());

        for target in targets {
            let raw = snap
                .diagnostics
                .get(&target)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let filtered = self.analyzer.filter_diagnostics(raw);
            if !filtered.is_empty() {
                self.published_files.insert(target.clone());
            } else {
                self.published_files.remove(&target);
            }
            self.publish_file_diagnostics(&target, &filtered, writer)?;
        }
        Ok(())
    }

    fn republish_open_diagnostics<W: Write>(&mut self, writer: &mut W) -> io::Result<()> {
        let mut open_paths: Vec<PathBuf> = self.analyzer.open_docs.keys().cloned().collect();
        open_paths.sort();
        let mut published_roots: BTreeSet<PathBuf> = BTreeSet::new();
        for p in open_paths {
            let root = self.analyzer.find_package_root(&p);
            if published_roots.insert(root) {
                self.publish_package_diagnostics(&p, writer)?;
            }
        }
        Ok(())
    }

    fn publish_file_diagnostics<W: Write>(
        &self,
        file: &Path,
        diags: &[LspDiagnostic],
        writer: &mut W,
    ) -> io::Result<()> {
        let uri = path_to_uri(file);
        let items: Vec<JsonValue> = diags.iter().map(LspDiagnostic::to_json).collect();
        let mut fields = vec![
            ("uri", JsonValue::from(uri)),
            ("diagnostics", JsonValue::Array(items)),
        ];
        if let Some(doc) = self.analyzer.open_docs.get(file) {
            fields.push(("version", JsonValue::from(doc.version)));
        }
        send_notification(
            writer,
            "textDocument/publishDiagnostics",
            JsonValue::object(fields),
        )
    }
}

fn with_locked_writer<W: Write, F>(writer: &Arc<Mutex<W>>, f: F) -> io::Result<()>
where
    F: FnOnce(&mut W) -> io::Result<()>,
{
    let mut guard = writer
        .lock()
        .map_err(|_| io::Error::other("LSP writer lock poisoned"))?;
    f(&mut *guard)
}

fn extract_format_enable(flurry_settings: &JsonValue) -> Option<bool> {
    flurry_settings
        .get("luna")
        .and_then(|l| l.get("format"))
        .and_then(|f| f.get_bool("enable"))
        .or_else(|| {
            flurry_settings
                .get("lsp")
                .and_then(|l| l.get("format"))
                .and_then(|f| f.get_bool("enable"))
        })
        .or_else(|| {
            flurry_settings
                .get("format")
                .and_then(|f| f.get_bool("enable"))
        })
}

fn extract_init_format_enable(init_opts: &JsonValue) -> Option<bool> {
    init_opts
        .get_bool("formatEnable")
        .or_else(|| init_opts.get("flurry").and_then(extract_format_enable))
}

fn extract_ignore_name_resolution_errors(flurry_settings: &JsonValue) -> Option<bool> {
    flurry_settings
        .get("luna")
        .and_then(|l| {
            l.get("diagnostics")
                .and_then(|d| d.get_bool("ignoreNameResolutionErrors"))
                .or_else(|| l.get_bool("ignoreNameResolutionErrors"))
        })
        .or_else(|| {
            flurry_settings
                .get("diagnostics")
                .and_then(|d| d.get_bool("ignoreNameResolutionErrors"))
        })
        .or_else(|| {
            flurry_settings
                .get("lsp")
                .and_then(|l| l.get_bool("ignoreNameResolutionErrors"))
        })
        .or_else(|| {
            flurry_settings
                .get("anar")
                .and_then(|a| a.get_bool("ignoreNameResolutionErrors"))
        })
        .or_else(|| flurry_settings.get_bool("ignoreNameResolutionErrors"))
}

fn extract_doc_path(params: &JsonValue) -> Option<PathBuf> {
    let uri = params.get("textDocument")?.get_str("uri")?;
    uri_to_path(uri)
}

fn extract_doc_pos(params: &JsonValue) -> Option<(PathBuf, LspPosition)> {
    let path = extract_doc_path(params)?;
    let pos = LspPosition::from_json(params.get("position")?)?;
    Some((path, pos))
}

fn extract_doc_positions(params: &JsonValue) -> Option<(PathBuf, Vec<LspPosition>)> {
    let path = extract_doc_path(params)?;
    let raw = params.get_array("positions")?;
    let mut positions = Vec::with_capacity(raw.len());
    for item in raw {
        positions.push(LspPosition::from_json(item)?);
    }
    Some((path, positions))
}

fn build_initialize_result() -> JsonValue {
    let token_types: Vec<JsonValue> = semantic_token_type::LEGEND
        .iter()
        .map(|&s| JsonValue::from(s))
        .collect();
    let token_mods: Vec<JsonValue> = semantic_token_modifier::LEGEND
        .iter()
        .map(|&s| JsonValue::from(s))
        .collect();

    let capabilities = JsonValue::object([
        // TextDocumentSyncKind.Incremental = 2
        (
            "textDocumentSync",
            JsonValue::object([
                ("openClose", JsonValue::Bool(true)),
                ("change", JsonValue::from(2u32)),
                (
                    "save",
                    JsonValue::object([("includeText", JsonValue::Bool(false))]),
                ),
            ]),
        ),
        ("definitionProvider", JsonValue::Bool(true)),
        ("declarationProvider", JsonValue::Bool(true)),
        ("typeDefinitionProvider", JsonValue::Bool(true)),
        ("implementationProvider", JsonValue::Bool(true)),
        ("referencesProvider", JsonValue::Bool(true)),
        ("documentHighlightProvider", JsonValue::Bool(true)),
        ("hoverProvider", JsonValue::Bool(true)),
        (
            "codeActionProvider",
            JsonValue::object([(
                "codeActionKinds",
                JsonValue::Array(vec![
                    JsonValue::from("quickfix"),
                    JsonValue::from("source.formatDocument"),
                ]),
            )]),
        ),
        ("inlayHintProvider", JsonValue::Bool(true)),
        ("selectionRangeProvider", JsonValue::Bool(true)),
        (
            "diagnosticProvider",
            JsonValue::object([
                ("interFileDependencies", JsonValue::Bool(true)),
                ("workspaceDiagnostics", JsonValue::Bool(false)),
            ]),
        ),
        (
            "completionProvider",
            JsonValue::object([
                ("resolveProvider", JsonValue::Bool(false)),
                (
                    "triggerCharacters",
                    JsonValue::Array(vec![
                        JsonValue::from("."),
                        JsonValue::from("'"),
                        JsonValue::from("%"),
                    ]),
                ),
            ]),
        ),
        (
            "signatureHelpProvider",
            JsonValue::object([(
                "triggerCharacters",
                JsonValue::Array(vec![JsonValue::from("("), JsonValue::from(",")]),
            )]),
        ),
        ("documentSymbolProvider", JsonValue::Bool(true)),
        ("workspaceSymbolProvider", JsonValue::Bool(true)),
        (
            "renameProvider",
            JsonValue::object([("prepareProvider", JsonValue::Bool(true))]),
        ),
        ("documentFormattingProvider", JsonValue::Bool(true)),
        ("foldingRangeProvider", JsonValue::Bool(true)),
        (
            "semanticTokensProvider",
            JsonValue::object([
                (
                    "legend",
                    JsonValue::object([
                        ("tokenTypes", JsonValue::Array(token_types)),
                        ("tokenModifiers", JsonValue::Array(token_mods)),
                    ]),
                ),
                ("full", JsonValue::Bool(true)),
            ]),
        ),
        (
            "workspace",
            JsonValue::object([(
                "workspaceFolders",
                JsonValue::object([
                    ("supported", JsonValue::Bool(true)),
                    ("changeNotifications", JsonValue::Bool(true)),
                ]),
            )]),
        ),
    ]);

    JsonValue::object([
        ("capabilities", capabilities),
        (
            "serverInfo",
            JsonValue::object([
                ("name", JsonValue::from("luna")),
                ("version", JsonValue::from(ANAR_VERSION)),
            ]),
        ),
    ])
}
