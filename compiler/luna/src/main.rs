//! Pure-FCU Flurry CLI entrypoint (`check`, `build`, `test`, `run`, `dump`, `clean`, `fmt`, `lsp`, and package management).

use luna::agent::format::{OutputFormat, render_check_report};
use luna::cli::{self, Command, Emit, HostOutput, InspectCommand, QueryCommand};
use luna::fcu_driver::{
    FcuBuildOptions, FlimgBuildContext, IirDumpError, build_path_fcu, dump_ast_or_hir,
    dump_iir_entry_fcu, emit_artifact_path_fcu, fcu_default_lto_mode, fcu_opt_level,
    format_test_report_with_options, invoke_comptime_entry_fcu_with_options,
    test_path_fcu_with_timeout,
};
use luna::host::fcu_codegen::SingleModuleArtifact;
use luna::pkg::sysroot::{SysrootContext, resolve_sysroot};

mod output;

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};

fn main() -> ExitCode {
    luna::timings::init();
    let mut command = match cli::parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(message) => {
            report_error(&message);
            let _ = writeln!(io::stderr().lock(), "\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };

    if let Command::Fmt(sub_args) = command {
        return fmt::run_cli(sub_args);
    }
    if let Command::Lsp(sub_args) = command {
        return luna::lsp::run_lsp_cli(sub_args);
    }
    if let Command::Mcp(sub_args) = command {
        return luna::mcp::McpServer::run_cli(sub_args);
    }

    luna::diagnostic_render::reset_emitted_diagnostic();

    if let Command::Run(mut request) = command {
        request.options.incremental.single_shot = true;
        let run_res = request.execute();
        luna::timings::report_if_enabled();
        return match run_res {
            Ok(code) => ExitCode::from(code as u8),
            Err(message) => {
                if !luna::diagnostic_render::has_emitted_diagnostic() {
                    report_error(&message);
                }
                ExitCode::FAILURE
            }
        };
    }

    match &mut command {
        Command::Check(options)
        | Command::Compile(options)
        | Command::Host { options, .. }
        | Command::Test { options, .. }
        | Command::Invoke { options, .. }
        | Command::Interpret { options, .. }
        | Command::Instantiate { options, .. }
        | Command::AnalyzeTextRegions { options, .. }
        | Command::AnalyzeResources { options, .. } => {
            options.incremental.single_shot = true;
        }
        Command::Workspace(request) => {
            request.options.incremental.single_shot = !request.workspace;
        }
        Command::Run(_)
        | Command::Fmt(_)
        | Command::Symbolize(_)
        | Command::Demangle { .. }
        | Command::Lsp(_)
        | Command::Mcp(_)
        | Command::Explain { .. }
        | Command::Outline { .. }
        | Command::Query(_)
        | Command::Inspect(_)
        | Command::Expand { .. }
        | Command::Eval { .. }
        | Command::RefactorRename { .. }
        | Command::PackageStream { .. }
        | Command::ServeRpc { .. }
        | Command::Help
        | Command::HelpTopic(_)
        | Command::Clean { .. }
        | Command::PkgInit(_)
        | Command::PkgTree(_)
        | Command::PkgLock(_)
        | Command::PkgMetadata(_)
        | Command::PkgAdd(_) => {}
    }

    let result = match command {
        Command::Fmt(_) | Command::Lsp(_) | Command::Mcp(_) | Command::Run(_) => unreachable!(),
        Command::Explain {
            code,
            list,
            stage,
            format,
        } => {
            let text = if list || code.is_none() {
                Ok(luna::agent::explain::list_codes(stage.as_deref(), format))
            } else {
                luna::agent::explain::explain_code(code.as_deref().unwrap_or(""), format)
            };
            text.and_then(|s| output::write_stdout(&s))
        }
        Command::Outline {
            input,
            format,
            include_private,
            max_items,
            expand_macros,
            overlays,
            output: out_path,
        } => {
            let opts = luna::agent::outline::OutlineOptions {
                include_private,
                max_items,
                expand_macros,
            };
            luna::agent::outline::outline_path(&input, &overlays, &opts).and_then(|json| {
                let text = if format == "json" {
                    json.to_json_string()
                } else {
                    luna::agent::outline::render_outline_flurry(&json)
                };
                write_optional_output(&input, out_path.as_deref(), &text)
            })
        }
        Command::Query(cmd) => run_query(cmd),
        Command::Inspect(cmd) => run_inspect(cmd),
        Command::Expand {
            input,
            item,
            line,
            format,
            overlays,
            output: out_path,
        } => luna::agent::inspect::expand_source(&input, item.as_deref(), line, &overlays)
            .and_then(|json| {
                let text = if format == "json" {
                    json.to_json_string()
                } else {
                    luna::agent::inspect::render_expand_flurry(&json)
                };
                write_optional_output(&input, out_path.as_deref(), &text)
            }),
        Command::Eval {
            expr,
            pkg,
            comptime,
            layout,
            format,
            sysroot,
            cache_dir,
            overlays,
        } => run_eval(
            &expr,
            pkg.as_deref(),
            comptime,
            layout,
            format,
            sysroot.as_deref(),
            cache_dir.as_deref(),
            &overlays,
        ),
        Command::RefactorRename {
            target,
            new_name,
            dry_run,
            format,
            sysroot,
            overlays,
        } => run_refactor_rename(
            &target,
            &new_name,
            dry_run,
            format,
            sysroot.as_deref(),
            &overlays,
        ),
        Command::Symbolize(q)=>q.execute().and_then(|text|output::write_stdout(&text)),
        Command::Demangle { detailed, names } => demangle(detailed, names).map_err(|e| e.to_string()),
        Command::Workspace(request) => request.execute(),
        Command::PkgInit(opts) => {
            luna::pkg::ops::init_package(&opts).and_then(|msg| output::write_stdout(&msg))
        }
        Command::PkgTree(opts) => {
            luna::pkg::ops::render_tree(&opts).and_then(|msg| output::write_stdout(&msg))
        }
        Command::PkgLock(opts) => {
            luna::pkg::ops::run_lock(&opts).and_then(|msg| output::write_stdout(&msg))
        }
        Command::PkgMetadata(opts) => {
            luna::pkg::ops::render_metadata(&opts).and_then(|msg| output::write_stdout(&msg))
        }
        Command::PkgAdd(opts) => {
            luna::pkg::ops::add_dependency(&opts).and_then(|msg| output::write_stdout(&msg))
        }
        Command::Help => output::write_stdout(cli::HELP),
        Command::HelpTopic(text) => output::write_stdout(&text),
        Command::Clean { cache_dir } => luna::package_cache::clean_cache(cache_dir.as_deref())
            .and_then(|report| output::write_stdout(&report.to_string())),
        Command::Check(options) => run_fcu_check(&options),
        Command::Host {
            options,
            entry,
            output_kind,
            optimization,
            protocols,
            ..
        } => run_fcu_build(&options, &entry, output_kind, optimization, protocols),
        Command::Test {
            options,
            optimization,
            list_only,
            filter,
            protocols,
            timeout,
            ..
        } => run_fcu_test(&options, optimization, list_only, filter, protocols, timeout),
        Command::Compile(options) => {
            let materialized = if !options.overlays.is_empty() {
                Some(luna::agent::overlay::materialize_overlay_workspace(
                    &options.input,
                    &options.overlays,
                ))
            } else {
                None
            };
            let effective_res = match materialized {
                Some(Ok(m)) => Ok((Some(m), ())),
                Some(Err(e)) => Err(e),
                None => Ok((None, ())),
            };
            effective_res.and_then(|(mat, ())| {
                let effective = mat
                    .as_ref()
                    .map(|m| m.effective_entry.as_path())
                    .unwrap_or(options.input.as_path());
                match options.emit {
                    Emit::Ast => dump_ast_or_hir(effective, true).and_then(|dump| {
                        let (filtered, _) = luna::agent::inspect::filter_dump_by_item(
                            "ast",
                            &dump,
                            options.dump_item.as_deref(),
                            options.dump_max_lines,
                        );
                        write_text_output(&options, &filtered)
                    }),
                    Emit::Hir => dump_ast_or_hir(effective, false).and_then(|dump| {
                        let (filtered, _) = luna::agent::inspect::filter_dump_by_item(
                            "hir",
                            &dump,
                            options.dump_item.as_deref(),
                            options.dump_max_lines,
                        );
                        write_text_output(&options, &filtered)
                    }),
                    other => Err(format!(
                        "`--emit {other:?}` was retired with the legacy NIR pipeline; use `--emit ast`, `--emit hir`, `--emit iir`, `--emit llvm`, or `--emit asm`"
                    )),
                }
            })
        }
        Command::Instantiate { options, entry, .. } => run_fcu_dump_iir(&options, &entry),
        Command::PackageStream { capacity } => luna::package_stream::serve(
            &mut io::stdin().lock(),
            &mut io::stdout().lock(),
            capacity,
        ),
        Command::ServeRpc {
            workspace,
            sysroot,
            cache_dir,
            cache_entries,
            jobs,
        } => {
            let root_res = match workspace {
                Some(dir) => Ok(dir),
                None => std::env::current_dir()
                    .map_err(|e| format!("failed to determine current directory: {e}")),
            };
            root_res.and_then(|workspace_root| {
                let mut server = luna::serve_rpc::ServeRpcServer::new(
                    workspace_root,
                    sysroot,
                    cache_dir,
                    cache_entries,
                    jobs,
                );
                match server.run_stdio() {
                    Ok(0) => Ok(()),
                    Ok(_) => Err("serve rpc exited without shutdown".into()),
                    Err(e) => Err(format!("serve rpc I/O error: {e}")),
                }
            })
        }
        Command::Invoke { options, entry, .. } => resolve_bare_sysroot(&options)
            .and_then(|sysroot| {
                let cache_dir = options.incremental.effective_cache_dir();
                let jobs = options.incremental.effective_jobs();
                let target = options.build_targets.effective_fcu_target();
                let build_ctx = FlimgBuildContext::from_cli(
                    &options.build_modes,
                    &options.build_targets,
                    fcu_iir::OptimizationLevel::O0,
                    &options.debug,
                );
                invoke_comptime_entry_fcu_with_options(
                    &options.input,
                    &sysroot,
                    &cache_dir,
                    jobs,
                    &entry,
                    Some(&target),
                    &build_ctx,
                )
            })
            .and_then(|out| write_text_output(&options, &out)),
        Command::Interpret { .. }
        | Command::AnalyzeTextRegions { .. }
        | Command::AnalyzeResources { .. } => Err(
            "legacy NIR inspection/interpreter subcommands were retired in the pure-FCU architecture; use `luna check`, `luna build`, `luna test`, `luna inspect`, or `luna eval`"
                .into(),
        ),
    };

    luna::timings::report_if_enabled();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            if !luna::diagnostic_render::has_emitted_diagnostic() {
                report_error(&message);
            }
            ExitCode::FAILURE
        }
    }
}

fn resolve_bare_sysroot(options: &cli::Options) -> Result<PathBuf, String> {
    let start_dir = if options.input.is_dir() {
        Some(options.input.as_path())
    } else {
        options.input.parent()
    };
    resolve_sysroot(
        options.sysroot.as_deref(),
        false,
        SysrootContext::Package,
        start_dir,
    )?
    .ok_or_else(|| {
        "cannot locate Flurry sysroot; pass `--sysroot <dir>` or set LUNA_SYSROOT".into()
    })
}

fn run_fcu_check(options: &cli::Options) -> Result<(), String> {
    let sysroot = resolve_bare_sysroot(options)?;
    let cache_dir = options.incremental.acquire_cache_dir();
    let jobs = options.incremental.effective_jobs();
    let target = options.build_targets.effective_fcu_target();
    let build_ctx = luna::fcu_driver::FlimgBuildContext::from_cli(
        &options.build_modes,
        &options.build_targets,
        fcu_iir::OptimizationLevel::O0,
        &options.debug,
    );
    let _materialized = if !options.overlays.is_empty() {
        Some(luna::agent::overlay::materialize_overlay_workspace(
            &options.input,
            &options.overlays,
        )?)
    } else {
        None
    };
    let effective_entry = _materialized
        .as_ref()
        .map(|m| m.effective_entry.as_path())
        .unwrap_or(options.input.as_path());
    let report = luna::fcu_driver::check_path_fcu_with_context(
        effective_entry,
        &sysroot,
        &cache_dir,
        jobs,
        Some(&target),
        &build_ctx,
    )?;
    if options.output_options.format != OutputFormat::Text {
        let rendered = render_check_report(&report, &options.output_options);
        if !rendered.is_empty() {
            output::write_stdout(&rendered)?;
        }
        if report.has_errors() {
            luna::diagnostic_render::mark_emitted_diagnostic();
            return Err("compilation failed".into());
        }
        return Ok(());
    }
    if !report.diagnostics.is_empty() {
        luna::fcu_driver::emit_fcu_diagnostics_to_stderr(&report.diagnostics);
    }
    if report.has_errors() {
        return Err(if report.diagnostics.is_empty() {
            "compilation failed".into()
        } else {
            report.diagnostics.join("")
        });
    }
    Ok(())
}

fn run_fcu_dump_iir(options: &cli::Options, entry: &str) -> Result<(), String> {
    let start = std::time::Instant::now();
    let sysroot = resolve_bare_sysroot(options)?;
    let cache_dir = options.incremental.effective_cache_dir();
    let jobs = options.incremental.effective_jobs();
    let _materialized = if !options.overlays.is_empty() {
        Some(luna::agent::overlay::materialize_overlay_workspace(
            &options.input,
            &options.overlays,
        )?)
    } else {
        None
    };
    let effective_entry = _materialized
        .as_ref()
        .map(|m| m.effective_entry.as_path())
        .unwrap_or(options.input.as_path());
    let target = options.build_targets.effective_fcu_target();
    let build_ctx = FlimgBuildContext::from_cli(
        &options.build_modes,
        &options.build_targets,
        fcu_iir::OptimizationLevel::O0,
        &options.debug,
    );
    let dump = match dump_iir_entry_fcu(
        effective_entry,
        &sysroot,
        &cache_dir,
        jobs,
        Some(&target),
        &build_ctx,
        Some(entry),
    ) {
        Ok(dump) => dump,
        Err(IirDumpError::Setup(message)) => return Err(message),
        Err(IirDumpError::Diagnostics(records)) => {
            if options.output_options.format == OutputFormat::Text {
                luna::fcu_driver::emit_fcu_diagnostics_to_stderr(&records);
            } else {
                use luna::agent::format::{
                    DiagnosticSummary, parse_rendered_fcu_diagnostics, render_diagnostics,
                };
                let ds = parse_rendered_fcu_diagnostics(&records);
                let summary = DiagnosticSummary::from_diagnostics(
                    "dump",
                    &ds,
                    0,
                    start.elapsed().as_secs_f64() * 1000.0,
                );
                output::write_stdout(&render_diagnostics(&ds, &summary, &options.output_options))?;
                luna::diagnostic_render::mark_emitted_diagnostic();
            }
            return Err("IIR lowering failed".into());
        }
    };
    let (filtered, _) = luna::agent::inspect::filter_dump_by_item(
        "iir",
        &dump,
        options.dump_item.as_deref(),
        options.dump_max_lines,
    );
    write_text_output(options, &filtered)
}

fn run_fcu_build(
    options: &cli::Options,
    entry: &str,
    output_kind: HostOutput,
    optimization: Option<luna::host::OptimizationLevel>,
    protocols: Option<(String, String)>,
) -> Result<(), String> {
    let sysroot = resolve_bare_sysroot(options)?;
    let cache_dir = options.incremental.acquire_cache_dir();
    let jobs = options.incremental.effective_jobs();
    // Keep the mirrored dependency tree alive until emission or linking
    // finishes. Output defaults and overwrite guards use the original path.
    let materialized =
        luna::agent::overlay::materialize_overlay_workspace(&options.input, &options.overlays)?;
    let effective_entry = materialized.effective_entry.as_path();
    let opt_level = fcu_opt_level(optimization);
    let explicit_entry = (entry != "main").then(|| entry.to_string());
    let (copy_protocol, drop_protocol) = protocols
        .map(|(c, d)| (Some(c), Some(d)))
        .unwrap_or((None, None));

    if matches!(output_kind, HostOutput::Llvm | HostOutput::Assembly) {
        let fcu_opts = FcuBuildOptions {
            debug: options.debug.clone(),
            opt_level,
            lto_mode: fcu_iir::LtoMode::None,
            jobs,
            verify_modules: true,
            target_triple: options.build_targets.effective_llvm_triple(),
            target_spec: Some(options.build_targets.effective_fcu_target()),
            target_cpu: options.build_targets.target_cpu.clone(),
            target_attrs: options.build_targets.effective_llvm_target_attrs(),
            build_mode: options.build_modes.default_mode.clone(),
            package_build_modes: options.build_modes.package_modes.clone(),
            entry_fn: explicit_entry,
            copy_protocol,
            drop_protocol,
            ..FcuBuildOptions::default()
        };
        let kind = if output_kind == HostOutput::Assembly {
            SingleModuleArtifact::Assembly
        } else {
            SingleModuleArtifact::LlvmIr
        };
        let bytes = emit_artifact_path_fcu(effective_entry, &sysroot, &cache_dir, fcu_opts, kind)?;
        let text = String::from_utf8_lossy(&bytes);
        let emit_kind = if output_kind == HostOutput::Assembly {
            "asm"
        } else {
            "llvm"
        };
        let (filtered, _) = luna::agent::inspect::filter_dump_by_item(
            emit_kind,
            &text,
            options.dump_item.as_deref(),
            options.dump_max_lines,
        );
        return write_text_output(options, &filtered);
    }

    let out_path = match &options.output {
        Some(path) => path.clone(),
        None => {
            let stem = options
                .input
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("a.out");
            Path::new("target").join("luna").join(stem)
        }
    };
    let same_as_input = match (
        std::fs::canonicalize(&options.input),
        std::fs::canonicalize(&out_path),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => options.input == out_path,
    };
    if same_as_input {
        return Err(format!(
            "refusing to overwrite input source '{}' with build output '{}'",
            options.input.display(),
            out_path.display()
        ));
    }

    if matches!(output_kind, HostOutput::Object | HostOutput::Bitcode) {
        let fcu_opts = FcuBuildOptions {
            debug: options.debug.clone(),
            opt_level,
            lto_mode: fcu_iir::LtoMode::None,
            jobs,
            verify_modules: true,
            target_triple: options.build_targets.effective_llvm_triple(),
            target_spec: Some(options.build_targets.effective_fcu_target()),
            target_cpu: options.build_targets.target_cpu.clone(),
            target_attrs: options.build_targets.effective_llvm_target_attrs(),
            build_mode: options.build_modes.default_mode.clone(),
            package_build_modes: options.build_modes.package_modes.clone(),
            entry_fn: explicit_entry,
            copy_protocol,
            drop_protocol,
            ..FcuBuildOptions::default()
        };
        let kind = if output_kind == HostOutput::Bitcode {
            SingleModuleArtifact::Bitcode
        } else {
            SingleModuleArtifact::Object
        };
        let bytes = emit_artifact_path_fcu(effective_entry, &sysroot, &cache_dir, fcu_opts, kind)?;
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                format!("cannot create output directory '{}': {e}", parent.display())
            })?;
        }
        std::fs::write(&out_path, &bytes)
            .map_err(|e| format!("failed to write '{}': {e}", out_path.display()))?;
        return Ok(());
    }

    let fcu_opts = FcuBuildOptions {
        debug: options.debug.clone(),
        opt_level,
        lto_mode: fcu_default_lto_mode(opt_level),
        jobs,
        verify_modules: true,
        target_triple: options.build_targets.effective_llvm_triple(),
        target_spec: Some(options.build_targets.effective_fcu_target()),
        target_cpu: options.build_targets.target_cpu.clone(),
        target_attrs: options.build_targets.effective_llvm_target_attrs(),
        build_mode: options.build_modes.default_mode.clone(),
        package_build_modes: options.build_modes.package_modes.clone(),
        entry_fn: Some(entry.to_string()),
        copy_protocol,
        drop_protocol,
        ..FcuBuildOptions::default()
    };
    build_path_fcu(effective_entry, &sysroot, &cache_dir, &out_path, fcu_opts)?;
    Ok(())
}

fn run_fcu_test(
    options: &cli::Options,
    optimization: Option<luna::host::OptimizationLevel>,
    list_only: bool,
    filter: Option<String>,
    protocols: Option<(String, String)>,
    timeout: std::time::Duration,
) -> Result<(), String> {
    let sysroot = resolve_bare_sysroot(options)?;
    let cache_dir = options.incremental.acquire_cache_dir();
    let jobs = options.incremental.effective_jobs();
    let (copy_protocol, drop_protocol) = protocols
        .map(|(c, d)| (Some(c), Some(d)))
        .unwrap_or((None, None));
    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
    let out_dir = std::env::temp_dir().join(format!(
        "luna-test-{}-{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::create_dir_all(&out_dir);
    let fcu_opts = FcuBuildOptions {
        debug: options.debug.clone(),
        opt_level: fcu_opt_level(optimization),
        lto_mode: fcu_iir::LtoMode::None,
        jobs,
        verify_modules: true,
        target_triple: options.build_targets.effective_llvm_triple(),
        target_spec: Some(options.build_targets.effective_fcu_target()),
        target_cpu: options.build_targets.target_cpu.clone(),
        target_attrs: options.build_targets.effective_llvm_target_attrs(),
        build_mode: options.build_modes.default_mode.clone(),
        package_build_modes: options.build_modes.package_modes.clone(),
        entry_fn: None,
        filter,
        list_only,
        include_dev_dependencies: true,
        copy_protocol,
        drop_protocol,
        ..Default::default()
    };
    let _materialized = if !options.overlays.is_empty() {
        Some(luna::agent::overlay::materialize_overlay_workspace(
            &options.input,
            &options.overlays,
        )?)
    } else {
        None
    };
    let effective_entry = _materialized
        .as_ref()
        .map(|m| m.effective_entry.as_path())
        .unwrap_or(options.input.as_path());
    let report = test_path_fcu_with_timeout(
        effective_entry,
        &sysroot,
        &cache_dir,
        &out_dir,
        fcu_opts,
        Some(timeout),
    );
    let _ = std::fs::remove_dir_all(&out_dir);
    let report = report?;
    let rendered = format_test_report_with_options(&report, list_only, &options.output_options);
    if !list_only && report.failed_tests > 0 {
        output::write_stdout(&rendered)?;
        luna::diagnostic_render::mark_emitted_diagnostic();
        return Err(format!("{} test(s) failed", report.failed_tests));
    }
    write_text_output(options, &rendered)?;
    Ok(())
}

fn write_optional_output(input: &Path, out: Option<&Path>, text: &str) -> Result<(), String> {
    if let Some(path) = out {
        output::write_file(input, path, text)
    } else {
        output::write_stdout(text)
    }
}

fn resolve_agent_sysroot(override_path: Option<&Path>, start: &Path) -> Result<PathBuf, String> {
    let start_dir = if start.is_dir() {
        Some(start)
    } else {
        start.parent()
    };
    resolve_sysroot(override_path, false, SysrootContext::Package, start_dir)?.ok_or_else(|| {
        "cannot locate Flurry sysroot; pass `--sysroot <dir>` or set LUNA_SYSROOT".into()
    })
}

fn default_cache_dir(override_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = override_dir {
        dir.to_path_buf()
    } else {
        luna::package_cache::IncrementalConfig::default().effective_cache_dir()
    }
}

fn parse_file_line_col_cli(target: &str) -> Result<(PathBuf, usize, usize), String> {
    let mut parts = target.rsplitn(3, ':');
    let col_str = parts
        .next()
        .ok_or_else(|| format!("invalid target '{target}'; expected <file>:<line>:<col>"))?;
    let line_str = parts
        .next()
        .ok_or_else(|| format!("invalid target '{target}'; expected <file>:<line>:<col>"))?;
    let file_str = parts
        .next()
        .ok_or_else(|| format!("invalid target '{target}'; expected <file>:<line>:<col>"))?;
    let line = line_str
        .parse::<usize>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("invalid 1-based line number '{line_str}' in '{target}'"))?;
    let col = col_str
        .parse::<usize>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("invalid 1-based column number '{col_str}' in '{target}'"))?;
    Ok((PathBuf::from(file_str), line, col))
}

fn run_query(cmd: QueryCommand) -> Result<(), String> {
    use luna::agent::query::{
        create_oneshot_analyzer, query_def, query_impls, query_refs, query_symbol, query_type,
        render_query_text,
    };
    match cmd {
        QueryCommand::Symbol {
            pattern,
            root,
            max_results,
            format,
            sysroot,
            overlays,
        } => {
            let sr = resolve_sysroot(
                sysroot.as_deref(),
                false,
                SysrootContext::Package,
                Some(&root),
            )
            .ok()
            .flatten();
            let mut analyzer = create_oneshot_analyzer(&root, sr.as_deref());
            let guard = overlays.apply_to_analyzer(&mut analyzer);
            let res = query_symbol(&mut analyzer, &root, &pattern, max_results);
            guard.restore(&mut analyzer);
            let json = res?;
            let text = if format == OutputFormat::Json || format == OutputFormat::Jsonl {
                json.to_json_string()
            } else {
                render_query_text("symbol", &json)
            };
            output::write_stdout(&text)
        }
        QueryCommand::Def {
            target,
            format,
            sysroot,
            overlays,
        } => {
            let (file, line, col) = parse_file_line_col_cli(&target)?;
            let root = file
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            let sr = resolve_sysroot(
                sysroot.as_deref(),
                false,
                SysrootContext::Package,
                Some(&root),
            )
            .ok()
            .flatten();
            let mut analyzer = create_oneshot_analyzer(&root, sr.as_deref());
            let json = query_def(&mut analyzer, &file, line, col, &overlays)?;
            let text = if format == OutputFormat::Json || format == OutputFormat::Jsonl {
                json.to_json_string()
            } else {
                render_query_text("def", &json)
            };
            output::write_stdout(&text)
        }
        QueryCommand::Refs {
            target,
            root,
            max_results,
            format,
            sysroot,
            overlays,
        } => {
            let sr = resolve_sysroot(
                sysroot.as_deref(),
                false,
                SysrootContext::Package,
                Some(&root),
            )
            .ok()
            .flatten();
            let mut analyzer = create_oneshot_analyzer(&root, sr.as_deref());
            let json = query_refs(&mut analyzer, &root, &target, max_results, &overlays)?;
            let text = if format == OutputFormat::Json || format == OutputFormat::Jsonl {
                json.to_json_string()
            } else {
                render_query_text("refs", &json)
            };
            output::write_stdout(&text)
        }
        QueryCommand::Impls {
            target,
            root,
            why_not,
            format,
            sysroot,
            cache_dir,
            overlays,
        } => {
            let sr = resolve_sysroot(
                sysroot.as_deref(),
                false,
                SysrootContext::Package,
                Some(&root),
            )
            .ok()
            .flatten();
            let cd = default_cache_dir(cache_dir.as_deref());
            let mut analyzer = create_oneshot_analyzer(&root, sr.as_deref());
            let json = query_impls(
                &mut analyzer,
                &root,
                &target,
                why_not.as_deref(),
                sr.as_deref(),
                Some(&cd),
                &overlays,
            )?;
            let text = if format == OutputFormat::Json || format == OutputFormat::Jsonl {
                json.to_json_string()
            } else {
                render_query_text("impls", &json)
            };
            output::write_stdout(&text)
        }
        QueryCommand::Type {
            target,
            format,
            sysroot,
            cache_dir,
            overlays,
        } => {
            let (file, line, col) = parse_file_line_col_cli(&target)?;
            let root = file
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            let sr = resolve_sysroot(
                sysroot.as_deref(),
                false,
                SysrootContext::Package,
                Some(&root),
            )
            .ok()
            .flatten();
            let cd = default_cache_dir(cache_dir.as_deref());
            let mut analyzer = create_oneshot_analyzer(&root, sr.as_deref());
            let json = query_type(
                &mut analyzer,
                &file,
                line,
                col,
                sr.as_deref(),
                Some(&cd),
                &overlays,
            )?;
            let text = if format == OutputFormat::Json || format == OutputFormat::Jsonl {
                json.to_json_string()
            } else {
                render_query_text("type", &json)
            };
            output::write_stdout(&text)
        }
    }
}

fn run_inspect(cmd: InspectCommand) -> Result<(), String> {
    use luna::agent::inspect::{inspect_item, inspect_verify, render_inspect_text};
    match cmd {
        InspectCommand::Item {
            qualified_path,
            input,
            format,
            sysroot,
            cache_dir,
            overlays,
        } => {
            let sr = resolve_agent_sysroot(sysroot.as_deref(), &input)?;
            let cd = default_cache_dir(cache_dir.as_deref());
            let json = inspect_item(&input, &qualified_path, &sr, &cd, &overlays)?;
            let text = if format == OutputFormat::Json || format == OutputFormat::Jsonl {
                json.to_json_string()
            } else {
                render_inspect_text("item", &json)
            };
            output::write_stdout(&text)
        }
        InspectCommand::Verify {
            qualified_path,
            input,
            format,
            sysroot,
            cache_dir,
            overlays,
        } => {
            let sr = resolve_agent_sysroot(sysroot.as_deref(), &input)?;
            let cd = default_cache_dir(cache_dir.as_deref());
            let json = inspect_verify(&input, &qualified_path, &sr, &cd, &overlays)?;
            let text = if format == OutputFormat::Json || format == OutputFormat::Jsonl {
                json.to_json_string()
            } else {
                render_inspect_text("verify", &json)
            };
            output::write_stdout(&text)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_eval(
    expr: &str,
    pkg: Option<&Path>,
    comptime: bool,
    layout: bool,
    format: OutputFormat,
    sysroot: Option<&Path>,
    cache_dir: Option<&Path>,
    overlays: &luna::agent::overlay::FileOverlays,
) -> Result<(), String> {
    let start = pkg.unwrap_or_else(|| Path::new("."));
    let sr = resolve_agent_sysroot(sysroot, start)?;
    let cd = default_cache_dir(cache_dir);
    let json =
        luna::agent::inspect::eval_expression(expr, pkg, comptime, layout, &sr, &cd, overlays)?;
    let ok = json.get_bool("ok").unwrap_or(false);
    let text = if format == OutputFormat::Json || format == OutputFormat::Jsonl {
        json.to_json_string()
    } else {
        luna::agent::inspect::render_inspect_text("eval", &json)
    };
    output::write_stdout(&text)?;
    if !ok {
        luna::diagnostic_render::mark_emitted_diagnostic();
        return Err("eval failed".into());
    }
    Ok(())
}

fn run_refactor_rename(
    target: &str,
    new_name: &str,
    dry_run: bool,
    format: OutputFormat,
    sysroot: Option<&Path>,
    overlays: &luna::agent::overlay::FileOverlays,
) -> Result<(), String> {
    let (file, line, col) = parse_file_line_col_cli(target)?;
    let root = file
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let sr = resolve_sysroot(sysroot, false, SysrootContext::Package, Some(&root))
        .ok()
        .flatten();
    let mut analyzer = luna::agent::query::create_oneshot_analyzer(&root, sr.as_deref());
    let json = luna::agent::inspect::refactor_rename(
        &mut analyzer,
        &file,
        line,
        col,
        new_name,
        dry_run,
        overlays,
    )?;
    let text = if format == OutputFormat::Json || format == OutputFormat::Jsonl {
        json.to_json_string()
    } else {
        luna::agent::inspect::render_inspect_text("rename", &json)
    };
    output::write_stdout(&text)
}

fn write_text_output(options: &cli::Options, dump: &str) -> Result<(), String> {
    if let Some(path) = &options.output {
        output::write_file(&options.input, path, dump)
    } else {
        output::write_stdout(dump)
    }
}

fn report_error(message: &str) {
    // Even an unavailable stderr must not turn a user-facing error into a panic.
    let _ = writeln!(io::stderr().lock(), "luna: error: {message}");
}

fn demangle(detailed: bool, names: Vec<String>) -> io::Result<()> {
    use std::io::BufRead;
    let mut out = io::stdout().lock();
    let mut emit = |s: &str| match fcu_iir::fl3::decode(s) {
        Ok(decoded) if detailed => writeln!(out, "{decoded:#}"),
        Ok(decoded) => writeln!(out, "{decoded}"),
        Err(kind) if detailed => writeln!(out, "{s} [{kind:?}]"),
        Err(_) => writeln!(out, "{s}"),
    };
    if names.is_empty() {
        for line in io::stdin().lock().lines() {
            emit(&line?)?;
        }
    } else {
        for name in names {
            emit(&name)?;
        }
    }
    Ok(())
}
