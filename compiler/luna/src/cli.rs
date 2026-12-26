use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

mod help;
mod manifest;
mod subcommands;

pub use help::{HELP, USAGE};

/// Source preparation and execution share the same action allowance.
pub const DEFAULT_COMPTIME_FUEL: u64 = comptime_vm::VmBudgetConfig::DEFAULT_MAX_STEPS;

/// Host, test, interpretation, instantiation, and analysis actions share the
/// comptime default step budget unless overridden by `--fuel`.
pub const DEFAULT_ACTION_FUEL: u64 = DEFAULT_COMPTIME_FUEL;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Emit {
    Hir,
    Ast,
    Nir,
    Attributes,
    MergedAttributes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub debug: crate::debug_info::DebugOptions,
    pub dispatch_fuel: Option<usize>,
    pub comptime_intrinsics: Vec<(String, String)>,
    pub build_modes: crate::build_context::ModeOptions,
    pub build_targets: crate::build_context::TargetOptions,
    pub list_pattern_protocol: Option<String>,
    pub comptime_list_pattern_protocol: Option<String>,
    pub stable_list_pattern_protocol: Option<String>,
    pub list_pattern_endless_protocol: Option<String>,
    pub stable_list_pattern_endless_protocol: Option<String>,
    pub range_full_type: Option<String>,
    pub range_from_type: Option<String>,
    pub range_to_type: Option<String>,
    pub range_to_inclusive_type: Option<String>,
    pub range_type: Option<String>,
    pub range_inclusive_type: Option<String>,
    pub range_end_type: Option<String>,
    pub range_pattern_protocol: Option<String>,
    pub stable_range_pattern_protocol: Option<String>,
    pub lt_protocol: Option<String>,
    pub gt_protocol: Option<String>,
    pub comptime_lt_protocol: Option<String>,
    pub comptime_gt_protocol: Option<String>,
    pub concat_pattern_protocol: Option<String>,
    pub stable_concat_pattern_protocol: Option<String>,
    pub map_pattern_protocol: Option<String>,
    pub stable_map_pattern_protocol: Option<String>,
    pub struct_pattern_protocol: Option<String>,
    pub stable_struct_pattern_protocol: Option<String>,
    pub iterator_protocol: Option<String>,
    pub into_iterator_protocol: Option<String>,
    pub variadic_collector_protocol: Option<String>,
    pub try_variadic_collector_protocol: Option<String>,
    pub extended_variadic_collector_protocol: Option<String>,
    pub index_protocol: Option<String>,
    pub space_apply_protocol: Option<String>,
    pub comptime_index_protocol: Option<String>,
    pub ord_protocol: Option<String>,
    pub eq_protocol: Option<String>,
    pub comptime_ord_protocol: Option<String>,
    pub comptime_eq_protocol: Option<String>,
    pub literal_into_protocol: Option<String>,
    pub implies_protocol: Option<String>,
    pub comptime_implies_protocol: Option<String>,
    pub deref_protocol: Option<String>,
    pub deref_mut_protocol: Option<String>,
    pub reference_protocol: Option<String>,
    pub implicit_passing_protocol: Option<String>,
    pub call_context_type: Option<String>,
    pub call_description_type: Option<String>,
    pub source_span_type: Option<String>,
    pub arithmetic_protocols: [Option<String>; 7],
    pub compound_arithmetic_protocols: [Option<String>; 5],
    pub comptime_compound_arithmetic_protocols: [Option<String>; 5],
    pub comptime_arithmetic_protocols: [Option<String>; 7],
    pub input: PathBuf,
    pub emit: Emit,
    pub output: Option<PathBuf>,
    pub sysroot: Option<PathBuf>,
    pub splice_protocol: Option<String>,
    pub meta_list_type: Option<String>,
    pub tuple_type: Option<String>,
    pub array_type: Option<String>,
    pub maybe_uninit_storage_type: Option<String>,
    pub manually_drop_storage_type: Option<String>,
    pub incremental: crate::package_cache::IncrementalConfig,
    pub output_options: crate::agent::format::OutputOptions,
    pub overlays: crate::agent::overlay::FileOverlays,
    pub dump_item: Option<String>,
    pub dump_max_lines: Option<usize>,
    pub dump_with_deps: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryCommand {
    Symbol {
        pattern: String,
        root: PathBuf,
        max_results: Option<usize>,
        format: crate::agent::format::OutputFormat,
        sysroot: Option<PathBuf>,
        overlays: crate::agent::overlay::FileOverlays,
    },
    Def {
        target: String,
        format: crate::agent::format::OutputFormat,
        sysroot: Option<PathBuf>,
        overlays: crate::agent::overlay::FileOverlays,
    },
    Refs {
        target: String,
        root: PathBuf,
        max_results: Option<usize>,
        format: crate::agent::format::OutputFormat,
        sysroot: Option<PathBuf>,
        overlays: crate::agent::overlay::FileOverlays,
    },
    Impls {
        target: String,
        root: PathBuf,
        why_not: Option<String>,
        format: crate::agent::format::OutputFormat,
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
        overlays: crate::agent::overlay::FileOverlays,
    },
    Type {
        target: String,
        format: crate::agent::format::OutputFormat,
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
        overlays: crate::agent::overlay::FileOverlays,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectCommand {
    Item {
        qualified_path: String,
        input: PathBuf,
        format: crate::agent::format::OutputFormat,
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
        overlays: crate::agent::overlay::FileOverlays,
    },
    Verify {
        qualified_path: String,
        input: PathBuf,
        format: crate::agent::format::OutputFormat,
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
        overlays: crate::agent::overlay::FileOverlays,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOutput {
    Llvm,
    Assembly,
    Object,
    Bitcode,
    Executable,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    PackageStream {
        capacity: usize,
    },
    ServeRpc {
        workspace: Option<PathBuf>,
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
        cache_entries: usize,
        jobs: Option<usize>,
    },
    Help,
    HelpTopic(String),
    Fmt(Vec<OsString>),
    Lsp(Vec<OsString>),
    Mcp(Vec<OsString>),
    Explain {
        code: Option<String>,
        list: bool,
        stage: Option<String>,
        format: crate::agent::format::OutputFormat,
    },
    Outline {
        input: PathBuf,
        format: String,
        include_private: bool,
        max_items: Option<usize>,
        expand_macros: bool,
        overlays: crate::agent::overlay::FileOverlays,
        output: Option<PathBuf>,
    },
    Query(QueryCommand),
    Inspect(InspectCommand),
    Expand {
        input: PathBuf,
        item: Option<String>,
        line: Option<usize>,
        format: String,
        overlays: crate::agent::overlay::FileOverlays,
        output: Option<PathBuf>,
    },
    Eval {
        expr: String,
        pkg: Option<PathBuf>,
        comptime: bool,
        layout: bool,
        format: crate::agent::format::OutputFormat,
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
        overlays: crate::agent::overlay::FileOverlays,
    },
    RefactorRename {
        target: String,
        new_name: String,
        dry_run: bool,
        format: crate::agent::format::OutputFormat,
        sysroot: Option<PathBuf>,
        overlays: crate::agent::overlay::FileOverlays,
    },
    Symbolize(crate::symbolize::Query),
    Demangle {
        detailed: bool,
        names: Vec<String>,
    },
    Clean {
        cache_dir: Option<PathBuf>,
    },
    Check(Options),
    Compile(Options),
    Host {
        host_fma: Option<String>,
        host_sqrt: Option<String>,
        host_copysign: Option<String>,
        host_intrinsics: Vec<(String, String)>,
        options: Options,
        entry: String,
        fuel: u64,
        output_kind: HostOutput,
        discard_result: bool,
        inline_functions: bool,
        optimization: Option<crate::host::OptimizationLevel>,
        protocols: Option<(String, String)>,
    },
    AnalyzeTextRegions {
        options: Options,
        entry: String,
        fuel: u64,
        inline_functions: bool,
    },
    AnalyzeResources {
        options: Options,
        entry: String,
        copy_protocol: String,
        drop_protocol: Option<String>,
        fuel: u64,
    },
    Test {
        host_fma: Option<String>,
        host_sqrt: Option<String>,
        host_copysign: Option<String>,
        host_intrinsics: Vec<(String, String)>,
        timeout: std::time::Duration,
        optimization: Option<crate::host::OptimizationLevel>,
        native: bool,
        list_only: bool,
        filter: Option<String>,
        options: Options,
        inline_functions: bool,
        protocols: Option<(String, String)>,
        fuel: u64,
    },
    Interpret {
        options: Options,
        inline_functions: bool,
        entry: String,
        protocols: Option<(String, String)>,
        fuel: u64,
    },
    Instantiate {
        options: Options,
        entry: String,
        fuel: u64,
    },
    Invoke {
        definition_fuel: usize,
        protocols: Option<(String, String)>,
        options: Options,
        entry: String,
        fuel: u64,
    },
    Workspace(Box<crate::pkg::ops::WorkspaceRequest>),
    Run(Box<crate::pkg::ops::RunRequest>),
    PkgInit(crate::pkg::ops::InitOptions),
    PkgTree(crate::pkg::ops::TreeOptions),
    PkgLock(crate::pkg::ops::LockOptions),
    PkgMetadata(crate::pkg::ops::MetadataOptions),
    PkgAdd(crate::pkg::ops::AddOptions),
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    subcommands::parse(args.into_iter().collect())
}

pub(crate) fn parse_options(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let args: Vec<_> = args.into_iter().collect();
    if args
        .first()
        .is_some_and(|argument| argument == "--packages-stream-v1")
    {
        return match args.as_slice() {
            [_] => Ok(Command::PackageStream { capacity: 8 }),
            [_, option] if option == "--help" => Ok(Command::Help),
            [_, option, value] if option == "--cache-entries" => {
                let value = value
                    .to_str()
                    .ok_or("cache capacity must be an unsigned decimal integer")?;
                if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err("cache capacity must be an unsigned decimal integer".into());
                }
                Ok(Command::PackageStream {
                    capacity: value
                        .parse()
                        .map_err(|_| "cache capacity is out of range")?,
                })
            }
            _ => Err("usage: --packages-stream-v1 [--cache-entries <count>]".into()),
        };
    }

    if args
        .first()
        .is_some_and(|argument| argument == "--packages-v1")
    {
        if args.len() == 2 && args[1] == "--help" {
            return Ok(Command::Help);
        }
        return Err(
            "--packages-v1 has been retired; use `luna check|build|test|run` directly".into(),
        );
    }
    if args.len() == 1 && args[0] == "--help" {
        return Ok(Command::Help);
    }
    let mut args = args.into_iter();
    let mut input = None;
    let mut emit = None;
    let mut output = None;
    let mut sysroot = None;
    let mut build_modes = crate::build_context::ModeOptions::default();
    let mut build_targets = crate::build_context::TargetOptions::default();
    let mut splice_protocol = None;
    let mut meta_list_type = None;
    let mut list_pattern_protocol = None;
    let mut comptime_list_pattern_protocol = None;
    let mut stable_list_pattern_protocol = None;
    let mut list_pattern_endless_protocol = None;
    let mut stable_list_pattern_endless_protocol = None;
    let mut range_full_type = None;
    let mut range_from_type = None;
    let mut range_to_type = None;
    let mut range_to_inclusive_type = None;
    let mut range_type = None;
    let mut range_inclusive_type = None;
    let mut range_end_type = None;
    let mut range_pattern_protocol = None;
    let mut stable_range_pattern_protocol = None;
    let mut lt_protocol = None;
    let mut gt_protocol = None;
    let mut comptime_lt_protocol = None;
    let mut comptime_gt_protocol = None;
    let mut concat_pattern_protocol = None;
    let mut stable_concat_pattern_protocol = None;
    let mut map_pattern_protocol = None;
    let mut stable_map_pattern_protocol = None;
    let mut struct_pattern_protocol = None;
    let mut stable_struct_pattern_protocol = None;
    let mut iterator_protocol = None;
    let mut into_iterator_protocol = None;
    let mut variadic_collector_protocol = None;
    let mut try_variadic_collector_protocol = None;
    let mut extended_variadic_collector_protocol = None;
    let mut index_protocol = None;
    let mut space_apply_protocol = None;
    let mut comptime_index_protocol = None;
    let mut ord_protocol = None;
    let mut eq_protocol = None;
    let mut comptime_ord_protocol = None;
    let mut comptime_eq_protocol = None;
    let mut literal_into_protocol = None;
    let mut implies_protocol = None;
    let mut comptime_implies_protocol = None;
    let mut deref_protocol = None;
    let mut deref_mut_protocol = None;
    let mut reference_protocol = None;
    let mut implicit_passing_protocol = None;
    let mut call_context_type = None;
    let mut call_description_type = None;
    let mut source_span_type = None;
    let mut tuple_type = None;
    let mut array_type = None;
    let mut maybe_uninit_storage_type = None;
    let mut manually_drop_storage_type = None;
    let mut arithmetic_protocols: [Option<String>; 7] = Default::default();
    let mut compound_arithmetic_protocols: [Option<String>; 5] = Default::default();
    let mut comptime_compound_arithmetic_protocols: [Option<String>; 5] = Default::default();
    let mut comptime_arithmetic_protocols: [Option<String>; 7] = Default::default();
    let mut positional = false;
    let mut entry = None;
    let mut instantiate = None;
    let mut host = None;
    let mut host_fma = None;
    let mut host_sqrt = None;
    let mut host_copysign = None;
    let mut host_intrinsics = Vec::new();
    let mut comptime_intrinsics = Vec::new();
    use crate::debug_info::{DebugLevel, DebugOptions};
    let mut debug = DebugOptions::default();
    let mut debug_level = None;
    let mut debug_output = None;
    let mut optimization = None;
    let mut interpret = None;
    let mut tests = false;
    let mut native_tests = false;
    let mut list_only = false;
    let mut test_filter = None;
    let mut test_timeout = None;
    let mut inline_functions = false;
    let mut discard_result = false;
    let mut resources = None;
    let mut text_regions = None;
    let mut copy_protocol = None;
    let mut drop_protocol = None;
    let mut fuel = None;
    let mut dispatch_fuel = None;
    let mut definition_fuel = None;
    let mut cache_dir = None;
    let mut no_cache = false;
    let mut jobs = None;
    let mut output_options = crate::agent::format::OutputOptions::default();
    let mut format_set = false;
    let mut overlays = crate::agent::overlay::FileOverlays::default();
    let mut dump_item = None;
    let mut dump_max_lines = None;
    let mut dump_with_deps = false;
    while let Some(arg) = args.next() {
        if !positional {
            match arg.to_str() {
                Some("--") => {
                    positional = true;
                    continue;
                }
                Some("--help") => return Err("--help must be used alone".into()),
                Some("--format") => {
                    if format_set {
                        return Err("--format may only be specified once".into());
                    }
                    let raw = option_value(&mut args, "--format")?
                        .into_string()
                        .map_err(|_| "--format value must be UTF-8")?;
                    output_options.format = crate::agent::format::OutputFormat::parse(&raw)?;
                    format_set = true;
                    continue;
                }
                Some("--max-diagnostics") => {
                    if output_options.max_diagnostics.is_some() {
                        return Err("--max-diagnostics may only be specified once".into());
                    }
                    let raw = option_value(&mut args, "--max-diagnostics")?
                        .into_string()
                        .map_err(|_| "--max-diagnostics must be a non-negative integer")?;
                    let n = raw
                        .parse::<usize>()
                        .map_err(|_| "--max-diagnostics must be a non-negative integer")?;
                    output_options.max_diagnostics = Some(n);
                    continue;
                }
                Some("--no-ansi") => {
                    output_options.no_ansi = true;
                    continue;
                }
                Some("--quiet" | "-q") => {
                    output_options.quiet = true;
                    continue;
                }
                Some("--overlay") => {
                    let raw = option_value(&mut args, "--overlay")?
                        .into_string()
                        .map_err(|_| "--overlay value must be UTF-8")?;
                    overlays.parse_overlay_arg(&raw)?;
                    continue;
                }
                Some("--overlay-json") => {
                    let raw = option_value_allow_dash(&mut args, "--overlay-json")?
                        .into_string()
                        .map_err(|_| "--overlay-json value must be UTF-8")?;
                    overlays.parse_overlay_json_arg(&raw)?;
                    continue;
                }
                Some("--item") => {
                    if dump_item.is_some() {
                        return Err("--item may only be specified once".into());
                    }
                    dump_item = Some(
                        option_value(&mut args, "--item")?
                            .into_string()
                            .map_err(|_| "--item value must be UTF-8")?,
                    );
                    continue;
                }
                Some("--max-lines") => {
                    if dump_max_lines.is_some() {
                        return Err("--max-lines may only be specified once".into());
                    }
                    let raw = option_value(&mut args, "--max-lines")?
                        .into_string()
                        .map_err(|_| "--max-lines must be a positive integer")?;
                    let n = raw
                        .parse::<usize>()
                        .ok()
                        .filter(|v| *v > 0)
                        .ok_or("--max-lines must be a positive integer")?;
                    dump_max_lines = Some(n);
                    continue;
                }
                Some("--with-deps") => {
                    dump_with_deps = true;
                    continue;
                }
                Some(
                    flag @ ("--build-target"
                    | "--package-build-target"
                    | "--build-feature"
                    | "--package-build-feature"),
                ) => {
                    let owner = if flag.starts_with("--package-") {
                        let value = option_value(&mut args, flag)?
                            .into_string()
                            .map_err(|_| "build target identity must be UTF-8")?;
                        Some(crate::build_context::TargetOptions::package_identity(
                            &value,
                        )?)
                    } else {
                        None
                    };
                    let first = option_value(&mut args, flag)?
                        .into_string()
                        .map_err(|_| "build target input must be UTF-8")?;
                    if flag.ends_with("-feature") {
                        build_targets.add_feature(owner, &first)?;
                    } else {
                        let os = option_value(&mut args, flag)?
                            .into_string()
                            .map_err(|_| "build target OS must be UTF-8")?;
                        let bits = option_value(&mut args, flag)?
                            .into_string()
                            .map_err(|_| "build target width must be UTF-8")?;
                        build_targets.set_target(owner, first, os, &bits)?;
                    }
                    continue;
                }
                Some("--target") => {
                    let value = option_value(&mut args, "--target")?
                        .into_string()
                        .map_err(|_| "target triple must be UTF-8")?;
                    build_targets.set_target_triple(value)?;
                    continue;
                }
                Some(flag) if flag.starts_with("--target=") => {
                    let value = flag.trim_start_matches("--target=").to_owned();
                    build_targets.set_target_triple(value)?;
                    continue;
                }
                Some("--target-cpu") => {
                    let value = option_value(&mut args, "--target-cpu")?
                        .into_string()
                        .map_err(|_| "target CPU must be UTF-8")?;
                    build_targets.set_target_cpu(value)?;
                    continue;
                }
                Some(flag) if flag.starts_with("--target-cpu=") => {
                    let value = flag.trim_start_matches("--target-cpu=").to_owned();
                    build_targets.set_target_cpu(value)?;
                    continue;
                }
                Some("--build-mode") => {
                    let value = option_value(&mut args, "--build-mode")?
                        .into_string()
                        .map_err(|_| "build mode must be UTF-8")?;
                    build_modes.set_primary(value)?;
                    continue;
                }
                Some("--package-build-mode") => {
                    let value = option_value(&mut args, "--package-build-mode")?
                        .into_string()
                        .map_err(|_| "package build mode must be UTF-8")?;
                    build_modes.add_package(&value)?;
                    continue;
                }
                Some(
                    flag @ ("--build" | "--emit-llvm" | "--emit-object" | "--emit-asm"
                    | "--emit-bitcode"),
                ) => {
                    if host.is_some() {
                        return Err("only one host action is allowed".into());
                    }
                    let name = option_value(&mut args, flag)?
                        .into_string()
                        .map_err(|_| "entry must be UTF-8")?;
                    host = Some((
                        name,
                        match flag {
                            "--emit-llvm" => HostOutput::Llvm,
                            "--emit-asm" => HostOutput::Assembly,
                            "--emit-object" => HostOutput::Object,
                            "--emit-bitcode" => HostOutput::Bitcode,
                            _ => HostOutput::Executable,
                        },
                    ));
                    continue;
                }
                Some("--host-fma") => {
                    if host_fma.is_some() {
                        return Err("--host-fma may only be specified once".into());
                    }
                    host_fma = Some(
                        option_value(&mut args, "--host-fma")?
                            .into_string()
                            .map_err(|_| "host FMA selector must be UTF-8")?,
                    );
                    continue;
                }
                Some("--host-sqrt") => {
                    if host_sqrt.is_some() {
                        return Err("--host-sqrt may only be specified once".into());
                    }
                    host_sqrt = Some(
                        option_value(&mut args, "--host-sqrt")?
                            .into_string()
                            .map_err(|_| "host sqrt selector must be UTF-8")?,
                    );
                    continue;
                }
                Some("--host-copysign") => {
                    if host_copysign.is_some() {
                        return Err("--host-copysign may only be specified once".into());
                    }
                    host_copysign = Some(
                        option_value(&mut args, "--host-copysign")?
                            .into_string()
                            .map_err(|_| "host copysign selector must be UTF-8")?,
                    );
                    continue;
                }
                Some(flag @ ("--host-intrinsic" | "--comptime-intrinsic")) => {
                    let value = option_value(&mut args, flag)?
                        .into_string()
                        .map_err(|_| "host intrinsic selector must be UTF-8")?;
                    let (operation, selector) = value
                        .split_once('=')
                        .ok_or("--host-intrinsic requires operation=package.Enum.variant")?;
                    if operation.is_empty() || selector.is_empty() {
                        return Err(
                            "host intrinsic operation and selector must not be empty".into()
                        );
                    }
                    if flag == "--comptime-intrinsic" {
                        comptime_intrinsics.push((operation.to_owned(), selector.to_owned()));
                    } else {
                        host_intrinsics.push((operation.to_owned(), selector.to_owned()));
                    }
                    continue;
                }
                Some(flag @ ("-g" | "-g0" | "--debug-info")) => {
                    if debug_level.is_some() {
                        return Err("debug level may only be specified once".into());
                    }
                    debug_level = Some(match flag {
                        "-g" => DebugLevel::Full,
                        "-g0" => DebugLevel::None,
                        _ => match option_value(&mut args, flag)?.to_str() {
                            Some("none") => DebugLevel::None,
                            Some("lines") => DebugLevel::Lines,
                            Some("full") => DebugLevel::Full,
                            _ => return Err("--debug-info requires none, lines or full".into()),
                        },
                    });
                    continue;
                }
                Some("--debug-output") => {
                    if debug_output.is_some() {
                        return Err("--debug-output may only be specified once".into());
                    }
                    debug_output =
                        Some(match option_value(&mut args, "--debug-output")?.to_str() {
                            Some("embedded") => false,
                            Some("separate") => true,
                            _ => return Err("--debug-output requires embedded or separate".into()),
                        });
                    continue;
                }
                Some("--remap-path-prefix") => {
                    debug.remap(
                        option_value(&mut args, "--remap-path-prefix")?
                            .to_str()
                            .ok_or("debug path mapping must be UTF-8")?,
                    )?;
                    continue;
                }
                Some("--opt-level") => {
                    if optimization.is_some() {
                        return Err("--opt-level may only be specified once".into());
                    }
                    use crate::host::OptimizationLevel::*;
                    optimization = Some(match option_value(&mut args, "--opt-level")?.to_str() {
                        Some("0") => O0,
                        Some("1") => O1,
                        Some("2") => O2,
                        Some("3") => O3,
                        _ => return Err("--opt-level requires 0, 1, 2 or 3".into()),
                    });
                    continue;
                }
                Some("--emit") => {
                    if emit.is_some() {
                        return Err("--emit may only be specified once".into());
                    }
                    let value = option_value(&mut args, "--emit")?;
                    emit = Some(match value.to_str() {
                        Some("hir") => Emit::Hir,
                        Some("ast") => Emit::Ast,
                        Some("nir") => Emit::Nir,
                        Some("attributes") => Emit::Attributes,
                        Some("merged-attributes") => Emit::MergedAttributes,
                        _ => {
                            return Err(format!(
                                "invalid --emit value '{}': expected hir, ast, nir, attributes or merged-attributes",
                                value.to_string_lossy()
                            ));
                        }
                    });
                    continue;
                }
                Some("--analyze-text-regions") => {
                    if text_regions.is_some() {
                        return Err("--analyze-text-regions may only be specified once".into());
                    }
                    text_regions = Some(
                        option_value(&mut args, "--analyze-text-regions")?
                            .into_string()
                            .map_err(|_| "text region entry must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--analyze-resources") => {
                    if resources.is_some() {
                        return Err("--analyze-resources may only be specified once".into());
                    }
                    resources = Some(
                        option_value(&mut args, "--analyze-resources")?
                            .into_string()
                            .map_err(|_| "resource entry name must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--drop-protocol") => {
                    if drop_protocol.is_some() {
                        return Err("--drop-protocol may only be specified once".into());
                    }
                    drop_protocol = Some(
                        option_value(&mut args, "--drop-protocol")?
                            .into_string()
                            .map_err(|_| "Drop protocol name must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--copy-protocol") => {
                    if copy_protocol.is_some() {
                        return Err("--copy-protocol may only be specified once".into());
                    }
                    copy_protocol = Some(
                        option_value(&mut args, "--copy-protocol")?
                            .into_string()
                            .map_err(|_| "Copy protocol name must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--discard-result") => {
                    if std::mem::replace(&mut discard_result, true) {
                        return Err("--discard-result may only be specified once".into());
                    }
                    continue;
                }
                Some("--inline-functions") => {
                    if inline_functions {
                        return Err("--inline-functions may only be specified once".into());
                    }
                    inline_functions = true;
                    continue;
                }
                Some("--interpret") => {
                    if interpret.is_some() {
                        return Err("--interpret may only be specified once".into());
                    }
                    interpret = Some(
                        option_value(&mut args, "--interpret")?
                            .into_string()
                            .map_err(|_| "entry name must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--test-filter") => {
                    if test_filter.is_some() {
                        return Err("--test-filter may only be specified once".into());
                    }
                    test_filter = Some(
                        args.next()
                            .filter(|value| !is_option(value))
                            .ok_or("--test-filter requires a value")?
                            .into_string()
                            .map_err(|_| "test filter must be UTF-8")?,
                    );
                    continue;
                }
                Some("--test-timeout-ms") => {
                    if test_timeout.is_some() {
                        return Err("--test-timeout-ms supplied more than once".into());
                    }
                    let value = option_value(&mut args, "--test-timeout-ms")?;
                    let text = value
                        .to_str()
                        .ok_or("--test-timeout-ms must be a positive integer")?;
                    let milliseconds =
                        if !text.is_empty() && text.bytes().all(|c| c.is_ascii_digit()) {
                            text.parse::<u64>().ok().filter(|value| *value > 0)
                        } else {
                            None
                        }
                        .ok_or("--test-timeout-ms must be a positive integer in milliseconds")?;
                    test_timeout = Some(std::time::Duration::from_millis(milliseconds));
                    continue;
                }
                Some("--test" | "--test-native" | "--list-tests") => {
                    if interpret.is_some() {
                        return Err(
                            "--test/--list-tests conflicts with --interpret or another test action"
                                .into(),
                        );
                    }
                    list_only = arg == "--list-tests";
                    native_tests = arg == "--test-native";
                    tests = true;
                    interpret = Some("$tests".to_owned());
                    continue;
                }
                Some("--instantiate") => {
                    if instantiate.is_some() {
                        return Err("--instantiate may only be specified once".into());
                    }
                    instantiate = Some(
                        option_value(&mut args, "--instantiate")?
                            .into_string()
                            .map_err(|_| "instance name must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--invoke-comptime") => {
                    if entry.is_some() {
                        return Err("--invoke-comptime may only be specified once".into());
                    }
                    entry = Some(
                        option_value(&mut args, "--invoke-comptime")?
                            .into_string()
                            .map_err(|_| "invocation name must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--definition-fuel") => {
                    if definition_fuel.is_some() {
                        return Err("--definition-fuel may only be specified once".into());
                    }
                    definition_fuel = Some(
                        option_value(&mut args, "--definition-fuel")?
                            .to_str()
                            .and_then(|value| value.parse::<usize>().ok())
                            .filter(|steps| *steps > 0)
                            .ok_or("--definition-fuel requires a positive integer")?,
                    );
                    continue;
                }
                Some("--dispatch-fuel") => {
                    if dispatch_fuel.is_some() {
                        return Err("--dispatch-fuel may only be specified once".into());
                    }
                    dispatch_fuel = Some(
                        option_value(&mut args, "--dispatch-fuel")?
                            .to_str()
                            .and_then(|value| value.parse::<usize>().ok())
                            .filter(|steps| *steps > 0)
                            .ok_or("--dispatch-fuel requires a positive integer")?,
                    );
                    continue;
                }
                Some("--fuel") => {
                    if fuel.is_some() {
                        return Err("--fuel may only be specified once".into());
                    }
                    let value = option_value(&mut args, "--fuel")?;
                    let steps = value
                        .to_str()
                        .and_then(|value| value.parse::<u64>().ok())
                        .filter(|steps| *steps > 0)
                        .ok_or("--fuel requires a positive integer")?;
                    fuel = Some(steps);
                    continue;
                }
                Some("--output") => {
                    if output.is_some() {
                        return Err("--output may only be specified once".into());
                    }
                    output = Some(PathBuf::from(option_value(&mut args, "--output")?));
                    continue;
                }
                Some("--list-pattern-protocol") => {
                    if list_pattern_protocol.is_some() {
                        return Err("--list-pattern-protocol may only be specified once".into());
                    }
                    list_pattern_protocol = Some(
                        option_value(&mut args, "--list-pattern-protocol")?
                            .into_string()
                            .map_err(|_| "ListPatternView protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--comptime-list-pattern-protocol") => {
                    if comptime_list_pattern_protocol.is_some() {
                        return Err(
                            "--comptime-list-pattern-protocol may only be specified once".into(),
                        );
                    }
                    comptime_list_pattern_protocol = Some(
                        option_value(&mut args, "--comptime-list-pattern-protocol")?
                            .into_string()
                            .map_err(
                                |_| "ComptimeListPatternView protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--stable-list-pattern-protocol") => {
                    if stable_list_pattern_protocol.is_some() {
                        return Err(
                            "--stable-list-pattern-protocol may only be specified once".into()
                        );
                    }
                    stable_list_pattern_protocol = Some(
                        option_value(&mut args, "--stable-list-pattern-protocol")?
                            .into_string()
                            .map_err(
                                |_| "StableListPatternView protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--list-pattern-endless-protocol") => {
                    if list_pattern_endless_protocol.is_some() {
                        return Err(
                            "--list-pattern-endless-protocol may only be specified once".into()
                        );
                    }
                    list_pattern_endless_protocol = Some(
                        option_value(&mut args, "--list-pattern-endless-protocol")?
                            .into_string()
                            .map_err(
                                |_| "ListPatternViewEndless protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--stable-list-pattern-endless-protocol") => {
                    if stable_list_pattern_endless_protocol.is_some() {
                        return Err(
                            "--stable-list-pattern-endless-protocol may only be specified once"
                                .into(),
                        );
                    }
                    stable_list_pattern_endless_protocol = Some(
                        option_value(&mut args, "--stable-list-pattern-endless-protocol")?
                            .into_string()
                            .map_err(|_| {
                                "StableListPatternViewEndless protocol selector must be valid UTF-8"
                            })?,
                    );
                    continue;
                }
                Some(
                    option @ ("--range-full-type"
                    | "--range-from-type"
                    | "--range-to-type"
                    | "--range-to-inclusive-type"
                    | "--range-type"
                    | "--range-inclusive-type"
                    | "--range-end-type"),
                ) => {
                    let target = match option {
                        "--range-full-type" => &mut range_full_type,
                        "--range-from-type" => &mut range_from_type,
                        "--range-to-type" => &mut range_to_type,
                        "--range-to-inclusive-type" => &mut range_to_inclusive_type,
                        "--range-type" => &mut range_type,
                        "--range-inclusive-type" => &mut range_inclusive_type,
                        _ => &mut range_end_type,
                    };
                    if target.is_some() {
                        return Err(format!("{option} may only be specified once"));
                    }
                    *target = Some(
                        option_value(&mut args, option)?
                            .into_string()
                            .map_err(|_| "Range type selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--range-pattern-protocol") => {
                    if range_pattern_protocol.is_some() {
                        return Err("--range-pattern-protocol may only be specified once".into());
                    }
                    range_pattern_protocol = Some(
                        option_value(&mut args, "--range-pattern-protocol")?
                            .into_string()
                            .map_err(
                                |_| "RangePatternView protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--stable-range-pattern-protocol") => {
                    if stable_range_pattern_protocol.is_some() {
                        return Err(
                            "--stable-range-pattern-protocol may only be specified once".into()
                        );
                    }
                    stable_range_pattern_protocol = Some(
                        option_value(&mut args, "--stable-range-pattern-protocol")?
                            .into_string()
                            .map_err(
                                |_| "StableRangePatternView protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--map-pattern-protocol") => {
                    if map_pattern_protocol.is_some() {
                        return Err("--map-pattern-protocol may only be specified once".into());
                    }
                    map_pattern_protocol = Some(
                        option_value(&mut args, "--map-pattern-protocol")?
                            .into_string()
                            .map_err(|_| "MapPatternView protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--stable-map-pattern-protocol") => {
                    if stable_map_pattern_protocol.is_some() {
                        return Err(
                            "--stable-map-pattern-protocol may only be specified once".into()
                        );
                    }
                    stable_map_pattern_protocol = Some(
                        option_value(&mut args, "--stable-map-pattern-protocol")?
                            .into_string()
                            .map_err(
                                |_| "StableMapPatternView protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--concat-pattern-protocol") => {
                    if concat_pattern_protocol.is_some() {
                        return Err("--concat-pattern-protocol may only be specified once".into());
                    }
                    concat_pattern_protocol = Some(
                        option_value(&mut args, "--concat-pattern-protocol")?
                            .into_string()
                            .map_err(
                                |_| "ConcatPatternView protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--struct-pattern-protocol") => {
                    if struct_pattern_protocol.is_some() {
                        return Err("--struct-pattern-protocol may only be specified once".into());
                    }
                    struct_pattern_protocol = Some(
                        option_value(&mut args, "--struct-pattern-protocol")?
                            .into_string()
                            .map_err(
                                |_| "StructPatternView protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--stable-concat-pattern-protocol") => {
                    if stable_concat_pattern_protocol.is_some() {
                        return Err(
                            "--stable-concat-pattern-protocol may only be specified once".into(),
                        );
                    }
                    stable_concat_pattern_protocol = Some(
                        option_value(&mut args, "--stable-concat-pattern-protocol")?
                            .into_string()
                            .map_err(
                                |_| "StableConcatPatternView protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--stable-struct-pattern-protocol") => {
                    if stable_struct_pattern_protocol.is_some() {
                        return Err(
                            "--stable-struct-pattern-protocol may only be specified once".into(),
                        );
                    }
                    stable_struct_pattern_protocol = Some(
                        option_value(&mut args, "--stable-struct-pattern-protocol")?
                            .into_string()
                            .map_err(
                                |_| "StableStructPatternView protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--iterator-protocol") => {
                    if iterator_protocol.is_some() {
                        return Err("--iterator-protocol may only be specified once".into());
                    }
                    iterator_protocol = Some(
                        option_value(&mut args, "--iterator-protocol")?
                            .into_string()
                            .map_err(|_| "Iterator protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--into-iterator-protocol") => {
                    if into_iterator_protocol.is_some() {
                        return Err("--into-iterator-protocol may only be specified once".into());
                    }
                    into_iterator_protocol = Some(
                        option_value(&mut args, "--into-iterator-protocol")?
                            .into_string()
                            .map_err(|_| "Iterator protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--variadic-collector-protocol") => {
                    if variadic_collector_protocol.is_some() {
                        return Err(
                            "--variadic-collector-protocol may only be specified once".into()
                        );
                    }
                    variadic_collector_protocol = Some(
                        option_value(&mut args, "--variadic-collector-protocol")?
                            .into_string()
                            .map_err(
                                |_| "VariadicCollector protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--try-variadic-collector-protocol") => {
                    if try_variadic_collector_protocol.is_some() {
                        return Err(
                            "--try-variadic-collector-protocol may only be specified once".into(),
                        );
                    }
                    try_variadic_collector_protocol = Some(
                        option_value(&mut args, "--try-variadic-collector-protocol")?
                            .into_string()
                            .map_err(
                                |_| "TryVariadicCollector protocol selector must be valid UTF-8",
                            )?,
                    );
                    continue;
                }
                Some("--extended-variadic-collector-protocol") => {
                    if extended_variadic_collector_protocol.is_some() {
                        return Err(
                            "--extended-variadic-collector-protocol may only be specified once"
                                .into(),
                        );
                    }
                    extended_variadic_collector_protocol = Some(
                        option_value(&mut args, "--extended-variadic-collector-protocol")?
                            .into_string()
                            .map_err(|_| {
                                "ExtendedVariadicCollector protocol selector must be valid UTF-8"
                            })?,
                    );
                    continue;
                }
                Some("--index-protocol") => {
                    if index_protocol.is_some() {
                        return Err("--index-protocol may only be specified once".into());
                    }
                    index_protocol = Some(
                        option_value(&mut args, "--index-protocol")?
                            .into_string()
                            .map_err(|_| "Index protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--space-apply-protocol") => {
                    if space_apply_protocol.is_some() {
                        return Err("--space-apply-protocol may only be specified once".into());
                    }
                    space_apply_protocol = Some(
                        option_value(&mut args, "--space-apply-protocol")?
                            .into_string()
                            .map_err(|_| "SpaceApply protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--comptime-index-protocol") => {
                    if comptime_index_protocol.is_some() {
                        return Err("--comptime-index-protocol may only be specified once".into());
                    }
                    comptime_index_protocol = Some(
                        option_value(&mut args, "--comptime-index-protocol")?
                            .into_string()
                            .map_err(|_| "ComptimeIndex protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--ord-protocol") => {
                    if ord_protocol.is_some() {
                        return Err("--ord-protocol may only be specified once".into());
                    }
                    ord_protocol = Some(
                        option_value(&mut args, "--ord-protocol")?
                            .into_string()
                            .map_err(|_| "Ord protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--eq-protocol") => {
                    if eq_protocol.is_some() {
                        return Err("--eq-protocol may only be specified once".into());
                    }
                    eq_protocol = Some(
                        option_value(&mut args, "--eq-protocol")?
                            .into_string()
                            .map_err(|_| "Eq protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--comptime-ord-protocol") => {
                    if comptime_ord_protocol.is_some() {
                        return Err("--comptime-ord-protocol may only be specified once".into());
                    }
                    comptime_ord_protocol = Some(
                        option_value(&mut args, "--comptime-ord-protocol")?
                            .into_string()
                            .map_err(|_| "ComptimeOrd protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--comptime-eq-protocol") => {
                    if comptime_eq_protocol.is_some() {
                        return Err("--comptime-eq-protocol may only be specified once".into());
                    }
                    comptime_eq_protocol = Some(
                        option_value(&mut args, "--comptime-eq-protocol")?
                            .into_string()
                            .map_err(|_| "ComptimeEq protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--lt-protocol") => {
                    if lt_protocol.is_some() {
                        return Err("--lt-protocol may only be specified once".into());
                    }
                    lt_protocol = Some(
                        option_value(&mut args, "--lt-protocol")?
                            .into_string()
                            .map_err(|_| "Lt protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--gt-protocol") => {
                    if gt_protocol.is_some() {
                        return Err("--gt-protocol may only be specified once".into());
                    }
                    gt_protocol = Some(
                        option_value(&mut args, "--gt-protocol")?
                            .into_string()
                            .map_err(|_| "Gt protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--comptime-lt-protocol") => {
                    if comptime_lt_protocol.is_some() {
                        return Err("--comptime-lt-protocol may only be specified once".into());
                    }
                    comptime_lt_protocol = Some(
                        option_value(&mut args, "--comptime-lt-protocol")?
                            .into_string()
                            .map_err(|_| "ComptimeLt protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--comptime-gt-protocol") => {
                    if comptime_gt_protocol.is_some() {
                        return Err("--comptime-gt-protocol may only be specified once".into());
                    }
                    comptime_gt_protocol = Some(
                        option_value(&mut args, "--comptime-gt-protocol")?
                            .into_string()
                            .map_err(|_| "ComptimeGt protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--literal-into-protocol") => {
                    if literal_into_protocol.is_some() {
                        return Err("--literal-into-protocol may only be specified once".into());
                    }
                    literal_into_protocol = Some(
                        option_value(&mut args, "--literal-into-protocol")?
                            .into_string()
                            .map_err(|_| "LiteralInto protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--deref-protocol") => {
                    if deref_protocol.is_some() {
                        return Err("--deref-protocol may only be specified once".into());
                    }
                    deref_protocol = Some(
                        option_value(&mut args, "--deref-protocol")?
                            .into_string()
                            .map_err(|_| "Deref protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--implies-protocol") => {
                    if implies_protocol.is_some() {
                        return Err("--implies-protocol may only be specified once".into());
                    }
                    implies_protocol = Some(
                        option_value(&mut args, "--implies-protocol")?
                            .into_string()
                            .map_err(|_| "Implies protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--comptime-implies-protocol") => {
                    if comptime_implies_protocol.is_some() {
                        return Err("--comptime-implies-protocol may only be specified once".into());
                    }
                    comptime_implies_protocol = Some(
                        option_value(&mut args, "--comptime-implies-protocol")?
                            .into_string()
                            .map_err(|_| "ComptimeImplies protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--deref-mut-protocol") => {
                    if deref_mut_protocol.is_some() {
                        return Err("--deref-mut-protocol may only be specified once".into());
                    }
                    deref_mut_protocol = Some(
                        option_value(&mut args, "--deref-mut-protocol")?
                            .into_string()
                            .map_err(|_| "DerefMut protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--reference-protocol") => {
                    if reference_protocol.is_some() {
                        return Err("--reference-protocol may only be specified once".into());
                    }
                    reference_protocol = Some(
                        option_value(&mut args, "--reference-protocol")?
                            .into_string()
                            .map_err(|_| "Reference protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--implicit-passing-protocol") => {
                    if implicit_passing_protocol.is_some() {
                        return Err("--implicit-passing-protocol may only be specified once".into());
                    }
                    implicit_passing_protocol = Some(
                        option_value(&mut args, "--implicit-passing-protocol")?
                            .into_string()
                            .map_err(|_| "ImplicitPassing protocol selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--call-context-type") => {
                    if call_context_type.is_some() {
                        return Err("--call-context-type may only be specified once".into());
                    }
                    call_context_type = Some(
                        option_value(&mut args, "--call-context-type")?
                            .into_string()
                            .map_err(|_| "Context type selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--call-description-type") => {
                    if call_description_type.is_some() {
                        return Err("--call-description-type may only be specified once".into());
                    }
                    call_description_type = Some(
                        option_value(&mut args, "--call-description-type")?
                            .into_string()
                            .map_err(|_| "CallDescription type selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--source-span-type") => {
                    if source_span_type.is_some() {
                        return Err("--source-span-type may only be specified once".into());
                    }
                    source_span_type = Some(
                        option_value(&mut args, "--source-span-type")?
                            .into_string()
                            .map_err(|_| "SourceSpan type selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--splice-protocol") => {
                    if splice_protocol.is_some() {
                        return Err("--splice-protocol may only be specified once".into());
                    }
                    splice_protocol = Some(
                        option_value(&mut args, "--splice-protocol")?
                            .into_string()
                            .map_err(|_| "Splice protocol name must be valid UTF-8")?,
                    );
                    continue;
                }
                Some(
                    option @ ("--add-assign-protocol"
                    | "--sub-assign-protocol"
                    | "--mul-assign-protocol"
                    | "--div-assign-protocol"
                    | "--rem-assign-protocol"
                    | "--comptime-add-assign-protocol"
                    | "--comptime-sub-assign-protocol"
                    | "--comptime-mul-assign-protocol"
                    | "--comptime-div-assign-protocol"
                    | "--comptime-rem-assign-protocol"),
                ) => {
                    let (comptime, index) = match option {
                        "--add-assign-protocol" => (false, 0),
                        "--sub-assign-protocol" => (false, 1),
                        "--mul-assign-protocol" => (false, 2),
                        "--div-assign-protocol" => (false, 3),
                        "--rem-assign-protocol" => (false, 4),
                        "--comptime-add-assign-protocol" => (true, 0),
                        "--comptime-sub-assign-protocol" => (true, 1),
                        "--comptime-mul-assign-protocol" => (true, 2),
                        "--comptime-div-assign-protocol" => (true, 3),
                        _ => (true, 4),
                    };
                    let slot = if comptime {
                        &mut comptime_compound_arithmetic_protocols[index]
                    } else {
                        &mut compound_arithmetic_protocols[index]
                    };
                    if slot.is_some() {
                        return Err(format!("{option} may only be specified once"));
                    }
                    let value = args
                        .next()
                        .ok_or_else(|| format!("{option} requires a source trait selector"))?
                        .into_string()
                        .map_err(|_| format!("{option} requires UTF-8"))?;
                    if value.starts_with('-') || value.is_empty() {
                        return Err(format!("{option} requires a source trait selector"));
                    }
                    *slot = Some(value);
                    continue;
                }
                Some(
                    option @ ("--add-protocol" | "--sub-protocol" | "--mul-protocol"
                    | "--div-protocol" | "--rem-protocol" | "--neg-protocol"
                    | "--not-protocol"),
                ) => {
                    let index = match option {
                        "--add-protocol" => 0,
                        "--sub-protocol" => 1,
                        "--mul-protocol" => 2,
                        "--div-protocol" => 3,
                        "--rem-protocol" => 4,
                        "--neg-protocol" => 5,
                        _ => 6,
                    };
                    if arithmetic_protocols[index].is_some() {
                        return Err(format!("{option} may only be specified once"));
                    }
                    let value = args
                        .next()
                        .ok_or_else(|| format!("{option} requires a source trait selector"))?
                        .into_string()
                        .map_err(|_| format!("{option} requires UTF-8"))?;
                    if value.starts_with('-') || value.is_empty() {
                        return Err(format!("{option} requires a source trait selector"));
                    }
                    arithmetic_protocols[index] = Some(value);
                    continue;
                }
                Some(
                    option @ ("--comptime-add-protocol"
                    | "--comptime-sub-protocol"
                    | "--comptime-mul-protocol"
                    | "--comptime-div-protocol"
                    | "--comptime-rem-protocol"
                    | "--comptime-neg-protocol"
                    | "--comptime-not-protocol"),
                ) => {
                    let index = match option {
                        "--comptime-add-protocol" => 0,
                        "--comptime-sub-protocol" => 1,
                        "--comptime-mul-protocol" => 2,
                        "--comptime-div-protocol" => 3,
                        "--comptime-rem-protocol" => 4,
                        "--comptime-neg-protocol" => 5,
                        _ => 6,
                    };
                    if comptime_arithmetic_protocols[index].is_some() {
                        return Err(format!("{option} may only be specified once"));
                    }
                    let value = args
                        .next()
                        .ok_or_else(|| format!("{option} requires a source trait selector"))?
                        .into_string()
                        .map_err(|_| format!("{option} requires UTF-8"))?;
                    if value.starts_with('-') || value.is_empty() {
                        return Err(format!("{option} requires a source trait selector"));
                    }
                    comptime_arithmetic_protocols[index] = Some(value);
                    continue;
                }
                Some(
                    option @ ("--meta-list-type"
                    | "--tuple-type"
                    | "--array-type"
                    | "--maybe-uninit-storage-type"
                    | "--manually-drop-storage-type"),
                ) => {
                    let target = match option {
                        "--meta-list-type" => &mut meta_list_type,
                        "--tuple-type" => &mut tuple_type,
                        "--array-type" => &mut array_type,
                        "--maybe-uninit-storage-type" => &mut maybe_uninit_storage_type,
                        "--manually-drop-storage-type" => &mut manually_drop_storage_type,
                        _ => unreachable!(),
                    };
                    if target.is_some() {
                        return Err(format!("{option} may only be specified once"));
                    }
                    *target = Some(
                        option_value(&mut args, option)?
                            .into_string()
                            .map_err(|_| "type constructor selector must be valid UTF-8")?,
                    );
                    continue;
                }
                Some("--sysroot") => {
                    if sysroot.is_some() {
                        return Err("--sysroot may only be specified once".into());
                    }
                    sysroot = Some(PathBuf::from(option_value(&mut args, "--sysroot")?));
                    continue;
                }
                Some("--cache-dir") => {
                    if cache_dir.is_some() {
                        return Err("--cache-dir may only be specified once".into());
                    }
                    cache_dir = Some(PathBuf::from(option_value(&mut args, "--cache-dir")?));
                    continue;
                }
                Some("--no-cache") => {
                    if std::mem::replace(&mut no_cache, true) {
                        return Err("--no-cache may only be specified once".into());
                    }
                    continue;
                }
                Some(flag @ ("-j" | "--jobs")) => {
                    if jobs.is_some() {
                        return Err(format!("{flag} may only be specified once"));
                    }
                    let value = option_value(&mut args, flag)?;
                    let count = value
                        .to_str()
                        .and_then(|value| value.parse::<usize>().ok())
                        .filter(|count| *count > 0)
                        .ok_or_else(|| format!("{flag} requires a positive integer"))?;
                    jobs = Some(count);
                    continue;
                }
                _ if is_option(&arg) => {
                    return Err(format!("unknown option '{}'", arg.to_string_lossy()));
                }
                _ => {}
            }
        }
        if arg.is_empty() {
            return Err("input path must not be empty".into());
        }
        if input.replace(PathBuf::from(arg)).is_some() {
            return Err("exactly one input path is required".into());
        }
    }
    if text_regions.is_some()
        && (host.is_some()
            || tests
            || resources.is_some()
            || interpret.is_some()
            || instantiate.is_some()
            || entry.is_some()
            || emit.is_some()
            || copy_protocol.is_some()
            || drop_protocol.is_some())
    {
        return Err("--analyze-text-regions cannot be combined with other actions or resource protocol flags".into());
    }
    if test_timeout.is_some() && !native_tests {
        return Err("--test-timeout-ms requires --test-native".into());
    }
    if !host_intrinsics.is_empty() && host.is_none() && !native_tests {
        return Err(
            "--host-intrinsic requires --build, --emit-object, --emit-bitcode, --emit-asm, --emit-llvm or --test-native".into(),
        );
    }
    if host_fma.is_some() && host.is_none() && !native_tests {
        return Err(
            "--host-fma requires --build, --emit-object, --emit-bitcode, --emit-asm, --emit-llvm or --test-native"
                .into(),
        );
    }
    if host_sqrt.is_some() && host.is_none() && !native_tests {
        return Err(
            "--host-sqrt requires --build, --emit-object, --emit-bitcode, --emit-asm, --emit-llvm or --test-native"
                .into(),
        );
    }
    if host_copysign.is_some() && host.is_none() && !native_tests {
        return Err(
            "--host-copysign requires --build, --emit-object, --emit-bitcode, --emit-asm, --emit-llvm or --test-native".into(),
        );
    }
    debug.level = debug_level.unwrap_or_default();
    debug.separate = debug_output.unwrap_or(false);
    if debug_output.is_some() && !debug.enabled() {
        return Err("--debug-output requires enabled debug information".into());
    }
    if debug.separate && !matches!(&host, Some((_, HostOutput::Executable))) && !native_tests {
        return Err("--debug-output separate requires a linked executable".into());
    }
    if (debug_level.is_some() || !debug.prefixes.is_empty()) && host.is_none() && !native_tests {
        return Err("debug information requires native code generation".into());
    }
    if !debug.enabled() && !debug.prefixes.is_empty() {
        return Err("--remap-path-prefix requires enabled debug information".into());
    }
    if optimization.is_some() && host.is_none() && !native_tests {
        return Err(
            "--opt-level requires --build, --emit-object, --emit-bitcode, --emit-asm, --emit-llvm or --test-native"
                .into(),
        );
    }
    if let Some((_, output_kind)) = &host {
        if tests
            || resources.is_some()
            || interpret.is_some()
            || instantiate.is_some()
            || entry.is_some()
            || emit.is_some()
        {
            return Err("host actions cannot be combined with other actions".into());
        }
        if matches!(
            output_kind,
            HostOutput::Object | HostOutput::Bitcode | HostOutput::Executable
        ) && output.is_none()
        {
            return Err(match output_kind {
                HostOutput::Object => "--emit-object requires --output <object>",
                HostOutput::Bitcode => "--emit-bitcode requires --output <bitcode>",
                _ => "--build requires --output <executable>",
            }
            .into());
        }
    }
    // A sysroot can supply the pair after argument parsing. Execution must
    // still reject missing identities; merely naming a sysroot grants nothing.
    let resource_pair_pending =
        sysroot.is_some() || (copy_protocol.is_some() && drop_protocol.is_some());
    if discard_result && (host.is_none() || !resource_pair_pending) {
        return Err("--discard-result requires --build, --emit-object, --emit-bitcode, --emit-asm or --emit-llvm with Copy/Drop bindings from --sysroot or --copy-protocol and --drop-protocol".into());
    }
    if inline_functions
        && text_regions.is_none()
        && ((interpret.is_none() && host.is_none() && !tests) || !resource_pair_pending)
    {
        return Err(
            "--inline-functions requires --analyze-text-regions, or --interpret, --build, --emit-object, --emit-bitcode, --emit-asm, --emit-llvm or tests with Copy/Drop bindings from --sysroot or --copy-protocol and --drop-protocol"
                .into(),
        );
    }
    if list_only && inline_functions {
        return Err("--list-tests cannot be combined with --inline-functions".into());
    }
    if test_filter.is_some() && !tests {
        return Err("--test-filter requires --test, --test-native or --list-tests".into());
    }
    if resources.is_some()
        && (interpret.is_some() || instantiate.is_some() || entry.is_some() || emit.is_some())
    {
        return Err("--analyze-resources cannot be combined with --interpret, --instantiate, --invoke-comptime or --emit".into());
    }
    if interpret.is_some() || entry.is_some() || host.is_some() {
        if copy_protocol.is_some() != drop_protocol.is_some() {
            return Err(
                "resource-checked invocation requires both --copy-protocol and --drop-protocol"
                    .into(),
            );
        }
    } else {
        if drop_protocol.is_some() && resources.is_none() {
            return Err("--drop-protocol requires --analyze-resources or --interpret".into());
        }
        if resources.is_some() != copy_protocol.is_some() {
            return Err("--analyze-resources and --copy-protocol must be supplied together".into());
        }
    }
    if interpret.is_some() && (instantiate.is_some() || entry.is_some() || emit.is_some()) {
        return Err(
            "--interpret cannot be combined with --instantiate, --invoke-comptime or --emit".into(),
        );
    }
    if instantiate.is_some() && (entry.is_some() || emit.is_some()) {
        return Err("--instantiate cannot be combined with --invoke-comptime or --emit".into());
    }
    if entry.is_some() && emit.is_some() {
        return Err("--invoke-comptime cannot be combined with --emit".into());
    }
    if host.is_none()
        && text_regions.is_none()
        && resources.is_none()
        && entry.is_none()
        && instantiate.is_none()
        && interpret.is_none()
        && fuel.is_some()
    {
        return Err(
            "--fuel requires --invoke-comptime, --instantiate, --interpret or --analyze-resources or --analyze-text-regions"
                .into(),
        );
    }
    if definition_fuel.is_some() && entry.is_none() {
        return Err("--definition-fuel requires --invoke-comptime".into());
    }
    if no_cache && cache_dir.is_some() {
        return Err("--cache-dir cannot be combined with --no-cache".into());
    }
    let options = Options {
        debug,
        dispatch_fuel,
        comptime_intrinsics,
        build_modes,
        build_targets,
        input: input.ok_or_else(|| "an input path is required".to_string())?,
        emit: if host.is_some()
            || text_regions.is_some()
            || resources.is_some()
            || entry.is_some()
            || instantiate.is_some()
            || interpret.is_some()
        {
            Emit::Nir
        } else {
            emit.unwrap_or(Emit::Hir)
        },
        output,
        sysroot,
        splice_protocol,
        meta_list_type,
        tuple_type,
        array_type,
        maybe_uninit_storage_type,
        manually_drop_storage_type,
        arithmetic_protocols,
        compound_arithmetic_protocols,
        comptime_compound_arithmetic_protocols,
        comptime_arithmetic_protocols,
        list_pattern_protocol,
        comptime_list_pattern_protocol,
        stable_list_pattern_protocol,
        list_pattern_endless_protocol,
        stable_list_pattern_endless_protocol,
        range_full_type,
        range_from_type,
        range_to_type,
        range_to_inclusive_type,
        range_type,
        range_inclusive_type,
        range_end_type,
        range_pattern_protocol,
        stable_range_pattern_protocol,
        lt_protocol,
        gt_protocol,
        comptime_lt_protocol,
        comptime_gt_protocol,
        concat_pattern_protocol,
        stable_concat_pattern_protocol,
        map_pattern_protocol,
        stable_map_pattern_protocol,
        struct_pattern_protocol,
        stable_struct_pattern_protocol,
        iterator_protocol,
        into_iterator_protocol,
        variadic_collector_protocol,
        try_variadic_collector_protocol,
        extended_variadic_collector_protocol,
        index_protocol,
        space_apply_protocol,
        comptime_index_protocol,
        ord_protocol,
        eq_protocol,
        comptime_ord_protocol,
        comptime_eq_protocol,
        literal_into_protocol,
        implies_protocol,
        comptime_implies_protocol,
        deref_protocol,
        deref_mut_protocol,
        reference_protocol,
        implicit_passing_protocol,
        call_context_type,
        call_description_type,
        source_span_type,
        incremental: crate::package_cache::IncrementalConfig {
            cache_dir,
            no_cache,
            jobs,
            single_shot: false,
        },
        output_options,
        overlays,
        dump_item,
        dump_max_lines,
        dump_with_deps,
    };
    options.build_modes.validate_stage(options.emit)?;
    options.build_targets.validate_stage(options.emit)?;
    if let Some(entry) = text_regions {
        return Ok(Command::AnalyzeTextRegions {
            options,
            entry,
            fuel: fuel.unwrap_or(DEFAULT_ACTION_FUEL),
            inline_functions,
        });
    }
    if let Some((entry, output_kind)) = host {
        return Ok(Command::Host {
            host_fma,
            host_sqrt,
            host_copysign,
            host_intrinsics,
            options,
            entry,
            output_kind,
            discard_result,
            inline_functions,
            optimization,
            protocols: copy_protocol.zip(drop_protocol),
            fuel: fuel.unwrap_or(DEFAULT_ACTION_FUEL),
        });
    }
    if let Some(entry) = resources {
        return Ok(Command::AnalyzeResources {
            options,
            entry,
            copy_protocol: copy_protocol.expect("validated protocol option"),
            drop_protocol,
            fuel: fuel.unwrap_or(DEFAULT_ACTION_FUEL),
        });
    }
    if tests {
        return Ok(Command::Test {
            host_fma,
            host_sqrt,
            host_copysign,
            host_intrinsics,
            timeout: test_timeout.unwrap_or(std::time::Duration::from_secs(10)),
            optimization,
            native: native_tests,
            list_only,
            filter: test_filter,
            options,
            inline_functions,
            protocols: copy_protocol.zip(drop_protocol),
            fuel: fuel.unwrap_or(DEFAULT_ACTION_FUEL),
        });
    }
    if let Some(entry) = interpret {
        return Ok(Command::Interpret {
            options,
            inline_functions,
            entry,
            protocols: copy_protocol.zip(drop_protocol),
            fuel: fuel.unwrap_or(DEFAULT_ACTION_FUEL),
        });
    }
    if let Some(entry) = instantiate {
        return Ok(Command::Instantiate {
            options,
            entry,
            fuel: fuel.unwrap_or(DEFAULT_ACTION_FUEL),
        });
    }
    Ok(match entry {
        Some(entry) => Command::Invoke {
            definition_fuel: definition_fuel.unwrap_or(1_000_000),
            protocols: copy_protocol.zip(drop_protocol),
            options,
            entry,
            fuel: fuel.unwrap_or(DEFAULT_COMPTIME_FUEL),
        },
        None => Command::Compile(options),
    })
}

fn option_value(
    args: &mut impl Iterator<Item = OsString>,
    option: &str,
) -> Result<OsString, String> {
    args.next()
        .filter(|value| !value.is_empty() && !is_option(value))
        .ok_or_else(|| format!("{option} requires a value"))
}

fn option_value_allow_dash(
    args: &mut impl Iterator<Item = OsString>,
    option: &str,
) -> Result<OsString, String> {
    args.next()
        .filter(|value| !value.is_empty() && (value == "-" || !is_option(value)))
        .ok_or_else(|| format!("{option} requires a value"))
}

fn is_option(value: &OsStr) -> bool {
    value.to_string_lossy().starts_with('-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn comptime_list_protocol_selector_is_forwarded_and_checked() {
        let Command::Check(options) = arguments(&[
            "check",
            "input.fl",
            "--comptime-list-pattern-protocol",
            "meta.Views",
        ])
        .unwrap() else {
            panic!("expected check command")
        };
        assert_eq!(
            options.comptime_list_pattern_protocol.as_deref(),
            Some("meta.Views")
        );
        assert!(options.list_pattern_protocol.is_none());
        for args in [
            vec!["check", "input.fl", "--comptime-list-pattern-protocol"],
            vec![
                "check",
                "input.fl",
                "--comptime-list-pattern-protocol",
                "meta.One",
                "--comptime-list-pattern-protocol",
                "meta.Two",
            ],
        ] {
            assert!(arguments(&args).is_err());
        }
    }

    #[test]
    fn defaults_to_hir_and_stdout() {
        assert_eq!(
            arguments(&["source 文 件.fl"]).unwrap(),
            Command::Compile(Options {
                debug: Default::default(),
                dispatch_fuel: None,
                comptime_intrinsics: Vec::new(),
                input: "source 文 件.fl".into(),
                emit: Emit::Hir,
                output: None,
                build_modes: Default::default(),
                build_targets: Default::default(),
                sysroot: None,
                splice_protocol: None,
                meta_list_type: None,
                index_protocol: None,
                space_apply_protocol: None,
                comptime_index_protocol: None,
                ord_protocol: None,
                eq_protocol: None,
                comptime_ord_protocol: None,
                comptime_eq_protocol: None,
                list_pattern_protocol: None,
                comptime_list_pattern_protocol: None,
                stable_list_pattern_protocol: None,
                list_pattern_endless_protocol: None,
                stable_list_pattern_endless_protocol: None,
                range_full_type: None,
                range_from_type: None,
                range_to_type: None,
                range_to_inclusive_type: None,
                range_type: None,
                range_inclusive_type: None,
                range_end_type: None,
                range_pattern_protocol: None,
                stable_range_pattern_protocol: None,
                lt_protocol: None,
                gt_protocol: None,
                comptime_lt_protocol: None,
                comptime_gt_protocol: None,
                concat_pattern_protocol: None,
                stable_concat_pattern_protocol: None,
                map_pattern_protocol: None,
                stable_map_pattern_protocol: None,
                struct_pattern_protocol: None,
                stable_struct_pattern_protocol: None,
                iterator_protocol: None,
                into_iterator_protocol: None,
                variadic_collector_protocol: None,
                try_variadic_collector_protocol: None,
                extended_variadic_collector_protocol: None,
                literal_into_protocol: None,
                implies_protocol: None,
                comptime_implies_protocol: None,
                deref_protocol: None,
                deref_mut_protocol: None,
                reference_protocol: None,
                implicit_passing_protocol: None,
                call_context_type: None,
                call_description_type: None,
                source_span_type: None,
                arithmetic_protocols: Default::default(),
                compound_arithmetic_protocols: Default::default(),
                comptime_compound_arithmetic_protocols: Default::default(),
                comptime_arithmetic_protocols: Default::default(),
                tuple_type: None,
                array_type: None,
                maybe_uninit_storage_type: None,
                manually_drop_storage_type: None,
                incremental: Default::default(),
                output_options: Default::default(),
                overlays: Default::default(),
                dump_item: None,
                dump_max_lines: None,
                dump_with_deps: false,
            })
        );
    }

    #[test]
    fn accepts_explicit_options_before_or_after_input() {
        assert_eq!(
            arguments(&[
                "--emit",
                "ast",
                "source.fl",
                "--sysroot",
                "library",
                "--output",
                "out.lisp"
            ])
            .unwrap(),
            Command::Compile(Options {
                debug: Default::default(),
                dispatch_fuel: None,
                comptime_intrinsics: Vec::new(),
                input: "source.fl".into(),
                emit: Emit::Ast,
                output: Some("out.lisp".into()),
                build_modes: Default::default(),
                build_targets: Default::default(),
                sysroot: Some("library".into()),
                splice_protocol: None,
                meta_list_type: None,
                index_protocol: None,
                space_apply_protocol: None,
                comptime_index_protocol: None,
                ord_protocol: None,
                eq_protocol: None,
                comptime_ord_protocol: None,
                comptime_eq_protocol: None,
                list_pattern_protocol: None,
                comptime_list_pattern_protocol: None,
                stable_list_pattern_protocol: None,
                list_pattern_endless_protocol: None,
                stable_list_pattern_endless_protocol: None,
                range_full_type: None,
                range_from_type: None,
                range_to_type: None,
                range_to_inclusive_type: None,
                range_type: None,
                range_inclusive_type: None,
                range_end_type: None,
                range_pattern_protocol: None,
                stable_range_pattern_protocol: None,
                lt_protocol: None,
                gt_protocol: None,
                comptime_lt_protocol: None,
                comptime_gt_protocol: None,
                concat_pattern_protocol: None,
                stable_concat_pattern_protocol: None,
                map_pattern_protocol: None,
                stable_map_pattern_protocol: None,
                struct_pattern_protocol: None,
                stable_struct_pattern_protocol: None,
                iterator_protocol: None,
                into_iterator_protocol: None,
                variadic_collector_protocol: None,
                try_variadic_collector_protocol: None,
                extended_variadic_collector_protocol: None,
                literal_into_protocol: None,
                implies_protocol: None,
                comptime_implies_protocol: None,
                deref_protocol: None,
                deref_mut_protocol: None,
                reference_protocol: None,
                implicit_passing_protocol: None,
                call_context_type: None,
                call_description_type: None,
                source_span_type: None,
                arithmetic_protocols: Default::default(),
                compound_arithmetic_protocols: Default::default(),
                comptime_compound_arithmetic_protocols: Default::default(),
                comptime_arithmetic_protocols: Default::default(),
                tuple_type: None,
                array_type: None,
                maybe_uninit_storage_type: None,
                manually_drop_storage_type: None,
                incremental: Default::default(),
                output_options: Default::default(),
                overlays: Default::default(),
                dump_item: None,
                dump_max_lines: None,
                dump_with_deps: false,
            })
        );
    }

    #[test]
    fn help_is_a_standalone_command() {
        assert_eq!(arguments(&["--help"]).unwrap(), Command::Help);
        assert!(arguments(&["--help", "source.fl"]).is_err());
        assert!(arguments(&["--help", "--unknown"]).is_err());
    }

    #[test]
    fn rejects_missing_duplicate_and_unknown_arguments() {
        for args in [
            vec!["check"],
            vec![""],
            vec!["a.fl", "b.fl"],
            vec!["a.fl", "--unknown"],
            vec!["a.fl", "--emit", "llvm"],
            vec!["a.fl", "--emit", "hir", "--emit", "ast"],
            vec!["a.fl", "--output", "a", "--output", "b"],
            vec!["a.fl", "--sysroot", "a", "--sysroot", "b"],
        ] {
            assert!(arguments(&args).is_err(), "accepted invalid args: {args:?}");
        }
        for option in ["--emit", "--output", "--sysroot"] {
            assert!(arguments(&["a.fl", option]).is_err());
            assert!(arguments(&["a.fl", option, ""]).is_err());
            assert!(arguments(&["a.fl", option, "--help"]).is_err());
        }
    }

    #[test]
    fn delimiter_allows_input_names_starting_with_dash() {
        let Command::Compile(options) = arguments(&["--", "--source.fl"]).unwrap() else {
            panic!("expected check command");
        };
        assert_eq!(options.input, PathBuf::from("--source.fl"));
    }

    #[cfg(unix)]
    #[test]
    fn preserves_non_utf8_input_paths() {
        use std::os::unix::ffi::OsStringExt;
        let input = OsString::from_vec(b"source-\xff.fl".to_vec());
        let Command::Compile(options) = parse([input.clone()]).unwrap() else {
            panic!("expected check command");
        };
        assert_eq!(options.input.as_os_str(), input.as_os_str());
    }
}

#[cfg(test)]
mod invocation_tests {
    use super::*;

    #[test]
    fn invocation_selects_nir_and_validates_its_own_options() {
        let Command::Invoke {
            definition_fuel: _,
            protocols: _,
            options,
            entry,
            fuel,
        } = parse(
            [
                "--invoke-comptime",
                "BuildType",
                "input.fl",
                "--fuel",
                "123",
            ]
            .map(OsString::from),
        )
        .unwrap()
        else {
            panic!("expected invocation")
        };
        assert_eq!(options.emit, Emit::Nir);
        assert_eq!(entry, "BuildType");
        assert_eq!(fuel, 123);
        let Command::Invoke { fuel, .. } =
            parse(["comptime", "input.fl", "--entry", "BuildType"].map(OsString::from)).unwrap()
        else {
            panic!("expected invocation")
        };
        assert_eq!(fuel, DEFAULT_COMPTIME_FUEL);
        for args in [
            vec!["a.fl", "--fuel", "20"],
            vec!["a.fl", "--invoke-comptime"],
            vec!["a.fl", "--invoke-comptime", "run", "--emit", "nir"],
            vec![
                "a.fl",
                "--invoke-comptime",
                "run",
                "--invoke-comptime",
                "run",
            ],
            vec!["a.fl", "--invoke-comptime", "run", "--fuel", "0"],
            vec!["a.fl", "--invoke-comptime", "run", "--fuel", "lots"],
            vec![
                "a.fl",
                "--invoke-comptime",
                "run",
                "--fuel",
                "18446744073709551616",
            ],
            vec![
                "a.fl",
                "--invoke-comptime",
                "run",
                "--fuel",
                "1",
                "--fuel",
                "2",
            ],
        ] {
            assert!(parse(args.into_iter().map(OsString::from)).is_err());
        }
    }
}

#[cfg(test)]
mod instantiation_tests {
    use super::*;

    #[test]
    fn explicit_instantiation_selects_nir_and_has_its_own_budget() {
        let Command::Instantiate {
            options,
            entry,
            fuel,
        } = parse(["input.fl", "--instantiate", "entry", "--fuel", "37"].map(OsString::from))
            .unwrap()
        else {
            panic!("wrong command")
        };
        assert_eq!(options.emit, Emit::Nir);
        assert_eq!(entry, "entry");
        assert_eq!(fuel, 37);
        for arguments in [
            vec!["input.fl", "--instantiate", "entry", "--emit", "nir"],
            vec![
                "input.fl",
                "--instantiate",
                "entry",
                "--invoke-comptime",
                "run",
            ],
            vec![
                "input.fl",
                "--instantiate",
                "entry",
                "--instantiate",
                "other",
            ],
        ] {
            assert!(parse(arguments.into_iter().map(OsString::from)).is_err());
        }
    }

    #[test]
    fn default_action_fuel_matches_default_comptime_fuel() {
        let Command::Host { fuel, .. } =
            parse(["build", "input.fl", "-o", "out"].map(OsString::from)).unwrap()
        else {
            panic!("expected build command");
        };
        assert_eq!(fuel, DEFAULT_ACTION_FUEL);
        let Command::Host { fuel, .. } =
            parse(["build", "input.fl", "-o", "out", "--fuel", "37"].map(OsString::from)).unwrap()
        else {
            panic!("expected build command");
        };
        assert_eq!(fuel, 37);

        let Command::Test { fuel, .. } = parse(["test", "input.fl"].map(OsString::from)).unwrap()
        else {
            panic!("expected test command");
        };
        assert_eq!(fuel, DEFAULT_ACTION_FUEL);

        let Command::Interpret { fuel, .. } =
            parse(["interpret", "input.fl"].map(OsString::from)).unwrap()
        else {
            panic!("expected interpret command");
        };
        assert_eq!(fuel, DEFAULT_ACTION_FUEL);

        let Command::Instantiate { fuel, .. } =
            parse(["input.fl", "--instantiate", "main"].map(OsString::from)).unwrap()
        else {
            panic!("expected instantiate command");
        };
        assert_eq!(fuel, DEFAULT_ACTION_FUEL);

        let Command::AnalyzeResources { fuel, .. } = parse(
            [
                "analyze",
                "resources",
                "input.fl",
                "--copy-protocol",
                "Copy",
            ]
            .map(OsString::from),
        )
        .unwrap() else {
            panic!("expected analyze resources command");
        };
        assert_eq!(fuel, DEFAULT_ACTION_FUEL);

        let Command::AnalyzeTextRegions { fuel, .. } =
            parse(["analyze", "text-regions", "input.fl"].map(OsString::from)).unwrap()
        else {
            panic!("expected analyze text-regions command");
        };
        assert_eq!(fuel, DEFAULT_ACTION_FUEL);
    }

    #[test]
    fn target_and_target_cpu_support_equals_syntax_and_versioned_darwin_triples() {
        let Command::Host { options, .. } = parse(
            [
                "build",
                "input.fl",
                "-o",
                "out",
                "--target=aarch64-apple-darwin23",
                "--target-cpu=apple-m1",
            ]
            .map(OsString::from),
        )
        .unwrap() else {
            panic!("expected build host command");
        };
        assert_eq!(
            options.build_targets.effective_llvm_triple().as_deref(),
            Some("aarch64-apple-darwin")
        );
        assert_eq!(
            options.build_targets.target_cpu.as_deref(),
            Some("apple-m1")
        );
        let spec = options.build_targets.effective_fcu_target();
        assert_eq!(spec.arch, "aarch64");
        assert_eq!(spec.os, "macos");
        assert_eq!(spec.pointer_bits, 64);

        let Command::Check(options) =
            parse(["check", "input.fl", "--target=arm64-apple-macos14.0"].map(OsString::from))
                .unwrap()
        else {
            panic!("expected check command");
        };
        assert_eq!(
            options.build_targets.effective_llvm_triple().as_deref(),
            Some("aarch64-apple-darwin")
        );

        let Command::Host { options, .. } = parse(
            [
                "build",
                "input.fl",
                "-o",
                "out",
                "--target",
                "x86_64-apple-darwin",
            ]
            .map(OsString::from),
        )
        .unwrap() else {
            panic!("expected build host command for x86_64-apple-darwin");
        };
        assert_eq!(
            options.build_targets.effective_llvm_triple().as_deref(),
            Some("x86_64-apple-darwin")
        );

        let Command::Run(run_req) =
            parse(["run", "input.fl", "--target=x86_64-apple-macosx13.5"].map(OsString::from))
                .unwrap()
        else {
            panic!("expected run command");
        };
        assert_eq!(
            run_req
                .options
                .build_targets
                .effective_llvm_triple()
                .as_deref(),
            Some("x86_64-apple-darwin")
        );

        for invalid in [
            vec![
                "build",
                "input.fl",
                "-o",
                "out",
                "--target=aarch64-apple-darwinabc",
            ],
            vec!["build", "input.fl", "-o", "out", "--target="],
            vec!["build", "input.fl", "-o", "out", "--target-cpu="],
        ] {
            assert!(
                parse(invalid.iter().map(OsString::from)).is_err(),
                "expected invalid CLI args {invalid:?} to fail"
            );
        }
    }
}
