//! Pure-FCU Flurry CLI entrypoint (`check`, `build`, `test`, `run`, `dump`, `clean`, `fmt`, `lsp`, and package management).

use luna::cli::{self, Command, Emit, HostOutput};
use luna::fcu_driver::{
    FcuBuildOptions, build_path_fcu, dump_ast_or_hir, emit_artifact_path_fcu,
    fcu_default_lto_mode, fcu_opt_level, format_test_report, test_path_fcu,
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
        return anar::cli::run(sub_args);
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
        | Command::PackageStream { .. }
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
        Command::Fmt(_) | Command::Lsp(_) | Command::Run(_) => unreachable!(),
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
            ..
        } => run_fcu_test(&options, optimization, list_only, filter, protocols),
        Command::Compile(options) => match options.emit {
            Emit::Ast => dump_ast_or_hir(&options.input, true)
                .and_then(|dump| write_text_output(&options, &dump)),
            Emit::Hir => dump_ast_or_hir(&options.input, false)
                .and_then(|dump| write_text_output(&options, &dump)),
            other => Err(format!(
                "`--emit {other:?}` was retired with the legacy NIR pipeline; use `--emit ast`, `--emit hir`, `--emit llvm`, or `--emit asm`"
            )),
        },
        Command::PackageStream { .. } => Err(
            "`--packages-stream-v1` was retired in the pure-FCU architecture; use `luna check|build|test|run` directly"
                .into(),
        ),
        Command::Invoke { options, entry, .. } => resolve_bare_sysroot(&options)
            .and_then(|sysroot| {
                let cache_dir = options.incremental.effective_cache_dir();
                let jobs = options.incremental.effective_jobs();
                luna::fcu_driver::invoke_comptime_entry_fcu(
                    &options.input,
                    &sysroot,
                    &cache_dir,
                    jobs,
                    &entry,
                )
            })
            .and_then(|out| write_text_output(&options, &out)),
        Command::Interpret { .. }
        | Command::Instantiate { .. }
        | Command::AnalyzeTextRegions { .. }
        | Command::AnalyzeResources { .. } => Err(
            "legacy NIR inspection/interpreter subcommands were retired in the pure-FCU architecture; use `luna check`, `luna build`, `luna test`, or `luna run`"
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
    let cache_dir = options.incremental.effective_cache_dir();
    let jobs = options.incremental.effective_jobs();
    let target = options.build_targets.effective_fcu_target();
    let report = luna::fcu_driver::check_path_fcu_for_target(
        &options.input,
        &sysroot,
        &cache_dir,
        jobs,
        Some(&target),
    )?;
    if report.has_errors() {
        luna::fcu_driver::emit_fcu_diagnostics_to_stderr(&report.diagnostics);
        return Err(if report.diagnostics.is_empty() {
            "compilation failed".into()
        } else {
            report.diagnostics.join("")
        });
    }
    Ok(())
}

fn run_fcu_build(
    options: &cli::Options,
    entry: &str,
    output_kind: HostOutput,
    optimization: Option<luna::host::OptimizationLevel>,
    protocols: Option<(String, String)>,
) -> Result<(), String> {
    let sysroot = resolve_bare_sysroot(options)?;
    let cache_dir = options.incremental.effective_cache_dir();
    let jobs = options.incremental.effective_jobs();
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
        let bytes = emit_artifact_path_fcu(&options.input, &sysroot, &cache_dir, fcu_opts, kind)?;
        let text = String::from_utf8_lossy(&bytes);
        return write_text_output(options, &text);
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
        let bytes = emit_artifact_path_fcu(&options.input, &sysroot, &cache_dir, fcu_opts, kind)?;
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
        entry_fn: Some(entry.to_string()),
        copy_protocol,
        drop_protocol,
        ..FcuBuildOptions::default()
    };
    build_path_fcu(&options.input, &sysroot, &cache_dir, &out_path, fcu_opts)?;
    Ok(())
}

fn run_fcu_test(
    options: &cli::Options,
    optimization: Option<luna::host::OptimizationLevel>,
    list_only: bool,
    filter: Option<String>,
    protocols: Option<(String, String)>,
) -> Result<(), String> {
    let sysroot = resolve_bare_sysroot(options)?;
    let cache_dir = options.incremental.effective_cache_dir();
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
        entry_fn: None,
        filter,
        list_only,
        include_dev_dependencies: true,
        copy_protocol,
        drop_protocol,
    };
    let report = test_path_fcu(&options.input, &sysroot, &cache_dir, &out_dir, fcu_opts);
    let _ = std::fs::remove_dir_all(&out_dir);
    let report = report?;
    let rendered = format_test_report(&report, list_only);
    if !list_only && report.failed_tests > 0 {
        return Err(rendered);
    }
    write_text_output(options, &rendered)?;
    Ok(())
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
