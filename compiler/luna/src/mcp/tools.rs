//! MCP tool registry (16 Flurry tools) and stateful dispatcher for `luna mcp`.
//!
//! Every tool delegates to the unified `crate::agent::*`, `crate::fcu_driver::*`,
//! and `crate::pkg::ops::*` engines while reusing `McpSession`'s warm
//! `anar::WorkspaceAnalyzer` and `.flimg` disk cache.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anar::json::JsonValue;
use anar::rpc::RpcError;

use crate::agent::explain::{explain_to_json, list_codes_to_json};
use crate::agent::format::check_report_to_json;
use crate::agent::inspect::{
    eval_expression, expand_source, filter_dump_by_item, inspect_item, inspect_verify,
    refactor_rename, render_expand_flurry,
};
use crate::agent::outline::{OutlineOptions, outline_path, render_outline_flurry};
use crate::agent::overlay::{FileOverlays, materialize_overlay_workspace};
use crate::agent::query::{query_def, query_impls, query_refs, query_symbol, query_type};
use crate::agent::test_render::{test_report_to_json, workspace_summary_to_json};
use crate::fcu_driver::{
    FcuBuildOptions, FcuCheckReport, check_path_fcu, dump_ast_or_hir, dump_iir_path_fcu,
    emit_artifact_path_fcu, test_path_fcu,
};
use crate::host::fcu_codegen::SingleModuleArtifact;
use crate::pkg::manifest::{
    LoadedManifest, LoadedUmbrella, PackageManifest, ResolveOptions, TargetSelection,
    discover_umbrella, find_nearest_manifest, load_umbrella_from_manifest, parse_manifest_file,
    resolve_graph_for_manifest,
};
use crate::pkg::ops::{MetadataFormat, MetadataOptions, render_metadata};

use super::McpSession;
use super::protocol::{
    ERR_INVALID_PARAMS, ToolDefinition, schema_boolean, schema_integer, schema_object,
    schema_overlays, schema_string, schema_string_enum,
};

/// Result of executing a valid MCP tool call.
///
/// Protocol-level errors (unknown tool, invalid JSON-RPC arguments) are returned
/// as `Err(RpcError)` (`-32602`), while domain/compiler failures (type errors,
/// test failures, missing files/symbols) return `Ok(ToolOutcome { is_error: true, .. })`.
#[derive(Debug, Clone)]
pub struct ToolOutcome {
    pub payload: JsonValue,
    pub is_error: bool,
}

impl ToolOutcome {
    pub fn ok(payload: JsonValue) -> Self {
        Self {
            payload,
            is_error: false,
        }
    }

    pub fn with_error_flag(payload: JsonValue, is_error: bool) -> Self {
        Self { payload, is_error }
    }

    pub fn domain_error(code: &str, message: impl Into<String>) -> Self {
        Self {
            payload: JsonValue::object([
                ("ok", JsonValue::Bool(false)),
                (
                    "error",
                    JsonValue::object([
                        ("code", JsonValue::from(code)),
                        ("message", JsonValue::from(message.into())),
                    ]),
                ),
            ]),
            is_error: true,
        }
    }
}

/// Complete list of all 16 MCP tools exposed by `luna mcp` (matching Proposal 0011).
pub fn all_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "flurry_check",
            description: "Type-check, elaborate, and verify a Flurry file or package using the pure-FCU pipeline (reusing warm .flimg cache). Supports zero-pollution in-memory file overlays.",
            input_schema: schema_object(
                vec![
                    (
                        "path",
                        schema_string(
                            "Target .fl file or package directory (defaults to workspace root)",
                        ),
                    ),
                    ("overlays", schema_overlays()),
                    (
                        "max_diagnostics",
                        schema_integer(
                            "Maximum number of diagnostics to include in the response",
                            Some(1),
                        ),
                    ),
                ],
                &[],
            ),
        },
        ToolDefinition {
            name: "flurry_test",
            description: "Compile and run (or list) Flurry `test` declarations via pure-FCU native execution, returning structured per-case pass/fail results, timings, and failure output.",
            input_schema: schema_object(
                vec![
                    (
                        "path",
                        schema_string(
                            "Target .fl file, package directory, or umbrella workspace root (defaults to workspace root)",
                        ),
                    ),
                    (
                        "filter",
                        schema_string(
                            "Optional substring filter matched against qualified test names",
                        ),
                    ),
                    (
                        "list_only",
                        schema_boolean("If true, list matching tests without executing them"),
                    ),
                    (
                        "workspace",
                        schema_boolean(
                            "If true, run tests across all workspace umbrella members in topological order",
                        ),
                    ),
                    (
                        "member",
                        schema_string(
                            "Run tests for a specific workspace member package name (mutually exclusive with workspace=true)",
                        ),
                    ),
                ],
                &[],
            ),
        },
        ToolDefinition {
            name: "flurry_outline",
            description: "Extract a compact, deterministic API outline of a Flurry file, package, or module with function bodies stripped (supports macro expansion and overlays).",
            input_schema: schema_object(
                vec![
                    (
                        "path",
                        schema_string("Path to a .fl file or package directory to outline"),
                    ),
                    (
                        "format",
                        schema_string_enum(
                            "Output representation: structured 'json' (default) or compact 'flurry' signature text alongside JSON",
                            &["json", "flurry"],
                        ),
                    ),
                    (
                        "include_private",
                        schema_boolean(
                            "Include non-public declarations in the outline (defaults to false)",
                        ),
                    ),
                    (
                        "max_items",
                        schema_integer(
                            "Maximum number of top-level items to return before truncating",
                            Some(1),
                        ),
                    ),
                    ("overlays", schema_overlays()),
                ],
                &["path"],
            ),
        },
        ToolDefinition {
            name: "flurry_query_symbol",
            description: "Search symbols across the Flurry workspace and sysroot packages by name/substring pattern using the warm WorkspaceAnalyzer index.",
            input_schema: schema_object(
                vec![
                    (
                        "pattern",
                        schema_string("Symbol name or substring pattern to search for"),
                    ),
                    (
                        "path",
                        schema_string(
                            "Optional anchor file or package directory (defaults to workspace root)",
                        ),
                    ),
                    (
                        "max_results",
                        schema_integer("Maximum number of matching symbols to return", Some(1)),
                    ),
                ],
                &["pattern"],
            ),
        },
        ToolDefinition {
            name: "flurry_query_def",
            description: "Resolve go-to-definition for a 1-based file:line:col position in Flurry source, returning the definition location, kind, signature, and doc comments.",
            input_schema: schema_object(
                vec![
                    ("file", schema_string("Path to the .fl source file")),
                    ("line", schema_integer("1-based line number", Some(1))),
                    ("col", schema_integer("1-based column number", Some(1))),
                    ("overlays", schema_overlays()),
                ],
                &["file", "line", "col"],
            ),
        },
        ToolDefinition {
            name: "flurry_query_refs",
            description: "Find all references to a Flurry symbol across the workspace. Supply either `target` (qualified name or `file:line:col`) or (`file`, `line`, `col`).",
            input_schema: schema_object(
                vec![
                    (
                        "target",
                        schema_string(
                            "Qualified symbol name (e.g. `math.add`) or `file:line:col` locator",
                        ),
                    ),
                    (
                        "file",
                        schema_string("Source file path when locating the symbol by position"),
                    ),
                    (
                        "line",
                        schema_integer("1-based line number (used with file and col)", Some(1)),
                    ),
                    (
                        "col",
                        schema_integer("1-based column number (used with file and line)", Some(1)),
                    ),
                    (
                        "max_results",
                        schema_integer("Maximum number of references to return", Some(1)),
                    ),
                    ("overlays", schema_overlays()),
                ],
                &[],
            ),
        },
        ToolDefinition {
            name: "flurry_query_impls",
            description: "List inherent impls, runtime trait impls, and comptime trait impls for a type or trait. Optionally pass `why_not` to diagnose why a type does not satisfy a trait.",
            input_schema: schema_object(
                vec![
                    (
                        "target",
                        schema_string("Type name or trait name to inspect (e.g. `Vec` or `Eq`)"),
                    ),
                    (
                        "path",
                        schema_string(
                            "Optional anchor file or package directory (defaults to workspace root)",
                        ),
                    ),
                    (
                        "why_not",
                        schema_string(
                            "Optional trait name to diagnose missing methods, associated items, or unmet bounds",
                        ),
                    ),
                    ("overlays", schema_overlays()),
                ],
                &["target"],
            ),
        },
        ToolDefinition {
            name: "flurry_query_type",
            description: "Query the elaborated type, comptime/runtime phase, error/effect rows, implicit parameters, and dispatch target at a 1-based file:line:col position.",
            input_schema: schema_object(
                vec![
                    ("file", schema_string("Path to the .fl source file")),
                    ("line", schema_integer("1-based line number", Some(1))),
                    ("col", schema_integer("1-based column number", Some(1))),
                    ("overlays", schema_overlays()),
                ],
                &["file", "line", "col"],
            ),
        },
        ToolDefinition {
            name: "flurry_inspect_item",
            description: "Inspect full pure-FCU elaborated declaration metadata for a qualified item (signature, normalized type, phase, error/effect rows, attributes, dependencies).",
            input_schema: schema_object(
                vec![
                    (
                        "item",
                        schema_string(
                            "Qualified item path (dot-separated, e.g. `my_pkg.math.add`)",
                        ),
                    ),
                    (
                        "path",
                        schema_string(
                            "Optional package directory or .fl entry file (defaults to workspace root)",
                        ),
                    ),
                    ("overlays", schema_overlays()),
                ],
                &["item"],
            ),
        },
        ToolDefinition {
            name: "flurry_inspect_verify",
            description: "Inspect pure-FCU verification summary (`FnVerificationSummary`) for a function item: init/move/drop/Once affine analysis, reachability, and scoped diagnostics.",
            input_schema: schema_object(
                vec![
                    (
                        "item",
                        schema_string(
                            "Qualified function path (dot-separated, e.g. `my_pkg.process`)",
                        ),
                    ),
                    (
                        "path",
                        schema_string(
                            "Optional package directory or .fl entry file (defaults to workspace root)",
                        ),
                    ),
                    ("overlays", schema_overlays()),
                ],
                &["item"],
            ),
        },
        ToolDefinition {
            name: "flurry_expand",
            description: "Expand Flurry macros and attribute derives for a source file, optionally filtered by item name or 1-based line number.",
            input_schema: schema_object(
                vec![
                    (
                        "path",
                        schema_string("Path to the .fl source file to expand"),
                    ),
                    (
                        "item",
                        schema_string("Optional item name filter to narrow expanded output"),
                    ),
                    (
                        "line",
                        schema_integer(
                            "Optional 1-based line filter to narrow expanded output",
                            Some(1),
                        ),
                    ),
                    (
                        "format",
                        schema_string_enum(
                            "Output representation: structured 'json' (default) or expanded 'flurry' source alongside JSON",
                            &["json", "flurry"],
                        ),
                    ),
                    ("overlays", schema_overlays()),
                ],
                &["path"],
            ),
        },
        ToolDefinition {
            name: "flurry_dump",
            description: "Dump compiler IR or codegen artifacts (`ast`, `hir`, `iir`, `llvm`, or `asm`) with optional item slicing and bounded line count.",
            input_schema: schema_object(
                vec![
                    (
                        "path",
                        schema_string(
                            "Target .fl file or package directory (defaults to workspace root)",
                        ),
                    ),
                    (
                        "emit",
                        schema_string_enum(
                            "Artifact stage to dump (defaults to 'iir')",
                            &["ast", "hir", "iir", "llvm", "asm"],
                        ),
                    ),
                    (
                        "item",
                        schema_string(
                            "Optional symbol/item filter to slice only the matching declaration or function",
                        ),
                    ),
                    (
                        "max_lines",
                        schema_integer("Maximum number of output lines to return", Some(1)),
                    ),
                ],
                &[],
            ),
        },
        ToolDefinition {
            name: "flurry_eval",
            description: "Evaluate an ad-hoc Flurry expression in comptime or runtime mode (or inspect type size/alignment layout) without modifying workspace files.",
            input_schema: schema_object(
                vec![
                    (
                        "expr",
                        schema_string("Flurry expression (or type expression when layout=true)"),
                    ),
                    (
                        "pkg",
                        schema_string(
                            "Optional package directory or .fl file providing scope and dependencies",
                        ),
                    ),
                    (
                        "mode",
                        schema_string_enum(
                            "Evaluation phase: 'comptime' (default) or 'runtime'",
                            &["comptime", "runtime"],
                        ),
                    ),
                    (
                        "layout",
                        schema_boolean(
                            "If true, compute target size/alignment layout for the type expression",
                        ),
                    ),
                    ("overlays", schema_overlays()),
                ],
                &["expr"],
            ),
        },
        ToolDefinition {
            name: "flurry_explain",
            description: "Look up detailed documentation, Flurry language rules, and fixes for a compiler diagnostic code (e.g. `E6001`), or list codes by stage.",
            input_schema: schema_object(
                vec![
                    (
                        "code",
                        schema_string("Diagnostic code to explain (e.g. `E6001`, `6001`, `W4001`)"),
                    ),
                    (
                        "list",
                        schema_boolean(
                            "If true (or when `code` is omitted), return the catalog of error codes",
                        ),
                    ),
                    (
                        "stage",
                        schema_string(
                            "Optional compiler stage filter when listing codes (lex, parse, macro, resolve, lowering, elab, verify, backend)",
                        ),
                    ),
                ],
                &[],
            ),
        },
        ToolDefinition {
            name: "flurry_refactor_rename",
            description: "Deterministically rename a Flurry symbol across the workspace using semantic resolution. Use `dry_run: true` to preview edits before applying to disk.",
            input_schema: schema_object(
                vec![
                    (
                        "file",
                        schema_string("Path to the .fl source file containing the symbol"),
                    ),
                    (
                        "line",
                        schema_integer("1-based line number of the symbol", Some(1)),
                    ),
                    (
                        "col",
                        schema_integer("1-based column number of the symbol", Some(1)),
                    ),
                    ("new_name", schema_string("New identifier name")),
                    (
                        "dry_run",
                        schema_boolean(
                            "If true, return planned edits without writing files to disk (defaults to false)",
                        ),
                    ),
                ],
                &["file", "line", "col", "new_name"],
            ),
        },
        ToolDefinition {
            name: "flurry_metadata",
            description: "Return resolved Flurry package graph, umbrella workspace members, targets, and dependency metadata as structured JSON.",
            input_schema: schema_object(
                vec![(
                    "path",
                    schema_string(
                        "Package or umbrella workspace directory (defaults to workspace root)",
                    ),
                )],
                &[],
            ),
        },
    ]
}

/// Dispatch one `tools/call` invocation against the stateful [`McpSession`].
pub fn dispatch_tool(
    session: &mut McpSession,
    name: &str,
    args: &JsonValue,
) -> Result<ToolOutcome, RpcError> {
    match name {
        "flurry_check" => handle_check(session, args),
        "flurry_test" => handle_test(session, args),
        "flurry_outline" => handle_outline(session, args),
        "flurry_query_symbol" => handle_query_symbol(session, args),
        "flurry_query_def" => handle_query_def(session, args),
        "flurry_query_refs" => handle_query_refs(session, args),
        "flurry_query_impls" => handle_query_impls(session, args),
        "flurry_query_type" => handle_query_type(session, args),
        "flurry_inspect_item" => handle_inspect_item(session, args),
        "flurry_inspect_verify" => handle_inspect_verify(session, args),
        "flurry_expand" => handle_expand(session, args),
        "flurry_dump" => handle_dump(session, args),
        "flurry_eval" => handle_eval(session, args),
        "flurry_explain" => handle_explain(args),
        "flurry_refactor_rename" => handle_refactor_rename(session, args),
        "flurry_metadata" => handle_metadata(session, args),
        _ => Err(RpcError::new(
            ERR_INVALID_PARAMS,
            format!("unknown tool: {name}"),
        )),
    }
}

// ---------- Argument parsing helpers ----------

fn invalid_params(msg: impl Into<String>) -> RpcError {
    RpcError::new(ERR_INVALID_PARAMS, msg)
}

fn require_str<'a>(args: &'a JsonValue, key: &str) -> Result<&'a str, RpcError> {
    match args.get(key) {
        Some(JsonValue::Str(s)) if !s.is_empty() => Ok(s.as_str()),
        Some(JsonValue::Str(_)) => Err(invalid_params(format!(
            "parameter '{key}' must be a non-empty string"
        ))),
        Some(_) => Err(invalid_params(format!(
            "parameter '{key}' must be a string"
        ))),
        None => Err(invalid_params(format!(
            "missing required parameter '{key}'"
        ))),
    }
}

fn optional_str<'a>(args: &'a JsonValue, key: &str) -> Result<Option<&'a str>, RpcError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Str(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(invalid_params(format!(
            "parameter '{key}' must be a string"
        ))),
    }
}

fn optional_enum<'a>(
    args: &'a JsonValue,
    key: &str,
    allowed: &[&str],
    default: &'a str,
) -> Result<&'a str, RpcError> {
    match optional_str(args, key)? {
        None => Ok(default),
        Some(val) if allowed.contains(&val) => Ok(val),
        Some(val) => Err(invalid_params(format!(
            "invalid parameter '{key}': '{val}' (expected one of: {})",
            allowed.join(", ")
        ))),
    }
}

fn require_positive_usize(args: &JsonValue, key: &str) -> Result<usize, RpcError> {
    match args.get(key) {
        Some(val) => match val.as_i64() {
            Some(n) if n >= 1 => usize::try_from(n)
                .map_err(|_| invalid_params(format!("parameter '{key}' is out of range"))),
            _ => Err(invalid_params(format!(
                "parameter '{key}' must be an integer >= 1"
            ))),
        },
        None => Err(invalid_params(format!(
            "missing required parameter '{key}'"
        ))),
    }
}

fn optional_positive_usize(args: &JsonValue, key: &str) -> Result<Option<usize>, RpcError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(val) => match val.as_i64() {
            Some(n) if n >= 1 => usize::try_from(n)
                .map(Some)
                .map_err(|_| invalid_params(format!("parameter '{key}' is out of range"))),
            _ => Err(invalid_params(format!(
                "parameter '{key}' must be an integer >= 1"
            ))),
        },
    }
}

fn optional_bool(args: &JsonValue, key: &str, default: bool) -> Result<bool, RpcError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(JsonValue::Bool(b)) => Ok(*b),
        Some(_) => Err(invalid_params(format!(
            "parameter '{key}' must be a boolean"
        ))),
    }
}

fn parse_overlays(session: &McpSession, args: &JsonValue) -> Result<FileOverlays, RpcError> {
    match args.get("overlays") {
        None | Some(JsonValue::Null) => Ok(FileOverlays::default()),
        Some(val) => FileOverlays::from_json_value(val, Some(&session.workspace_root))
            .map_err(|e| invalid_params(format!("invalid 'overlays' parameter: {e}"))),
    }
}

/// Resolve a directory or `package.fl` path to the primary `.fl` entry file for FCU calls,
/// passing regular `.fl` source files straight through.
fn resolve_fcu_entry_file(path: &Path) -> Result<PathBuf, String> {
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if fname != "package.fl" && fname != "umbrella.fl" {
        if path.is_file() || path.extension().and_then(|e| e.to_str()) == Some("fl") {
            return Ok(path.to_path_buf());
        }
    }
    let manifest_path = if path.is_dir() {
        if path.join("package.fl").is_file() {
            path.join("package.fl")
        } else if path.join("src").join("lib.fl").is_file() {
            return Ok(path.join("src").join("lib.fl"));
        } else if path.join("src").join("main.fl").is_file() {
            return Ok(path.join("src").join("main.fl"));
        } else {
            find_nearest_manifest(path).ok_or_else(|| {
                format!(
                    "no package.fl or Flurry entry file found at '{}'",
                    path.display()
                )
            })?
        }
    } else {
        path.to_path_buf()
    };

    let loaded = parse_manifest_file(&manifest_path)?;
    match loaded {
        LoadedManifest::Package(pkg) => {
            let umbrella = discover_umbrella(&pkg.manifest_path)?;
            let graph = resolve_graph_for_manifest(
                &pkg.manifest_path,
                &ResolveOptions {
                    include_dev_dependencies: true,
                    target: TargetSelection::Default,
                },
                umbrella.as_ref(),
            )?;
            Ok(graph.primary_node().selected_entry.clone())
        }
        LoadedManifest::VirtualUmbrella { .. } => Err(format!(
            "'{}' is a virtual umbrella workspace; specify a package path or member",
            manifest_path.display()
        )),
    }
}

/// Rewrite temporary overlay workspace paths in an [`FcuCheckReport`] back to the user's
/// original workspace paths so diagnostics never expose ephemeral temp directories.
fn remap_check_report_paths(report: &mut FcuCheckReport, temp_root: &Path, source_root: &Path) {
    let tmp_str = temp_root.to_string_lossy();
    let orig_str = source_root.to_string_lossy();
    if let Ok(rel) = report.entry_path.strip_prefix(temp_root) {
        report.entry_path = source_root.join(rel);
    }
    if !tmp_str.is_empty() {
        for diag in &mut report.diagnostics {
            if diag.contains(tmp_str.as_ref()) {
                *diag = diag.replace(tmp_str.as_ref(), orig_str.as_ref());
            }
        }
    }
}

fn json_ok_flag(val: &JsonValue) -> bool {
    val.get_bool("ok").unwrap_or(true)
}

fn attach_rendered_field(json: JsonValue, format_name: &str, rendered: String) -> JsonValue {
    match json {
        JsonValue::Object(mut entries) => {
            entries.retain(|(k, _)| k != "format" && k != "rendered");
            entries.push(("format".to_owned(), JsonValue::from(format_name)));
            entries.push(("rendered".to_owned(), JsonValue::from(rendered)));
            JsonValue::Object(entries)
        }
        other => JsonValue::object([
            ("ok", JsonValue::Bool(true)),
            ("format", JsonValue::from(format_name)),
            ("rendered", JsonValue::from(rendered)),
            ("data", other),
        ]),
    }
}

// ---------- 16 Tool Handlers ----------

fn handle_check(session: &mut McpSession, args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let raw_path = optional_str(args, "path")?;
    let max_diagnostics = optional_positive_usize(args, "max_diagnostics")?;
    let overlays = parse_overlays(session, args)?;

    let target = session.resolve_path(raw_path);
    let entry = match resolve_fcu_entry_file(&target) {
        Ok(p) => p,
        Err(e) => return Ok(ToolOutcome::domain_error("check_entry_error", e)),
    };
    let sysroot = match session.resolve_effective_sysroot(&entry) {
        Ok(s) => s,
        Err(e) => return Ok(ToolOutcome::domain_error("sysroot_not_found", e)),
    };
    let materialized = match materialize_overlay_workspace(&entry, &overlays) {
        Ok(m) => m,
        Err(e) => return Ok(ToolOutcome::domain_error("overlay_error", e)),
    };

    match check_path_fcu(
        &materialized.effective_entry,
        &sysroot,
        &session.cache_dir,
        session.jobs,
    ) {
        Ok(mut report) => {
            if let (Some(tmp), Some(orig)) = (
                materialized.temp_root(),
                materialized.source_root.as_deref(),
            ) {
                remap_check_report_paths(&mut report, tmp, orig);
            }
            let has_errors = report.has_errors();
            let payload = check_report_to_json(&report, max_diagnostics);
            Ok(ToolOutcome::with_error_flag(payload, has_errors))
        }
        Err(err) => Ok(ToolOutcome::domain_error("check_failed", err)),
    }
}

fn select_test_packages(
    anchor: &Path,
    workspace: bool,
    member: Option<&str>,
) -> Result<(Vec<PackageManifest>, Option<LoadedUmbrella>), String> {
    let manifest_path = if anchor.is_dir() {
        if anchor.join("umbrella.fl").is_file() {
            anchor.join("umbrella.fl")
        } else if anchor.join("package.fl").is_file() {
            anchor.join("package.fl")
        } else {
            find_nearest_manifest(anchor).ok_or_else(|| {
                format!(
                    "no package.fl or umbrella.fl found in '{}' or its ancestors",
                    anchor.display()
                )
            })?
        }
    } else if anchor.is_file() {
        let fname = anchor.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if fname == "package.fl" || fname == "umbrella.fl" {
            anchor.to_path_buf()
        } else {
            let parent = anchor.parent().unwrap_or_else(|| Path::new("."));
            find_nearest_manifest(parent).ok_or_else(|| {
                format!(
                    "no package.fl or umbrella.fl found for '{}'",
                    anchor.display()
                )
            })?
        }
    } else {
        return Err(format!("path '{}' does not exist", anchor.display()));
    };

    let loaded = parse_manifest_file(&manifest_path)?;
    let umbrella = match &loaded {
        LoadedManifest::VirtualUmbrella { manifest_path, .. } => {
            Some(load_umbrella_from_manifest(manifest_path)?)
        }
        LoadedManifest::Package(pkg) if pkg.umbrella.is_some() => {
            Some(load_umbrella_from_manifest(&pkg.manifest_path)?)
        }
        LoadedManifest::Package(pkg) => discover_umbrella(&pkg.manifest_path)?,
    };

    if let Some(target_member) = member {
        if let Some(ref umb) = umbrella {
            if let Some(found) = umb.find_member(target_member) {
                return Ok((vec![found.clone()], umbrella));
            }
            let available: Vec<&str> = umb.members.iter().map(|m| m.name.as_str()).collect();
            return Err(format!(
                "workspace member '{target_member}' not found (available: {})",
                available.join(", ")
            ));
        }
        if let LoadedManifest::Package(pkg) = loaded {
            if pkg.name == target_member {
                return Ok((vec![pkg], None));
            }
            return Err(format!(
                "package '{target_member}' not found (current package is '{}')",
                pkg.name
            ));
        }
    }

    if workspace {
        if let Some(umb) = umbrella {
            let sorted: Vec<PackageManifest> =
                umb.topo_sorted_members()?.into_iter().cloned().collect();
            return Ok((sorted, Some(umb)));
        }
        if let LoadedManifest::Package(pkg) = loaded {
            return Ok((vec![pkg], None));
        }
    }

    match loaded {
        LoadedManifest::Package(pkg) => Ok((vec![pkg], umbrella)),
        LoadedManifest::VirtualUmbrella { .. } => {
            let umb = umbrella.expect("virtual umbrella loaded");
            let sorted: Vec<PackageManifest> =
                umb.topo_sorted_members()?.into_iter().cloned().collect();
            Ok((sorted, Some(umb)))
        }
    }
}

fn handle_test(session: &mut McpSession, args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let raw_path = optional_str(args, "path")?;
    let filter = optional_str(args, "filter")?.map(str::to_owned);
    let list_only = optional_bool(args, "list_only", false)?;
    let workspace = optional_bool(args, "workspace", false)?;
    let member = optional_str(args, "member")?;

    if workspace && member.is_some() {
        return Err(invalid_params(
            "parameters 'workspace: true' and 'member' cannot be combined",
        ));
    }

    let target = session.resolve_path(raw_path);
    let test_out_dir = session.cache_dir.join("mcp-tests");
    if let Err(e) = fs::create_dir_all(&test_out_dir) {
        return Ok(ToolOutcome::domain_error(
            "io_error",
            format!(
                "cannot create test output directory '{}': {e}",
                test_out_dir.display()
            ),
        ));
    }

    // Workspace or member batch mode
    if workspace || member.is_some() || target.join("umbrella.fl").is_file() {
        let (packages, umbrella) = match select_test_packages(&target, workspace, member) {
            Ok(sel) => sel,
            Err(e) => return Ok(ToolOutcome::domain_error("workspace_error", e)),
        };

        if packages.len() == 1 && !workspace {
            let pkg = &packages[0];
            let graph = match resolve_graph_for_manifest(
                &pkg.manifest_path,
                &ResolveOptions {
                    include_dev_dependencies: true,
                    target: TargetSelection::Default,
                },
                umbrella.as_ref(),
            ) {
                Ok(g) => g,
                Err(e) => return Ok(ToolOutcome::domain_error("manifest_error", e)),
            };
            let entry = graph.primary_node().selected_entry.clone();
            let sysroot = match session.resolve_effective_sysroot(&pkg.root_dir) {
                Ok(s) => s,
                Err(e) => return Ok(ToolOutcome::domain_error("sysroot_not_found", e)),
            };
            let opts = FcuBuildOptions {
                jobs: session.jobs,
                filter,
                list_only,
                include_dev_dependencies: true,
                ..FcuBuildOptions::default()
            };
            return match test_path_fcu(&entry, &sysroot, &session.cache_dir, &test_out_dir, opts) {
                Ok(report) => {
                    let failed = !list_only && report.failed_tests > 0;
                    Ok(ToolOutcome::with_error_flag(
                        test_report_to_json(&report, list_only),
                        failed,
                    ))
                }
                Err(e) => Ok(ToolOutcome::domain_error("test_failed", e)),
            };
        }

        let t0 = Instant::now();
        let total_pkgs = packages.len();
        let mut passed_pkgs = 0usize;
        let mut passed_tests = 0usize;
        let mut failed_tests = 0usize;
        let mut filtered_out = 0usize;
        let mut pkg_results = Vec::with_capacity(total_pkgs);

        for pkg in &packages {
            let pkg_out_dir = test_out_dir.join(&pkg.name);
            let _ = fs::create_dir_all(&pkg_out_dir);
            let entry_res = resolve_graph_for_manifest(
                &pkg.manifest_path,
                &ResolveOptions {
                    include_dev_dependencies: true,
                    target: TargetSelection::Default,
                },
                umbrella.as_ref(),
            )
            .map(|g| g.primary_node().selected_entry.clone());

            let sysroot_res = session.resolve_effective_sysroot(&pkg.root_dir);
            match (entry_res, sysroot_res) {
                (Ok(entry), Ok(sysroot)) => {
                    let opts = FcuBuildOptions {
                        jobs: session.jobs,
                        filter: filter.clone(),
                        list_only,
                        include_dev_dependencies: true,
                        ..FcuBuildOptions::default()
                    };
                    match test_path_fcu(&entry, &sysroot, &session.cache_dir, &pkg_out_dir, opts) {
                        Ok(report) => {
                            if report.failed_tests == 0 {
                                passed_pkgs += 1;
                            }
                            passed_tests += report.passed_tests;
                            failed_tests += report.failed_tests;
                            filtered_out += report.filtered_out;
                            pkg_results.push(test_report_to_json(&report, list_only));
                        }
                        Err(err) => {
                            pkg_results.push(JsonValue::object([
                                ("package", JsonValue::from(pkg.name.as_str())),
                                ("ok", JsonValue::Bool(false)),
                                ("error", JsonValue::from(err)),
                            ]));
                        }
                    }
                }
                (Err(err), _) | (_, Err(err)) => {
                    pkg_results.push(JsonValue::object([
                        ("package", JsonValue::from(pkg.name.as_str())),
                        ("ok", JsonValue::Bool(false)),
                        ("error", JsonValue::from(err)),
                    ]));
                }
            }
        }

        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let payload = workspace_summary_to_json(
            passed_pkgs,
            total_pkgs,
            passed_tests,
            failed_tests,
            filtered_out,
            elapsed_ms,
            pkg_results,
        );
        let is_err = !list_only && (passed_pkgs != total_pkgs || failed_tests > 0);
        return Ok(ToolOutcome::with_error_flag(payload, is_err));
    }

    // Single file / package mode
    let entry = match resolve_fcu_entry_file(&target) {
        Ok(p) => p,
        Err(e) => return Ok(ToolOutcome::domain_error("test_entry_error", e)),
    };
    let sysroot = match session.resolve_effective_sysroot(&entry) {
        Ok(s) => s,
        Err(e) => return Ok(ToolOutcome::domain_error("sysroot_not_found", e)),
    };
    let opts = FcuBuildOptions {
        jobs: session.jobs,
        filter,
        list_only,
        include_dev_dependencies: true,
        ..FcuBuildOptions::default()
    };
    match test_path_fcu(&entry, &sysroot, &session.cache_dir, &test_out_dir, opts) {
        Ok(report) => {
            let failed = !list_only && report.failed_tests > 0;
            Ok(ToolOutcome::with_error_flag(
                test_report_to_json(&report, list_only),
                failed,
            ))
        }
        Err(e) => Ok(ToolOutcome::domain_error("test_failed", e)),
    }
}

fn handle_outline(session: &mut McpSession, args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let raw_path = require_str(args, "path")?;
    let format = optional_enum(args, "format", &["json", "flurry"], "json")?;
    let include_private = optional_bool(args, "include_private", false)?;
    let max_items = optional_positive_usize(args, "max_items")?;
    let overlays = parse_overlays(session, args)?;

    let target = session.resolve_required_path(raw_path);
    let opts = OutlineOptions {
        include_private,
        max_items,
        expand_macros: true,
    };
    match outline_path(&target, &overlays, &opts) {
        Ok(json) => {
            let payload = if format == "flurry" {
                let rendered = render_outline_flurry(&json);
                attach_rendered_field(json, "flurry", rendered)
            } else {
                json
            };
            Ok(ToolOutcome::ok(payload))
        }
        Err(e) => Ok(ToolOutcome::domain_error("outline_failed", e)),
    }
}

fn handle_query_symbol(
    session: &mut McpSession,
    args: &JsonValue,
) -> Result<ToolOutcome, RpcError> {
    let pattern = require_str(args, "pattern")?;
    let raw_path = optional_str(args, "path")?;
    let max_results = optional_positive_usize(args, "max_results")?;
    let root = session.resolve_path(raw_path);

    match query_symbol(&mut session.analyzer, &root, pattern, max_results) {
        Ok(json) => Ok(ToolOutcome::ok(json)),
        Err(e) => Ok(ToolOutcome::domain_error("query_symbol_failed", e)),
    }
}

fn handle_query_def(session: &mut McpSession, args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let file = require_str(args, "file")?;
    let line = require_positive_usize(args, "line")?;
    let col = require_positive_usize(args, "col")?;
    let overlays = parse_overlays(session, args)?;
    let file_path = session.resolve_required_path(file);

    match query_def(&mut session.analyzer, &file_path, line, col, &overlays) {
        Ok(json) => {
            let is_err = !json_ok_flag(&json);
            Ok(ToolOutcome::with_error_flag(json, is_err))
        }
        Err(e) => Ok(ToolOutcome::domain_error("query_def_failed", e)),
    }
}

fn handle_query_refs(session: &mut McpSession, args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let target_arg = optional_str(args, "target")?;
    let file_arg = optional_str(args, "file")?;
    let line_arg = optional_positive_usize(args, "line")?;
    let col_arg = optional_positive_usize(args, "col")?;
    let max_results = optional_positive_usize(args, "max_results")?;
    let overlays = parse_overlays(session, args)?;

    let effective_target = if let Some(t) = target_arg.filter(|s| !s.trim().is_empty()) {
        resolve_refs_target(session, t)
    } else if let (Some(file), Some(line), Some(col)) = (file_arg, line_arg, col_arg) {
        let abs = session.resolve_required_path(file);
        format!("{}:{line}:{col}", abs.display())
    } else {
        return Err(invalid_params(
            "flurry_query_refs requires either 'target' or all of ('file', 'line', 'col')",
        ));
    };

    match query_refs(
        &mut session.analyzer,
        &session.workspace_root,
        &effective_target,
        max_results,
        &overlays,
    ) {
        Ok(json) => {
            let is_err = !json_ok_flag(&json);
            Ok(ToolOutcome::with_error_flag(json, is_err))
        }
        Err(e) => Ok(ToolOutcome::domain_error("query_refs_failed", e)),
    }
}

/// If `target` has the form `<relative_file>:<line>:<col>`, resolve `<relative_file>`
/// against `session.workspace_root`; otherwise leave symbol names intact.
fn resolve_refs_target(session: &McpSession, raw: &str) -> String {
    let mut parts = raw.rsplitn(3, ':');
    if let (Some(col), Some(line), Some(file_part)) = (parts.next(), parts.next(), parts.next())
        && col.chars().all(|c| c.is_ascii_digit())
        && line.chars().all(|c| c.is_ascii_digit())
        && !col.is_empty()
        && !line.is_empty()
        && !file_part.is_empty()
    {
        let resolved = session.resolve_required_path(file_part);
        return format!("{}:{line}:{col}", resolved.display());
    }
    raw.to_owned()
}

fn handle_query_impls(session: &mut McpSession, args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let target = require_str(args, "target")?;
    let raw_path = optional_str(args, "path")?;
    let why_not = optional_str(args, "why_not")?;
    let overlays = parse_overlays(session, args)?;
    let root = session.resolve_path(raw_path);
    let sysroot = session.resolve_effective_sysroot(&root).ok();

    match query_impls(
        &mut session.analyzer,
        &root,
        target,
        why_not,
        sysroot.as_deref(),
        Some(&session.cache_dir),
        &overlays,
    ) {
        Ok(json) => Ok(ToolOutcome::ok(json)),
        Err(e) => Ok(ToolOutcome::domain_error("query_impls_failed", e)),
    }
}

fn handle_query_type(session: &mut McpSession, args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let file = require_str(args, "file")?;
    let line = require_positive_usize(args, "line")?;
    let col = require_positive_usize(args, "col")?;
    let overlays = parse_overlays(session, args)?;
    let file_path = session.resolve_required_path(file);
    let sysroot = session.resolve_effective_sysroot(&file_path).ok();

    match query_type(
        &mut session.analyzer,
        &file_path,
        line,
        col,
        sysroot.as_deref(),
        Some(&session.cache_dir),
        &overlays,
    ) {
        Ok(json) => {
            let is_err = !json_ok_flag(&json);
            Ok(ToolOutcome::with_error_flag(json, is_err))
        }
        Err(e) => Ok(ToolOutcome::domain_error("query_type_failed", e)),
    }
}

fn handle_inspect_item(
    session: &mut McpSession,
    args: &JsonValue,
) -> Result<ToolOutcome, RpcError> {
    let item = require_str(args, "item")?;
    let raw_path = optional_str(args, "path")?;
    let overlays = parse_overlays(session, args)?;
    let input = session.resolve_path(raw_path);
    let sysroot = match session.resolve_effective_sysroot(&input) {
        Ok(s) => s,
        Err(e) => return Ok(ToolOutcome::domain_error("sysroot_not_found", e)),
    };

    match inspect_item(&input, item, &sysroot, &session.cache_dir, &overlays) {
        Ok(json) => {
            let is_err = !json_ok_flag(&json);
            Ok(ToolOutcome::with_error_flag(json, is_err))
        }
        Err(e) => Ok(ToolOutcome::domain_error("inspect_item_failed", e)),
    }
}

fn handle_inspect_verify(
    session: &mut McpSession,
    args: &JsonValue,
) -> Result<ToolOutcome, RpcError> {
    let item = require_str(args, "item")?;
    let raw_path = optional_str(args, "path")?;
    let overlays = parse_overlays(session, args)?;
    let input = session.resolve_path(raw_path);
    let sysroot = match session.resolve_effective_sysroot(&input) {
        Ok(s) => s,
        Err(e) => return Ok(ToolOutcome::domain_error("sysroot_not_found", e)),
    };

    match inspect_verify(&input, item, &sysroot, &session.cache_dir, &overlays) {
        Ok(json) => {
            let is_err = !json_ok_flag(&json);
            Ok(ToolOutcome::with_error_flag(json, is_err))
        }
        Err(e) => Ok(ToolOutcome::domain_error("inspect_verify_failed", e)),
    }
}

fn handle_expand(session: &mut McpSession, args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let raw_path = require_str(args, "path")?;
    let item = optional_str(args, "item")?;
    let line = optional_positive_usize(args, "line")?;
    let format = optional_enum(args, "format", &["json", "flurry"], "json")?;
    let overlays = parse_overlays(session, args)?;
    let input = session.resolve_required_path(raw_path);

    match expand_source(&input, item, line, &overlays) {
        Ok(json) => {
            let payload = if format == "flurry" {
                let rendered = render_expand_flurry(&json);
                attach_rendered_field(json, "flurry", rendered)
            } else {
                json
            };
            Ok(ToolOutcome::ok(payload))
        }
        Err(e) => Ok(ToolOutcome::domain_error("expand_failed", e)),
    }
}

fn handle_dump(session: &mut McpSession, args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let raw_path = optional_str(args, "path")?;
    let emit = optional_enum(args, "emit", &["ast", "hir", "iir", "llvm", "asm"], "iir")?;
    let item = optional_str(args, "item")?;
    let max_lines = optional_positive_usize(args, "max_lines")?;

    let target = session.resolve_path(raw_path);
    let entry = match resolve_fcu_entry_file(&target) {
        Ok(p) => p,
        Err(e) => return Ok(ToolOutcome::domain_error("dump_entry_error", e)),
    };

    let full_dump_res = match emit {
        "ast" => dump_ast_or_hir(&entry, true),
        "hir" => dump_ast_or_hir(&entry, false),
        "iir" => match session.resolve_effective_sysroot(&entry) {
            Ok(sysroot) => dump_iir_path_fcu(&entry, &sysroot, &session.cache_dir, session.jobs),
            Err(e) => return Ok(ToolOutcome::domain_error("sysroot_not_found", e)),
        },
        "llvm" | "asm" => {
            let sysroot = match session.resolve_effective_sysroot(&entry) {
                Ok(s) => s,
                Err(e) => return Ok(ToolOutcome::domain_error("sysroot_not_found", e)),
            };
            let kind = if emit == "llvm" {
                SingleModuleArtifact::LlvmIr
            } else {
                SingleModuleArtifact::Assembly
            };
            let opts = FcuBuildOptions {
                jobs: session.jobs,
                ..FcuBuildOptions::default()
            };
            emit_artifact_path_fcu(&entry, &sysroot, &session.cache_dir, opts, kind)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        }
        _ => unreachable!(),
    };

    match full_dump_res {
        Ok(full_dump) => {
            let (sliced, truncated) = filter_dump_by_item(emit, &full_dump, item, max_lines);
            let line_count = sliced.lines().count();
            let payload = JsonValue::object([
                ("ok", JsonValue::Bool(true)),
                ("emit", JsonValue::from(emit)),
                ("path", JsonValue::from(entry.display().to_string())),
                (
                    "item",
                    match item {
                        Some(s) => JsonValue::from(s),
                        None => JsonValue::Null,
                    },
                ),
                ("truncated", JsonValue::Bool(truncated)),
                ("line_count", JsonValue::from(line_count)),
                ("content", JsonValue::from(sliced)),
            ]);
            Ok(ToolOutcome::ok(payload))
        }
        Err(e) => Ok(ToolOutcome::domain_error("dump_failed", e)),
    }
}

fn handle_eval(session: &mut McpSession, args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let expr = require_str(args, "expr")?;
    let pkg = optional_str(args, "pkg")?;
    let mode = optional_enum(args, "mode", &["comptime", "runtime"], "comptime")?;
    let layout = optional_bool(args, "layout", false)?;
    let overlays = parse_overlays(session, args)?;

    let pkg_path = pkg.map(|p| session.resolve_required_path(p));
    let anchor = pkg_path.as_deref().unwrap_or(&session.workspace_root);
    let sysroot = match session.resolve_effective_sysroot(anchor) {
        Ok(s) => s,
        Err(e) => return Ok(ToolOutcome::domain_error("sysroot_not_found", e)),
    };
    let comptime = mode != "runtime";

    match eval_expression(
        expr,
        pkg_path.as_deref(),
        comptime,
        layout,
        &sysroot,
        &session.cache_dir,
        &overlays,
    ) {
        Ok(json) => {
            let is_err = !json_ok_flag(&json);
            Ok(ToolOutcome::with_error_flag(json, is_err))
        }
        Err(e) => Ok(ToolOutcome::domain_error("eval_failed", e)),
    }
}

fn handle_explain(args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let code = optional_str(args, "code")?;
    let list = optional_bool(args, "list", false)?;
    let stage = optional_str(args, "stage")?;

    if list || code.is_none() {
        Ok(ToolOutcome::ok(list_codes_to_json(stage)))
    } else {
        let code = code.expect("checked above");
        match explain_to_json(code) {
            Ok(json) => Ok(ToolOutcome::ok(json)),
            Err(e) => Ok(ToolOutcome::domain_error("unknown_error_code", e)),
        }
    }
}

fn handle_refactor_rename(
    session: &mut McpSession,
    args: &JsonValue,
) -> Result<ToolOutcome, RpcError> {
    let file = require_str(args, "file")?;
    let line = require_positive_usize(args, "line")?;
    let col = require_positive_usize(args, "col")?;
    let new_name = require_str(args, "new_name")?;
    let dry_run = optional_bool(args, "dry_run", false)?;

    let file_path = session.resolve_required_path(file);
    let empty_overlays = FileOverlays::default();
    match refactor_rename(
        &mut session.analyzer,
        &file_path,
        line,
        col,
        new_name,
        dry_run,
        &empty_overlays,
    ) {
        Ok(json) => {
            let is_err = !json_ok_flag(&json);
            Ok(ToolOutcome::with_error_flag(json, is_err))
        }
        Err(e) => Ok(ToolOutcome::domain_error("refactor_rename_failed", e)),
    }
}

fn handle_metadata(session: &mut McpSession, args: &JsonValue) -> Result<ToolOutcome, RpcError> {
    let raw_path = optional_str(args, "path")?;
    let target = session.resolve_path(raw_path);
    let opts = MetadataOptions {
        path: Some(target),
        format: MetadataFormat::Json,
    };
    match render_metadata(&opts) {
        Ok(raw_json) => match JsonValue::parse(&raw_json) {
            Ok(json) => Ok(ToolOutcome::ok(json)),
            Err(err) => Ok(ToolOutcome::domain_error(
                "metadata_parse_error",
                format!("failed to parse metadata JSON: {err}"),
            )),
        },
        Err(e) => Ok(ToolOutcome::domain_error("metadata_failed", e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const EXPECTED_TOOL_NAMES: &[&str] = &[
        "flurry_check",
        "flurry_test",
        "flurry_outline",
        "flurry_query_symbol",
        "flurry_query_def",
        "flurry_query_refs",
        "flurry_query_impls",
        "flurry_query_type",
        "flurry_inspect_item",
        "flurry_inspect_verify",
        "flurry_expand",
        "flurry_dump",
        "flurry_eval",
        "flurry_explain",
        "flurry_refactor_rename",
        "flurry_metadata",
    ];

    #[test]
    fn registers_all_16_tools_with_valid_json_schemas() {
        let defs = all_tool_definitions();
        assert_eq!(defs.len(), 16);

        let names: Vec<&str> = defs.iter().map(|d| d.name).collect();
        assert_eq!(names, EXPECTED_TOOL_NAMES);

        let unique: BTreeSet<&str> = names.iter().copied().collect();
        assert_eq!(unique.len(), 16);

        for def in &defs {
            assert!(
                !def.description.trim().is_empty(),
                "tool {} must have a description",
                def.name
            );
            let schema = &def.input_schema;
            assert_eq!(
                schema.get_str("type"),
                Some("object"),
                "tool {} inputSchema must be type=object",
                def.name
            );
            assert_eq!(
                schema.get_bool("additionalProperties"),
                Some(false),
                "tool {} inputSchema should forbid unknown properties",
                def.name
            );
            let props = schema
                .get("properties")
                .and_then(|p| p.as_object())
                .unwrap_or_else(|| panic!("tool {} missing properties object", def.name));

            let prop_names: BTreeSet<&str> = props.iter().map(|(k, _)| k.as_str()).collect();
            for (prop_name, prop_schema) in props {
                assert!(
                    prop_schema
                        .get_str("description")
                        .is_some_and(|s| !s.trim().is_empty()),
                    "tool {}.{} must have a description",
                    def.name,
                    prop_name
                );
                let has_type = prop_schema.get_str("type").is_some();
                let has_one_of = prop_schema.get_array("oneOf").is_some();
                assert!(
                    has_type || has_one_of,
                    "tool {}.{} must declare 'type' or 'oneOf'",
                    def.name,
                    prop_name
                );
            }

            if let Some(required) = schema.get_array("required") {
                for req in required {
                    let req_name = req.as_str().expect("required entries must be strings");
                    assert!(
                        prop_names.contains(req_name),
                        "tool {} marks '{}' required but it is not in properties",
                        def.name,
                        req_name
                    );
                }
            }

            // Round-trip through JSON serialization to guarantee RFC 8259 validity.
            let encoded = def.to_json().to_json_string();
            assert!(!encoded.contains('\n'));
            let reparsed = JsonValue::parse(&encoded).expect("tool schema must round-trip JSON");
            assert_eq!(reparsed.get_str("name"), Some(def.name));
        }
    }

    #[test]
    fn parameter_validation_returns_invalid_params_errors() {
        let mut session = McpSession::new(PathBuf::from("."), None, None);
        let empty = JsonValue::object(Vec::<(&str, JsonValue)>::new());

        // Unknown tool -> -32602
        let err = dispatch_tool(&mut session, "flurry_unknown", &empty).unwrap_err();
        assert_eq!(err.code, ERR_INVALID_PARAMS);

        // Missing required string -> -32602
        let err = dispatch_tool(&mut session, "flurry_eval", &empty).unwrap_err();
        assert_eq!(err.code, ERR_INVALID_PARAMS);

        // Invalid enum value -> -32602
        let bad_emit = JsonValue::object([("emit", JsonValue::from("nir"))]);
        let err = dispatch_tool(&mut session, "flurry_dump", &bad_emit).unwrap_err();
        assert_eq!(err.code, ERR_INVALID_PARAMS);

        // 0-based line rejected (CLI/MCP positions are 1-based) -> -32602
        let bad_pos = JsonValue::object([
            ("file", JsonValue::from("src/lib.fl")),
            ("line", JsonValue::Int(0)),
            ("col", JsonValue::Int(1)),
        ]);
        let err = dispatch_tool(&mut session, "flurry_query_def", &bad_pos).unwrap_err();
        assert_eq!(err.code, ERR_INVALID_PARAMS);

        // Mutually exclusive workspace + member -> -32602
        let bad_test = JsonValue::object([
            ("workspace", JsonValue::Bool(true)),
            ("member", JsonValue::from("pkg_a")),
        ]);
        let err = dispatch_tool(&mut session, "flurry_test", &bad_test).unwrap_err();
        assert_eq!(err.code, ERR_INVALID_PARAMS);

        // flurry_query_refs with neither target nor file/line/col -> -32602
        let err = dispatch_tool(&mut session, "flurry_query_refs", &empty).unwrap_err();
        assert_eq!(err.code, ERR_INVALID_PARAMS);
    }

    #[test]
    fn explain_tool_returns_structured_catalog_and_entries() {
        let mut session = McpSession::new(PathBuf::from("."), None, None);

        let list_args = JsonValue::object([("list", JsonValue::Bool(true))]);
        let outcome = dispatch_tool(&mut session, "flurry_explain", &list_args).unwrap();
        assert!(!outcome.is_error);
        assert!(outcome.payload.as_object().is_some());

        let known_code = JsonValue::object([("code", JsonValue::from("E1001"))]);
        let outcome = dispatch_tool(&mut session, "flurry_explain", &known_code).unwrap();
        assert!(!outcome.is_error);
        assert_eq!(outcome.payload.get_str("code"), Some("E1001"));

        let unknown_code = JsonValue::object([("code", JsonValue::from("E9999"))]);
        let outcome = dispatch_tool(&mut session, "flurry_explain", &unknown_code).unwrap();
        assert!(outcome.is_error);
        assert_eq!(outcome.payload.get_bool("ok"), Some(false));
    }

    #[test]
    fn outline_tool_works_with_in_memory_overlay_and_flurry_format() {
        let mut session = McpSession::new(PathBuf::from("."), None, None);
        let virtual_file = "/tmp/luna_mcp_virtual_outline_test.fl";
        let args = JsonValue::object([
            ("path", JsonValue::from(virtual_file)),
            ("format", JsonValue::from("flurry")),
            (
                "overlays",
                JsonValue::object([(
                    virtual_file,
                    JsonValue::from("pub fn greet(x: u64) -> u64 { x + 1u64 }\n"),
                )]),
            ),
        ]);
        let outcome = dispatch_tool(&mut session, "flurry_outline", &args).unwrap();
        assert!(!outcome.is_error, "unexpected error: {}", outcome.payload);
        assert_eq!(outcome.payload.get_str("format"), Some("flurry"));
        let rendered = outcome
            .payload
            .get_str("rendered")
            .expect("flurry rendered string present");
        assert!(rendered.contains("greet"), "rendered outline: {rendered}");
        assert!(
            !rendered.contains("x + 1u64"),
            "function body must be stripped from outline: {rendered}"
        );
    }
}
