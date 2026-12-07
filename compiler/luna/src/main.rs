//! Source compilation, IR export and explicit bounded comptime invocation.

use luna::{cli, frontend};

mod output;

use cli::Command;
use std::io::{self, Write};
use std::process::ExitCode;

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
        Command::CheckPackages(request) | Command::Packages(request) => {
            request.options.incremental.single_shot = true;
        }
        Command::Workspace(request) => {
            request.options.incremental.single_shot = !request.workspace;
        }
        Command::Run(_)
        | Command::Fmt(_)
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
        Command::PackageStream { capacity } => {
            luna::package_stream::serve(&mut io::stdin().lock(), &mut io::stdout().lock(), capacity)
        }
        Command::Host {
            host_fma,
            host_sqrt,
            host_copysign,
            host_intrinsics,
            options,
            entry,
            fuel,
            output_kind,
            discard_result,
            inline_functions,
            optimization,
            protocols,
        } => frontend::compile_bound_for_native_host_with_catalog(
            &options,
            protocols.as_ref().map(|(copy, _)| copy.as_str()),
            protocols.as_ref().map(|(_, drop)| drop.as_str()),
            host_fma.as_deref(),
            host_sqrt.as_deref(),
            host_copysign.as_deref(),
            &host_intrinsics,
        )
        .and_then(|(artifact, bindings, prepared_catalog)| {
            let single_shot = options.incremental.single_shot;
            let frontend::Artifact::Nir(package) = artifact else {
                return Err("host pipeline requires NIR".into());
            };
            let mut toolchain = luna::host::Toolchain {
                optimization: optimization.unwrap_or_default(),
                ..Default::default()
            };
            if let Some(cpu) = &options.build_targets.target_cpu {
                toolchain.target_cpu = Some(cpu.clone());
            }
            let emit_options = luna::host::HostEmitOptions::from_toolchain_and_modes(
                &toolchain,
                &bindings.build_modes,
            )
            .with_source_locator(bindings.source_locator.clone());
            let ir = if discard_result {
                luna::host::llvm_ir_discarding_result_with_options_and_catalog(
                    &package,
                    Some(0),
                    &entry,
                    fuel,
                    (
                        bindings.copy.ok_or("host Copy binding is missing")?,
                        bindings.drop.ok_or("host Drop binding is missing")?,
                    ),
                    inline_functions,
                    &emit_options,
                    prepared_catalog,
                )?
            } else {
                let selected = if inline_functions
                    || protocols.is_some()
                    || bindings.copy.is_some()
                    || bindings.drop.is_some()
                {
                    Some((
                        bindings.copy.ok_or("host Copy binding is missing")?,
                        bindings.drop.ok_or("host Drop binding is missing")?,
                    ))
                } else {
                    None
                };
                luna::host::llvm_ir_in_package_with_options_and_catalog(
                    &package,
                    0,
                    &entry,
                    fuel,
                    selected,
                    inline_functions,
                    &emit_options,
                    prepared_catalog,
                )?
            };
            if single_shot {
                std::mem::forget((package, bindings, emit_options));
            }
            if matches!(
                output_kind,
                cli::HostOutput::Llvm | cli::HostOutput::Assembly
            ) {
                let out_ir = if output_kind == cli::HostOutput::Assembly {
                    let asm = toolchain.assembly(&ir)?;
                    if single_shot {
                        std::mem::forget(ir);
                    }
                    asm
                } else if optimization.is_some() {
                    let opt = toolchain.optimized_ir(&ir)?;
                    if single_shot {
                        std::mem::forget(ir);
                    }
                    opt
                } else {
                    ir
                };
                let write_res = if let Some(path) = &options.output {
                    output::write_file(&options.input, path, &out_ir)
                } else {
                    output::write_stdout(&out_ir)
                };
                if single_shot {
                    std::mem::forget(out_ir);
                }
                write_res
            } else {
                let kind = match output_kind {
                    cli::HostOutput::Object => luna::host::BinaryOutput::Object,
                    cli::HostOutput::Bitcode => luna::host::BinaryOutput::Bitcode,
                    _ => luna::host::BinaryOutput::Executable,
                };
                let bytes = luna::package_cli::cached_host_binary(
                    &ir,
                    &toolchain,
                    kind,
                    &options.incremental,
                )?;
                let publish = if kind == luna::host::BinaryOutput::Executable {
                    output::write_executable
                } else {
                    output::write_object
                };
                let write_res = publish(
                    &options.input,
                    options.output.as_ref().ok_or("host output missing")?,
                    &bytes,
                );
                if single_shot {
                    std::mem::forget((ir, bytes));
                }
                write_res
            }
        }),
        Command::Help => output::write_stdout(cli::HELP),
        Command::HelpTopic(text) => output::write_stdout(&text),
        Command::Clean { cache_dir } => luna::package_cache::clean_cache(cache_dir.as_deref())
            .and_then(|report| output::write_stdout(&report.to_string())),
        Command::Check(options) => frontend::check(&options),
        Command::CheckPackages(request) => request.check(),
        Command::Packages(request)
            if matches!(request.action, luna::package_cli::Action::Build { .. }) =>
        {
            let single_shot = request.options.incremental.single_shot;
            request.build().and_then(|bytes| {
                let publish = if matches!(
                    request.action,
                    luna::package_cli::Action::Build {
                        output: luna::host::BinaryOutput::Executable,
                        ..
                    }
                ) {
                    output::write_executable
                } else {
                    output::write_object
                };
                let write_res = publish(
                    &request.options.input,
                    request
                        .options
                        .output
                        .as_ref()
                        .ok_or("host output missing")?,
                    &bytes,
                );
                if single_shot {
                    std::mem::forget(bytes);
                }
                write_res
            })
        }
        Command::Packages(request) => {
            let single_shot = request.options.incremental.single_shot;
            request.run().and_then(|dump| {
                let write_res = if let Some(path) = &request.options.output {
                    output::write_file(&request.options.input, path, &dump)
                } else {
                    output::write_stdout(&dump)
                };
                if single_shot {
                    std::mem::forget(dump);
                }
                write_res
            })
        }
        Command::Invoke {
            definition_fuel,
            options,
            entry,
            fuel,
            protocols,
        } => frontend::invoke_comptime_with_definition_fuel(
            &options,
            &entry,
            fuel,
            definition_fuel,
            protocols.as_ref().map(|(copy, _)| copy.as_str()),
            protocols.as_ref().map(|(_, drop)| drop.as_str()),
        )
        .map(|value| value.to_string())
        .and_then(|value| {
            if let Some(path) = &options.output {
                output::write_file(&options.input, path, &value)
            } else {
                output::write_stdout(&value)
            }
        }),
        Command::Test {
            host_fma,
            host_sqrt,
            host_copysign,
            host_intrinsics,
            timeout,
            optimization,
            native,
            list_only,
            filter,
            options,
            inline_functions,
            protocols,
            fuel,
        } => (if native {
            frontend::compile_bound_for_native_tests_with_catalog(
                &options,
                protocols.as_ref().map(|(copy, _)| copy.as_str()),
                protocols.as_ref().map(|(_, drop)| drop.as_str()),
                host_fma.as_deref(),
                host_sqrt.as_deref(),
                host_copysign.as_deref(),
                &host_intrinsics,
            )
        } else {
            frontend::compile_bound_with_host_protocols_and_catalog(
                &options,
                protocols.as_ref().map(|(copy, _)| copy.as_str()),
                protocols.as_ref().map(|(_, drop)| drop.as_str()),
                host_fma.as_deref(),
                host_sqrt.as_deref(),
                host_copysign.as_deref(),
                &host_intrinsics,
                list_only,
            )
        })
        .and_then(|(artifact, bindings, prepared_catalog)| {
            let jobs = options.incremental.effective_jobs();
            let single_shot = options.incremental.single_shot;
            let dump = luna::package_cli::Action::Tests {
                host_fma,
                host_sqrt,
                host_copysign,
                host_intrinsics,
                timeout,
                optimization,
                native,
                list_only,
                filter,
                fuel,
                inline: inline_functions,
                protocols,
            }
            .run_with_jobs_and_catalog(
                artifact,
                &bindings,
                0,
                jobs,
                prepared_catalog,
                single_shot,
            )?;
            if single_shot {
                std::mem::forget(bindings);
            }
            Ok(dump)
        })
        .and_then(|dump| {
            let write_res = if let Some(path) = &options.output {
                output::write_file(&options.input, path, &dump)
            } else {
                output::write_stdout(&dump)
            };
            if options.incremental.single_shot {
                std::mem::forget(dump);
            }
            write_res
        }),
        Command::Interpret {
            options,
            inline_functions,
            entry,
            protocols,
            fuel,
        } => frontend::compile_bound_with_resource_protocols(
            &options,
            protocols.as_ref().map(|(copy, _)| copy.as_str()),
            protocols.as_ref().map(|(_, drop)| drop.as_str()),
        )
        .and_then(|(artifact, bindings)| {
            let single_shot = options.incremental.single_shot;
            let out = luna::package_cli::Action::Interpret {
                entry,
                fuel,
                inline: inline_functions,
                protocols,
            }
            .run_with_jobs_and_catalog(
                artifact,
                &bindings,
                0,
                options.incremental.effective_jobs(),
                None,
                single_shot,
            )?;
            if single_shot {
                std::mem::forget(bindings);
            }
            Ok(out)
        })
        .and_then(|value| {
            if let Some(path) = &options.output {
                output::write_file(&options.input, path, &value)
            } else {
                output::write_stdout(&value)
            }
        }),
        Command::Instantiate {
            options,
            entry,
            fuel,
        } => frontend::compile_for_instantiation_with_catalog(&options)
            .and_then(|(artifact, prepared_catalog)| {
                let single_shot = options.incremental.single_shot;
                let frontend::Artifact::Nir(package) = artifact else {
                    return Err("instantiation requires NIR".into());
                };
                let instantiated = luna::package_cli::instantiate_in_package_with_catalog(
                    &package,
                    0,
                    &entry,
                    fuel,
                    prepared_catalog,
                )?;
                let dump = instantiated.to_string();
                if single_shot {
                    std::mem::forget((instantiated, package));
                }
                Ok(dump)
            })
            .and_then(|dump| {
                let write_res = if let Some(path) = &options.output {
                    output::write_file(&options.input, path, &dump)
                } else {
                    output::write_stdout(&dump)
                };
                if options.incremental.single_shot {
                    std::mem::forget(dump);
                }
                write_res
            }),
        Command::AnalyzeTextRegions {
            options,
            entry,
            fuel,
            inline_functions,
        } => frontend::compile(&options)
            .and_then(|artifact| {
                let frontend::Artifact::Nir(package) = artifact else {
                    return Err("text region analysis requires NIR".into());
                };
                let single_shot = options.incremental.single_shot;
                if inline_functions {
                    luna::text_regions::analyze_inlined_in_package(package, 0, &entry, fuel)
                        .map(|summary| summary.to_string())
                } else {
                    let out = luna::text_regions::analyze_in_package(&package, 0, &entry, fuel)
                        .map(|summary| summary.to_string());
                    if single_shot {
                        std::mem::forget(package);
                    }
                    out
                }
            })
            .and_then(|dump| {
                if let Some(path) = &options.output {
                    output::write_file(&options.input, path, &dump)
                } else {
                    output::write_stdout(&dump)
                }
            }),
        Command::AnalyzeResources {
            options,
            entry,
            copy_protocol,
            drop_protocol,
            fuel,
        } => frontend::compile_bound_with_resource_protocols(
            &options,
            Some(&copy_protocol),
            drop_protocol.as_deref(),
        )
        .and_then(|(artifact, bindings)| {
            let single_shot = options.incremental.single_shot;
            let out = luna::package_cli::Action::Analyze {
                entry,
                fuel,
                copy: copy_protocol,
                drop: drop_protocol,
            }
            .run_with_jobs_and_catalog(
                artifact,
                &bindings,
                0,
                options.incremental.effective_jobs(),
                None,
                single_shot,
            )?;
            if single_shot {
                std::mem::forget(bindings);
            }
            Ok(out)
        })
        .and_then(|dump| {
            if let Some(path) = &options.output {
                output::write_file(&options.input, path, &dump)
            } else {
                output::write_stdout(&dump)
            }
        }),
        Command::Compile(options) => frontend::compile(&options)
            .map(|artifact| {
                let dump = artifact.to_string();
                if options.incremental.single_shot {
                    std::mem::forget(artifact);
                }
                dump
            })
            .and_then(|dump| {
                let write_res = if let Some(path) = &options.output {
                    output::write_file(&options.input, path, &dump)
                } else {
                    output::write_stdout(&dump)
                };
                if options.incremental.single_shot {
                    std::mem::forget(dump);
                }
                write_res
            }),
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

fn report_error(message: &str) {
    // Even an unavailable stderr must not turn a user-facing error into a panic.
    let _ = writeln!(io::stderr().lock(), "luna: error: {message}");
}
