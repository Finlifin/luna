//! Public command grammar, independent of the versioned package wire format.
use super::{Command, HostOutput, OsString};
use crate::pkg::manifest::{
    ResolveOptions, TargetSelection, find_nearest_manifest, resolve_graph_for_input,
};
use crate::pkg::ops::{
    AddOptions, InitKind, InitOptions, LockOptions, MetadataFormat, MetadataOptions, RunRequest,
    TreeOptions, WorkspaceAction, WorkspaceRequest,
};
use crate::pkg::sysroot::{SysrootContext, resolve_sysroot};
use std::path::{Path, PathBuf};

use super::help::help;

fn value_with_empty(
    args: &[OsString],
    index: &mut usize,
    flag: &str,
    allow_empty: bool,
) -> Result<OsString, String> {
    *index += 1;
    let value = args
        .get(*index)
        .ok_or_else(|| format!("{flag} requires a value"))?;
    if (!allow_empty && value.is_empty()) || value.to_string_lossy().starts_with('-') {
        return Err(format!("{flag} requires a value"));
    }
    Ok(value.clone())
}

fn value(args: &[OsString], index: &mut usize, flag: &str) -> Result<OsString, String> {
    value_with_empty(args, index, flag, false)
}

fn value_allow_empty(args: &[OsString], index: &mut usize, flag: &str) -> Result<OsString, String> {
    value_with_empty(args, index, flag, true)
}

fn value_allow_dash(args: &[OsString], index: &mut usize, flag: &str) -> Result<OsString, String> {
    *index += 1;
    let v = args
        .get(*index)
        .ok_or_else(|| format!("{flag} requires a value"))?;
    if v.is_empty() || (v != "-" && v.to_string_lossy().starts_with('-')) {
        return Err(format!("{flag} requires a value"));
    }
    Ok(v.clone())
}

fn value_utf8_allow_dash(
    args: &[OsString],
    index: &mut usize,
    flag: &str,
) -> Result<String, String> {
    value_allow_dash(args, index, flag)?
        .into_string()
        .map_err(|_| format!("{flag} value must be UTF-8"))
}

fn value_utf8(args: &[OsString], index: &mut usize, flag: &str) -> Result<String, String> {
    value(args, index, flag)?
        .into_string()
        .map_err(|_| format!("{flag} value must be UTF-8"))
}

fn once(slot: &mut Option<OsString>, value: OsString, flag: &str) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err(format!("{flag} may only be specified once"));
    }
    Ok(())
}

fn once_string(slot: &mut Option<String>, value: String, flag: &str) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err(format!("{flag} may only be specified once"));
    }
    Ok(())
}

pub fn parse(args: Vec<OsString>) -> Result<Command, String> {
    let first = args.first().and_then(|s| s.to_str()).unwrap_or("");
    if args == [OsString::from("--version")] || args == [OsString::from("-V")] {
        return Ok(Command::HelpTopic(format!(
            "luna {}\n",
            env!("CARGO_PKG_VERSION")
        )));
    }
    if args.is_empty() || args == [OsString::from("--help")] || args == [OsString::from("-h")] {
        return Ok(Command::Help);
    }
    if first == "help" {
        if args.len() == 1 {
            return Ok(Command::Help);
        }
        let path = args[1..]
            .iter()
            .map(|part| part.to_str().ok_or("command must be UTF-8"))
            .collect::<Result<Vec<_>, _>>()?;
        return help(&path).map(Command::HelpTopic);
    }
    // Resolve only an exact command path here; option-bearing invocations
    // continue through normal parsing so invalid input is not silently ignored.
    if args
        .last()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        let path = args[..args.len() - 1]
            .iter()
            .map(|part| part.to_str())
            .collect::<Option<Vec<_>>>();
        if let Some(path) = path {
            if let Ok(text) = help(&path) {
                return Ok(Command::HelpTopic(text));
            }
        }
    }
    // Preserve the established source and v1 wire entrypoints. Unknown command
    // spellings are errors, not filenames silently sent to the compiler.
    if first.starts_with('-')
        || first.ends_with(".fl")
        || first.contains('/')
        || first.contains('\\')
        || args[0].to_str().is_none()
    {
        return super::parse_options(args);
    }
    if args.len() == 2 && (args[1] == "--help" || args[1] == "-h") {
        return Ok(Command::HelpTopic(help(&[first])?));
    }
    if first == "serve" {
        let Some(mode) = args.get(1).and_then(|s| s.to_str()) else {
            return Err(
                "usage: luna serve <packages-v1|rpc> [options] (try `luna help serve`)".into(),
            );
        };
        if mode == "packages-v1" {
            if args.len() == 3 && (args[2] == "--help" || args[2] == "-h") {
                return Ok(Command::HelpTopic(help(&["serve", "packages-v1"])?));
            }
            return super::parse_options(
                std::iter::once(OsString::from("--packages-stream-v1"))
                    .chain(args.into_iter().skip(2)),
            );
        }
        if mode == "rpc" {
            if args.len() == 3 && (args[2] == "--help" || args[2] == "-h") {
                return Ok(Command::HelpTopic(help(&["serve", "rpc"])?));
            }
            let mut workspace: Option<PathBuf> = None;
            let mut sysroot: Option<PathBuf> = None;
            let mut cache_dir: Option<PathBuf> = None;
            let mut cache_entries = crate::serve_rpc::DEFAULT_RPC_CACHE_ENTRIES;
            let mut jobs: Option<usize> = None;
            let mut i = 2;
            while i < args.len() {
                let flag = args[i].to_str().ok_or("expected UTF-8 serve rpc option")?;
                match flag {
                    "-h" | "--help" => return Ok(Command::HelpTopic(help(&["serve", "rpc"])?)),
                    "--workspace" => {
                        let v = value(&args, &mut i, flag)?;
                        if workspace.replace(PathBuf::from(v)).is_some() {
                            return Err(format!("{flag} may only be specified once"));
                        }
                    }
                    "--sysroot" => {
                        let v = value(&args, &mut i, flag)?;
                        if sysroot.replace(PathBuf::from(v)).is_some() {
                            return Err(format!("{flag} may only be specified once"));
                        }
                    }
                    "--cache-dir" => {
                        let v = value(&args, &mut i, flag)?;
                        if cache_dir.replace(PathBuf::from(v)).is_some() {
                            return Err(format!("{flag} may only be specified once"));
                        }
                    }
                    "--cache-entries" => {
                        let v = value_utf8(&args, &mut i, flag)?;
                        cache_entries = v
                            .parse::<usize>()
                            .map_err(|_| format!("invalid --cache-entries value `{v}`"))?;
                    }
                    "--jobs" | "-j" => {
                        let v = value_utf8(&args, &mut i, flag)?;
                        let n = v
                            .parse::<usize>()
                            .map_err(|_| format!("invalid --jobs value `{v}`"))?;
                        if n == 0 {
                            return Err("--jobs must be >= 1".into());
                        }
                        if jobs.replace(n).is_some() {
                            return Err(format!("{flag} may only be specified once"));
                        }
                    }
                    other => return Err(format!("unknown serve rpc option `{other}`")),
                }
                i += 1;
            }
            return Ok(Command::ServeRpc {
                workspace,
                sysroot,
                cache_dir,
                cache_entries,
                jobs,
            });
        }
        return Err("usage: luna serve <packages-v1|rpc> [options] (try `luna help serve`)".into());
    }
    if first == "symbolize" {
        use crate::symbolize::{Query, Selection};
        let mut object = None;
        let mut choice = None;
        let mut i = 1;
        while i < args.len() {
            let flag = args[i].to_str().ok_or("expected a symbolize option")?;
            match flag {
                "--object" => once(&mut object, value(&args, &mut i, flag)?, flag)?,
                "--address" | "--lookup" => {
                    if choice.is_some() {
                        return Err("expected exactly one --address or --lookup".into());
                    }
                    let v = value_utf8(&args, &mut i, flag)?;
                    choice = Some(if flag == "--address" {
                        let address = if let Some(hex) =
                            v.strip_prefix("0x").or_else(|| v.strip_prefix("0X"))
                        {
                            u64::from_str_radix(hex, 16)
                        } else {
                            v.parse::<u64>()
                        }
                        .map_err(|_| format!("invalid link address {v}"))?;
                        Selection::Address(address)
                    } else {
                        Selection::Lookup(v)
                    });
                }
                _ => return Err(format!("unknown symbolize option '{flag}'")),
            }
            i += 1;
        }
        return Ok(Command::Symbolize(Query {
            object: object.ok_or("symbolize requires --object")?.into(),
            choice: choice.ok_or("symbolize requires --address or --lookup")?,
        }));
    }
    if first == "demangle" {
        let mut detailed = false;
        let mut names = Vec::new();
        for arg in &args[1..] {
            match arg.to_str().ok_or("expected UTF-8 symbol")? {
                "--verbose" | "-v" => detailed = true,
                s if s.starts_with('-') => return Err(format!("unknown demangle option '{s}'")),
                s => names.push(s.to_owned()),
            }
        }
        return Ok(Command::Demangle { detailed, names });
    }
    if first == "fmt" {
        return Ok(Command::Fmt(args.into_iter().skip(1).collect()));
    }
    if first == "lsp" {
        return Ok(Command::Lsp(args.into_iter().skip(1).collect()));
    }
    if first == "mcp" {
        return Ok(Command::Mcp(args.into_iter().skip(1).collect()));
    }
    if first == "explain" {
        return parse_explain(&args);
    }
    if first == "outline" {
        return parse_outline(&args);
    }
    if first == "query" {
        return parse_query(&args);
    }
    if first == "inspect" {
        return parse_inspect(&args);
    }
    if first == "expand" {
        return parse_expand(&args);
    }
    if first == "eval" {
        return parse_eval(&args);
    }
    if first == "refactor" {
        return parse_refactor(&args);
    }
    if first == "clean" {
        let mut cache_dir = None;
        let mut index = 1;
        while index < args.len() {
            let arg = &args[index];
            match arg.to_str() {
                Some("--help" | "-h") => return Ok(Command::HelpTopic(help(&["clean"])?)),
                Some("--cache-dir") => {
                    once(
                        &mut cache_dir,
                        value(&args, &mut index, "--cache-dir")?,
                        "--cache-dir",
                    )?;
                }
                Some(flag) if flag.starts_with('-') => {
                    return Err(format!("unknown option '{flag}' for clean"));
                }
                _ => {
                    return Err("clean does not accept positional arguments".into());
                }
            }
            index += 1;
        }
        return Ok(Command::Clean {
            cache_dir: cache_dir.map(PathBuf::from),
        });
    }
    if first == "init" {
        return parse_init_or_new(&args, false);
    }
    if first == "new" {
        return parse_init_or_new(&args, true);
    }
    if first == "tree" {
        return parse_tree(&args);
    }
    if first == "lock" {
        return parse_lock(&args);
    }
    if first == "metadata" {
        return parse_metadata(&args);
    }
    if first == "add" {
        return parse_add(&args);
    }
    if first == "run" {
        return parse_run(&args);
    }

    let packages = first == "packages";
    let mut start = if packages { 2 } else { 1 };
    let command = if packages {
        args.get(1)
            .and_then(|s| s.to_str())
            .ok_or("packages requires an action")?
    } else {
        first
    };
    if command == "bindings" {
        return Err("bindings is a help topic; use luna help bindings".into());
    }
    help(&[command])?;
    if matches!(
        command,
        "packages"
            | "serve"
            | "fmt"
            | "lsp"
            | "mcp"
            | "outline"
            | "query"
            | "inspect"
            | "expand"
            | "explain"
            | "eval"
            | "refactor"
            | "clean"
            | "run"
            | "init"
            | "new"
            | "add"
            | "tree"
            | "lock"
            | "metadata"
    ) {
        return Err(format!("unsupported packages action '{command}'"));
    }
    if packages && args.len() == 3 && args[2] == "--help" {
        return Ok(Command::HelpTopic(help(&[command])?));
    }
    let analysis = if command == "analyze" {
        let topic = args
            .get(start)
            .and_then(|s| s.to_str())
            .ok_or("analyze requires resources or text-regions")?;
        if !matches!(topic, "resources" | "text-regions") {
            return Err("analyze requires resources or text-regions".into());
        }
        start += 1;
        Some(topic)
    } else {
        None
    };

    let mut forwarded = Vec::new();
    let mut flags = std::collections::BTreeSet::new();
    let (mut input, mut entry, mut emit, mut engine) = (None, None, None, None);
    let mut list = false;
    let mut timeout = false;
    let mut workspace = false;
    let mut member: Option<String> = None;
    let mut locked = false;
    let mut release = false;
    let mut no_sysroot = false;
    let mut bin_target: Option<String> = None;
    let mut example_target: Option<String> = None;

    let mut index = start;
    while index < args.len() {
        let arg = &args[index];
        let flag = arg.to_str().unwrap_or("");
        if flag.starts_with('-') {
            flags.insert(if flag == "-o" { "--output" } else { flag });
        }
        match flag {
            "--help" | "-h" => {
                let mut path = Vec::new();
                if packages {
                    path.push("packages");
                }
                path.push(command);
                if let Some(topic) = analysis {
                    path.push(topic);
                }
                return Ok(Command::HelpTopic(help(&path)?));
            }
            "--" => {
                if packages || input.is_some() || index + 2 != args.len() {
                    return Err("exactly one input path is required after --".into());
                }
                input = Some(args[index + 1].clone());
                break;
            }
            "--workspace" if !packages => {
                if std::mem::replace(&mut workspace, true) {
                    return Err("--workspace may only be specified once".into());
                }
            }
            "-p" | "--member" | "--package-name" if !packages => {
                once_string(&mut member, value_utf8(&args, &mut index, flag)?, flag)?;
            }
            "--locked" if !packages => {
                if std::mem::replace(&mut locked, true) {
                    return Err("--locked may only be specified once".into());
                }
            }
            "--release" if !packages => {
                if std::mem::replace(&mut release, true) {
                    return Err("--release may only be specified once".into());
                }
            }
            "--no-sysroot" => {
                if std::mem::replace(&mut no_sysroot, true) {
                    return Err("--no-sysroot may only be specified once".into());
                }
            }
            "--bin" if !packages => {
                if !matches!(
                    command,
                    "build" | "check" | "dump" | "interpret" | "analyze"
                ) {
                    return Err(format!("--bin is not valid for {command}"));
                }
                once_string(
                    &mut bin_target,
                    value_utf8(&args, &mut index, "--bin")?,
                    "--bin",
                )?;
            }
            "--example" if !packages => {
                if !matches!(
                    command,
                    "build" | "check" | "dump" | "interpret" | "analyze"
                ) {
                    return Err(format!("--example is not valid for {command}"));
                }
                once_string(
                    &mut example_target,
                    value_utf8(&args, &mut index, "--example")?,
                    "--example",
                )?;
            }
            "--entry" => {
                if matches!(command, "check" | "test") {
                    return Err(format!("--entry is not valid for {command}"));
                }
                once(&mut entry, value(&args, &mut index, flag)?, flag)?;
            }
            "--emit" => {
                if !matches!(command, "build" | "dump") {
                    return Err(format!("--emit is not valid for {command}"));
                }
                once(&mut emit, value(&args, &mut index, flag)?, flag)?;
            }
            "--engine" => {
                if command != "test" {
                    return Err("--engine is only valid for test".into());
                }
                once(&mut engine, value(&args, &mut index, flag)?, flag)?;
            }
            "--list" => {
                if command != "test" || list {
                    return Err("--list is only valid once for test".into());
                }
                list = true;
            }
            "--filter" | "--timeout-ms" => {
                if command != "test" {
                    return Err(format!("{flag} is only valid for test"));
                }
                timeout |= flag == "--timeout-ms";
                forwarded.push(
                    if flag == "--filter" {
                        "--test-filter"
                    } else {
                        "--test-timeout-ms"
                    }
                    .into(),
                );
                forwarded.push(if flag == "--filter" {
                    value_allow_empty(&args, &mut index, flag)?
                } else {
                    value(&args, &mut index, flag)?
                });
            }
            "-o" | "--output" => {
                if command == "check" {
                    return Err("check does not emit an output artifact".into());
                }
                forwarded.push("--output".into());
                forwarded.push(value(&args, &mut index, flag)?);
            }
            "--overlay-json" => {
                forwarded.push("--overlay-json".into());
                forwarded.push(value_allow_dash(&args, &mut index, "--overlay-json")?);
            }
            "--item" | "--max-lines" | "--with-deps" => {
                if command != "dump" {
                    return Err(format!("{flag} is only valid for dump"));
                }
                forwarded.push(arg.clone());
                if flag != "--with-deps" {
                    forwarded.push(value(&args, &mut index, flag)?);
                }
            }
            _ if flag.starts_with("--target=") || flag.starts_with("--target-cpu=") => {
                let (name, raw_val) = flag.split_once('=').unwrap();
                if raw_val.is_empty() {
                    return Err(format!("missing value for {name}"));
                }
                flags.insert(name);
                forwarded.push(OsString::from(name));
                forwarded.push(OsString::from(raw_val));
            }
            _ if flag.starts_with('-') => {
                let count = match flag {
                    "--inline-functions" | "--discard-result" | "--no-cache" | "--no-ansi"
                    | "--quiet" | "-q" | "-g" | "-g0" => 0,
                    "--with-inputs" if packages && command != "check" => 0,
                    "--package" if packages => 4,
                    "--dependency" if packages => 3,
                    "--primary"
                    | "--builtin"
                    | "--builtin-impl-package"
                    | "--package-metadata-v1"
                        if packages =>
                    {
                        1
                    }
                    "--build-target" => 3,
                    "--package-build-target" => 4,
                    "--package-build-feature" => 2,
                    _ if is_single_value_frontend_flag(flag) => 1,
                    "--definition-fuel" if command == "comptime" => 1,
                    _ => return Err(format!("unknown option '{flag}' for {command}")),
                };
                forwarded.push(arg.clone());
                for _ in 0..count {
                    forwarded.push(value(&args, &mut index, flag)?);
                }
            }
            _ => {
                if packages {
                    return Err("packages takes --package inputs, not a source path".into());
                }
                once(&mut input, arg.clone(), "input path")?;
            }
        }
        index += 1;
    }

    if no_sysroot && flags.contains("--sysroot") {
        return Err("--no-sysroot cannot be combined with --sysroot".into());
    }
    if workspace && member.is_some() {
        return Err("--workspace cannot be combined with -p / --member".into());
    }
    if bin_target.is_some() && example_target.is_some() {
        return Err("--bin cannot be combined with --example".into());
    }

    let format = emit
        .as_ref()
        .map(|s| s.to_str().ok_or("format must be UTF-8"))
        .transpose()?;
    // Validate public pipeline names before translating to internal options.
    // Diagnostics must teach the subcommand grammar, not legacy action flags.
    let host = command == "build"
        || (command == "dump" && matches!(format, Some("llvm" | "asm")))
        || (command == "test" && !list && engine.as_ref().is_none_or(|e| e == "native"));
    for flag in [
        "-g",
        "-g0",
        "--debug-info",
        "--debug-output",
        "--remap-path-prefix",
        "--opt-level",
        "--host-intrinsic",
        "--host-fma",
        "--host-sqrt",
        "--host-copysign",
    ] {
        if flags.contains(flag) && !host {
            return Err(format!(
                "{flag} requires build, test --engine native, or dump --emit llvm|asm"
            ));
        }
    }
    if flags.contains("--discard-result") && !(command == "build" || (command == "dump" && host)) {
        return Err("--discard-result requires build or dump --emit llvm|asm".into());
    }

    let explicit_build_mode = flags.contains("--build-mode");
    let explicit_opt_level = flags.contains("--opt-level");
    if release {
        if !explicit_build_mode {
            forwarded.push("--build-mode".into());
            forwarded.push("release".into());
        }
        if host && !explicit_opt_level {
            forwarded.push("--opt-level".into());
            forwarded.push("3".into());
        }
    }

    // Determine whether this invocation operates in package/umbrella mode or bare-file mode.
    let mut is_package_mode = false;
    let mut implicit_cwd_package = false;
    if !packages {
        let has_pkg_flags = workspace
            || member.is_some()
            || locked
            || bin_target.is_some()
            || example_target.is_some();
        if let Some(ref raw_input) = input {
            let p = Path::new(raw_input);
            if has_pkg_flags || is_package_or_umbrella_path(p)? {
                is_package_mode = true;
            }
        } else {
            let cwd = std::env::current_dir()
                .map_err(|e| format!("cannot determine current directory: {e}"))?;
            if find_nearest_manifest(&cwd).is_some() {
                is_package_mode = true;
                implicit_cwd_package = true;
            } else if has_pkg_flags {
                return Err(
                    "no package.fl or umbrella.fl found in current directory or ancestors".into(),
                );
            } else {
                return Err("source command requires an input path".into());
            }
        }
    }

    let build_omitted_output_for_package = command == "build"
        && !flags.contains("--output")
        && is_package_mode
        && (implicit_cwd_package
            || workspace
            || member.is_some()
            || bin_target.is_some()
            || example_target.is_some()
            || input.as_ref().is_some_and(|p| {
                let path = Path::new(p);
                path.is_dir()
                    || path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n == "package.fl" || n == "umbrella.fl")
            }));

    if command == "build" && !flags.contains("--output") && !build_omitted_output_for_package {
        return Err("build requires -o <path> or --output <path>".into());
    }

    let supplied_entry = entry.is_some();
    let entry = entry.unwrap_or_else(|| "main".into());
    let mut action: Vec<OsString> = match command {
        "check" => vec!["--emit".into(), "nir".into()],
        "build" => vec![
            match format.unwrap_or("executable") {
                "executable" => "--build",
                "object" => "--emit-object",
                "bitcode" => "--emit-bitcode",
                _ => return Err("build --emit expects executable, object or bitcode".into()),
            }
            .into(),
            entry,
        ],
        "dump" => {
            let format = format.unwrap_or("nir");
            match format {
                "iir" | "llvm" | "asm" => vec![
                    match format {
                        "iir" => "--instantiate",
                        "llvm" => "--emit-llvm",
                        _ => "--emit-asm",
                    }
                    .into(),
                    entry,
                ],
                "ast" | "hir" | "nir" | "attributes" | "merged-attributes" => {
                    if supplied_entry {
                        return Err("--entry only applies to iir, llvm or asm dumps".into());
                    }
                    vec!["--emit".into(), format.into()]
                }
                _ => return Err("unknown dump format".into()),
            }
        }
        "comptime" => {
            if !supplied_entry {
                return Err("comptime requires --entry <name>".into());
            }
            vec!["--invoke-comptime".into(), entry]
        }
        "interpret" => vec!["--interpret".into(), entry],
        "analyze" => vec![
            if analysis == Some("resources") {
                "--analyze-resources"
            } else {
                "--analyze-text-regions"
            }
            .into(),
            entry,
        ],
        "test" => {
            if list && (engine.is_some() || timeout) {
                return Err("--list cannot be combined with --engine or --timeout-ms".into());
            }
            let engine = engine
                .as_ref()
                .map(|s| s.to_str().ok_or("engine must be UTF-8"))
                .transpose()?
                .unwrap_or("native");
            let flag = match engine {
                "native" => "--test-native",
                "reference" => "--test",
                _ => return Err("test --engine expects native or reference".into()),
            };
            vec![if list { "--list-tests" } else { flag }.into()]
        }
        _ => unreachable!(),
    };
    action.extend(forwarded);

    if build_omitted_output_for_package {
        action.push("--output".into());
        action.push("__luna_pkg_default_output__".into());
    }

    let result = if packages {
        return Err(
            "`luna packages` wire mode has been retired; use `luna check|build|test|run` directly"
                .into(),
        );
    } else {
        action.push("--".into());
        action.push(input.clone().unwrap_or_else(|| OsString::from(".")));
        super::parse_options(action)?
    };

    if is_package_mode {
        let target = if let Some(bin) = bin_target {
            TargetSelection::Bin(bin)
        } else if let Some(example) = example_target {
            TargetSelection::Example(example)
        } else {
            TargetSelection::Default
        };
        let (mut options, ws_action) = match (command, result) {
            ("check", Command::Compile(options)) => (options, WorkspaceAction::Check),
            (
                "build",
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
                },
            ) => (
                options,
                WorkspaceAction::Build {
                    output_kind,
                    host_fma,
                    host_sqrt,
                    host_copysign,
                    host_intrinsics,
                    discard: discard_result,
                    entry,
                    explicit_entry: supplied_entry,
                    fuel,
                    inline: inline_functions,
                    optimization,
                    protocols,
                },
            ),
            (
                "dump",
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
                },
            ) => (
                options,
                WorkspaceAction::DumpHost {
                    assembly: output_kind == HostOutput::Assembly,
                    host_fma,
                    host_sqrt,
                    host_copysign,
                    host_intrinsics,
                    discard: discard_result,
                    entry,
                    fuel,
                    inline: inline_functions,
                    optimization,
                    protocols,
                },
            ),
            ("dump", Command::Compile(options)) => (options, WorkspaceAction::DumpIr),
            (
                "dump",
                Command::Instantiate {
                    options,
                    entry,
                    fuel,
                },
            ) => (options, WorkspaceAction::Instantiate { entry, fuel }),
            (
                "test",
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
                },
            ) => (
                options,
                WorkspaceAction::Test {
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
                },
            ),
            (
                "comptime",
                Command::Invoke {
                    definition_fuel,
                    protocols,
                    options,
                    entry,
                    fuel,
                },
            ) => (
                options,
                WorkspaceAction::Invoke {
                    definition_fuel,
                    protocols,
                    entry,
                    fuel,
                },
            ),
            (
                "interpret",
                Command::Interpret {
                    options,
                    inline_functions,
                    entry,
                    protocols,
                    fuel,
                },
            ) => (
                options,
                WorkspaceAction::Interpret {
                    entry,
                    fuel,
                    inline: inline_functions,
                    protocols,
                },
            ),
            (
                "analyze",
                Command::AnalyzeTextRegions {
                    options,
                    entry,
                    fuel,
                    inline_functions,
                },
            ) => (
                options,
                WorkspaceAction::AnalyzeTextRegions {
                    entry,
                    fuel,
                    inline: inline_functions,
                },
            ),
            (
                "analyze",
                Command::AnalyzeResources {
                    options,
                    entry,
                    copy_protocol,
                    drop_protocol,
                    fuel,
                },
            ) => (
                options,
                WorkspaceAction::AnalyzeResources {
                    entry,
                    fuel,
                    copy: copy_protocol,
                    drop: drop_protocol,
                },
            ),
            _ => unreachable!(),
        };
        if build_omitted_output_for_package {
            options.output = None;
        }
        return Ok(Command::Workspace(Box::new(WorkspaceRequest {
            path: input.map(PathBuf::from),
            workspace,
            member,
            locked,
            release,
            no_sysroot,
            target,
            options,
            action: ws_action,
            explicit_build_mode,
            explicit_opt_level,
        })));
    }

    // Bare single `.fl` source file path: keep legacy Command variants & strict
    // bare-source sysroot rule (only explicit `--sysroot` or `LUNA_SYSROOT`).
    let mut final_cmd = if command == "check" {
        match result {
            Command::Compile(options) => Command::Check(options),
            other => other,
        }
    } else {
        result
    };
    apply_bare_sysroot(&mut final_cmd, no_sysroot)?;
    Ok(final_cmd)
}

fn is_package_or_umbrella_path(path: &Path) -> Result<bool, String> {
    if path.is_dir() {
        return Ok(true);
    }
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "package.fl" || n == "umbrella.fl")
        && path.is_file()
    {
        return Ok(true);
    }
    if path.is_file() {
        return Ok(resolve_graph_for_input(path, &ResolveOptions::default())?.is_some());
    }
    Ok(false)
}

fn apply_bare_sysroot(cmd: &mut Command, no_sysroot: bool) -> Result<(), String> {
    let options = match cmd {
        Command::Check(o)
        | Command::Compile(o)
        | Command::Host { options: o, .. }
        | Command::Test { options: o, .. }
        | Command::Invoke { options: o, .. }
        | Command::Interpret { options: o, .. }
        | Command::Instantiate { options: o, .. }
        | Command::AnalyzeTextRegions { options: o, .. }
        | Command::AnalyzeResources { options: o, .. } => o,
        _ => return Ok(()),
    };
    options.sysroot = resolve_sysroot(
        options.sysroot.as_deref(),
        no_sysroot,
        SysrootContext::BareSource,
        None,
    )?;
    Ok(())
}

// ---------- New First-Class Package Management Subcommand Parsers ----------

fn parse_init_or_new(args: &[OsString], is_new: bool) -> Result<Command, String> {
    let cmd_name = if is_new { "new" } else { "init" };
    let mut kind: Option<InitKind> = None;
    let mut name: Option<String> = None;
    let mut namespace: Option<String> = None;
    let mut dir: Option<OsString> = None;

    let mut index = 1;
    while index < args.len() {
        let arg = &args[index];
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::HelpTopic(help(&[cmd_name])?)),
            Some("--lib") => {
                if kind.replace(InitKind::Lib).is_some() {
                    return Err("only one of --lib, --bin, or --umbrella may be specified".into());
                }
            }
            Some("--bin") => {
                if kind.replace(InitKind::Bin).is_some() {
                    return Err("only one of --lib, --bin, or --umbrella may be specified".into());
                }
            }
            Some("--umbrella") => {
                if kind.replace(InitKind::Umbrella).is_some() {
                    return Err("only one of --lib, --bin, or --umbrella may be specified".into());
                }
            }
            Some("--name") => {
                once_string(&mut name, value_utf8(args, &mut index, "--name")?, "--name")?;
            }
            Some("--namespace") => {
                once_string(
                    &mut namespace,
                    value_utf8(args, &mut index, "--namespace")?,
                    "--namespace",
                )?;
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option '{flag}' for {cmd_name}"));
            }
            _ => {
                once(&mut dir, arg.clone(), "directory path")?;
            }
        }
        index += 1;
    }

    let dir = match dir {
        Some(d) => PathBuf::from(d),
        None if is_new => return Err("new requires a target directory <dir>".into()),
        None => PathBuf::from("."),
    };

    Ok(Command::PkgInit(InitOptions {
        dir,
        kind: kind.unwrap_or(InitKind::Lib),
        name,
        namespace,
        create_dir: is_new,
    }))
}

fn parse_tree(args: &[OsString]) -> Result<Command, String> {
    let mut path: Option<OsString> = None;
    let mut workspace = false;
    let mut member: Option<String> = None;
    let mut depth: Option<usize> = None;
    let mut duplicates = false;

    let mut index = 1;
    while index < args.len() {
        let arg = &args[index];
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::HelpTopic(help(&["tree"])?)),
            Some("--workspace") => {
                if std::mem::replace(&mut workspace, true) {
                    return Err("--workspace may only be specified once".into());
                }
            }
            Some(flag @ ("-p" | "--member" | "--package-name")) => {
                once_string(&mut member, value_utf8(args, &mut index, flag)?, flag)?;
            }
            Some("--depth") => {
                let raw = value_utf8(args, &mut index, "--depth")?;
                let n = raw
                    .parse::<usize>()
                    .map_err(|_| "--depth requires a non-negative integer".to_owned())?;
                if depth.replace(n).is_some() {
                    return Err("--depth may only be specified once".into());
                }
            }
            Some("--duplicates") => {
                if std::mem::replace(&mut duplicates, true) {
                    return Err("--duplicates may only be specified once".into());
                }
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option '{flag}' for tree"));
            }
            _ => {
                once(&mut path, arg.clone(), "path")?;
            }
        }
        index += 1;
    }
    if workspace && member.is_some() {
        return Err("--workspace cannot be combined with -p / --member".into());
    }
    Ok(Command::PkgTree(TreeOptions {
        path: path.map(PathBuf::from),
        workspace,
        member,
        depth,
        duplicates,
    }))
}

fn parse_lock(args: &[OsString]) -> Result<Command, String> {
    let mut path: Option<OsString> = None;
    let mut check = false;
    let mut index = 1;
    while index < args.len() {
        let arg = &args[index];
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::HelpTopic(help(&["lock"])?)),
            Some("--check") => {
                if std::mem::replace(&mut check, true) {
                    return Err("--check may only be specified once".into());
                }
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option '{flag}' for lock"));
            }
            _ => {
                once(&mut path, arg.clone(), "path")?;
            }
        }
        index += 1;
    }
    Ok(Command::PkgLock(LockOptions {
        path: path.map(PathBuf::from),
        check,
    }))
}

fn parse_metadata(args: &[OsString]) -> Result<Command, String> {
    let mut path: Option<OsString> = None;
    let mut format: Option<MetadataFormat> = None;
    let mut index = 1;
    while index < args.len() {
        let arg = &args[index];
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::HelpTopic(help(&["metadata"])?)),
            Some("--format") => {
                let raw = value_utf8(args, &mut index, "--format")?;
                let parsed = match raw.as_str() {
                    "json" => MetadataFormat::Json,
                    "text" => MetadataFormat::Text,
                    _ => return Err("--format expects json or text".into()),
                };
                if format.replace(parsed).is_some() {
                    return Err("--format may only be specified once".into());
                }
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option '{flag}' for metadata"));
            }
            _ => {
                once(&mut path, arg.clone(), "path")?;
            }
        }
        index += 1;
    }
    Ok(Command::PkgMetadata(MetadataOptions {
        path: path.map(PathBuf::from),
        format: format.unwrap_or(MetadataFormat::Json),
    }))
}

fn parse_add(args: &[OsString]) -> Result<Command, String> {
    let mut spec: Option<String> = None;
    let mut alias: Option<String> = None;
    let mut dev = false;
    let mut manifest_path: Option<OsString> = None;
    let mut version: Option<String> = None;

    let mut index = 1;
    while index < args.len() {
        let arg = &args[index];
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::HelpTopic(help(&["add"])?)),
            Some("--alias") => {
                once_string(
                    &mut alias,
                    value_utf8(args, &mut index, "--alias")?,
                    "--alias",
                )?;
            }
            Some("--dev") => {
                if std::mem::replace(&mut dev, true) {
                    return Err("--dev may only be specified once".into());
                }
            }
            Some("--manifest-path") => {
                once(
                    &mut manifest_path,
                    value(args, &mut index, "--manifest-path")?,
                    "--manifest-path",
                )?;
            }
            Some("--version") => {
                once_string(
                    &mut version,
                    value_utf8(args, &mut index, "--version")?,
                    "--version",
                )?;
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option '{flag}' for add"));
            }
            _ => {
                let s = arg
                    .to_str()
                    .ok_or("dependency specification must be UTF-8")?
                    .to_owned();
                once_string(&mut spec, s, "dependency")?;
            }
        }
        index += 1;
    }

    let spec = spec.ok_or("add requires <dep_path_or_member>")?;
    Ok(Command::PkgAdd(AddOptions {
        spec,
        alias,
        dev,
        manifest_path: manifest_path.map(PathBuf::from),
        version,
    }))
}

fn parse_run(args: &[OsString]) -> Result<Command, String> {
    let mut input: Option<OsString> = None;
    let mut member: Option<String> = None;
    let mut bin_target: Option<String> = None;
    let mut example_target: Option<String> = None;
    let mut entry: Option<OsString> = None;
    let mut locked = false;
    let mut release = false;
    let mut no_sysroot = false;
    let mut forwarded = Vec::new();
    let mut flags = std::collections::BTreeSet::new();
    let mut program_args = Vec::new();

    let mut index = 1;
    while index < args.len() {
        let arg = &args[index];
        let flag = arg.to_str().unwrap_or("");
        if flag == "--" {
            program_args.extend(args[index + 1..].iter().cloned());
            break;
        }
        if flag.starts_with('-') {
            flags.insert(flag);
        }
        match flag {
            "--help" | "-h" => return Ok(Command::HelpTopic(help(&["run"])?)),
            "-p" | "--member" | "--package-name" => {
                once_string(&mut member, value_utf8(args, &mut index, flag)?, flag)?;
            }
            "--bin" => {
                once_string(
                    &mut bin_target,
                    value_utf8(args, &mut index, "--bin")?,
                    "--bin",
                )?;
            }
            "--example" => {
                once_string(
                    &mut example_target,
                    value_utf8(args, &mut index, "--example")?,
                    "--example",
                )?;
            }
            "--entry" => {
                once(&mut entry, value(args, &mut index, "--entry")?, "--entry")?;
            }
            "--locked" => {
                if std::mem::replace(&mut locked, true) {
                    return Err("--locked may only be specified once".into());
                }
            }
            "--release" => {
                if std::mem::replace(&mut release, true) {
                    return Err("--release may only be specified once".into());
                }
            }
            "--no-sysroot" => {
                if std::mem::replace(&mut no_sysroot, true) {
                    return Err("--no-sysroot may only be specified once".into());
                }
            }
            _ if flag.starts_with("--target=") || flag.starts_with("--target-cpu=") => {
                let (name, raw_val) = flag.split_once('=').unwrap();
                if raw_val.is_empty() {
                    return Err(format!("missing value for {name}"));
                }
                flags.insert(name);
                forwarded.push(OsString::from(name));
                forwarded.push(OsString::from(raw_val));
            }
            _ if flag.starts_with('-') => {
                let count = match flag {
                    "--inline-functions" | "--discard-result" | "--no-cache" | "-g" | "-g0" => 0,
                    "--build-target" => 3,
                    "--package-build-target" => 4,
                    "--package-build-feature" => 2,
                    _ if is_single_value_frontend_flag(flag) => 1,
                    _ => return Err(format!("unknown option '{flag}' for run")),
                };
                forwarded.push(arg.clone());
                for _ in 0..count {
                    forwarded.push(value(args, &mut index, flag)?);
                }
            }
            _ => {
                once(&mut input, arg.clone(), "input path")?;
            }
        }
        index += 1;
    }

    if no_sysroot && flags.contains("--sysroot") {
        return Err("--no-sysroot cannot be combined with --sysroot".into());
    }
    if bin_target.is_some() && example_target.is_some() {
        return Err("--bin cannot be combined with --example".into());
    }

    let explicit_build_mode = flags.contains("--build-mode");
    let explicit_opt_level = flags.contains("--opt-level");
    if release {
        if !explicit_build_mode {
            forwarded.push("--build-mode".into());
            forwarded.push("release".into());
        }
        if !explicit_opt_level {
            forwarded.push("--opt-level".into());
            forwarded.push("3".into());
        }
    }

    let explicit_entry = entry.is_some();
    let entry_os = entry.unwrap_or_else(|| OsString::from("main"));
    let mut action: Vec<OsString> = vec![
        "--build".into(),
        entry_os,
        "--output".into(),
        "__luna_run_output__".into(),
    ];
    action.extend(forwarded);
    action.push("--".into());
    action.push(input.clone().unwrap_or_else(|| OsString::from(".")));

    let Command::Host {
        host_fma,
        host_sqrt,
        host_copysign,
        host_intrinsics,
        mut options,
        entry,
        fuel,
        discard_result,
        inline_functions,
        optimization,
        protocols,
        ..
    } = super::parse_options(action)?
    else {
        unreachable!();
    };
    options.output = None;

    let target = if let Some(bin) = bin_target {
        TargetSelection::Bin(bin)
    } else if let Some(example) = example_target {
        TargetSelection::Example(example)
    } else {
        TargetSelection::Default
    };

    Ok(Command::Run(Box::new(RunRequest {
        path: input.map(PathBuf::from),
        member,
        locked,
        release,
        no_sysroot,
        target,
        entry,
        explicit_entry,
        options,
        host_fma,
        host_sqrt,
        host_copysign,
        host_intrinsics,
        discard: discard_result,
        fuel,
        inline: inline_functions,
        optimization,
        protocols,
        explicit_build_mode,
        explicit_opt_level,
        program_args,
    })))
}

fn is_single_value_frontend_flag(flag: &str) -> bool {
    matches!(
        flag,
        "--sysroot"
            | "--cache-dir"
            | "-j"
            | "--jobs"
            | "--fuel"
            | "--dispatch-fuel"
            | "--build-mode"
            | "--build-feature"
            | "--target"
            | "--target-cpu"
            | "--package-build-mode"
            | "--copy-protocol"
            | "--drop-protocol"
            | "--splice-protocol"
            | "--meta-list-type"
            | "--tuple-type"
            | "--array-type"
            | "--maybe-uninit-storage-type"
            | "--manually-drop-storage-type"
            | "--index-protocol"
            | "--space-apply-protocol"
            | "--comptime-index-protocol"
            | "--ord-protocol"
            | "--eq-protocol"
            | "--comptime-ord-protocol"
            | "--comptime-eq-protocol"
            | "--list-pattern-protocol"
            | "--comptime-list-pattern-protocol"
            | "--stable-list-pattern-protocol"
            | "--list-pattern-endless-protocol"
            | "--stable-list-pattern-endless-protocol"
            | "--range-full-type"
            | "--range-from-type"
            | "--range-to-type"
            | "--range-to-inclusive-type"
            | "--range-type"
            | "--range-inclusive-type"
            | "--range-end-type"
            | "--range-pattern-protocol"
            | "--stable-range-pattern-protocol"
            | "--concat-pattern-protocol"
            | "--stable-concat-pattern-protocol"
            | "--map-pattern-protocol"
            | "--stable-map-pattern-protocol"
            | "--struct-pattern-protocol"
            | "--stable-struct-pattern-protocol"
            | "--literal-into-protocol"
            | "--implies-protocol"
            | "--comptime-implies-protocol"
            | "--deref-protocol"
            | "--deref-mut-protocol"
            | "--reference-protocol"
            | "--implicit-passing-protocol"
            | "--call-context-type"
            | "--call-description-type"
            | "--source-span-type"
            | "--iterator-protocol"
            | "--into-iterator-protocol"
            | "--variadic-collector-protocol"
            | "--try-variadic-collector-protocol"
            | "--extended-variadic-collector-protocol"
            | "--add-protocol"
            | "--sub-protocol"
            | "--mul-protocol"
            | "--div-protocol"
            | "--rem-protocol"
            | "--lt-protocol"
            | "--gt-protocol"
            | "--neg-protocol"
            | "--not-protocol"
            | "--add-assign-protocol"
            | "--sub-assign-protocol"
            | "--mul-assign-protocol"
            | "--div-assign-protocol"
            | "--rem-assign-protocol"
            | "--comptime-add-assign-protocol"
            | "--comptime-sub-assign-protocol"
            | "--comptime-mul-assign-protocol"
            | "--comptime-div-assign-protocol"
            | "--comptime-rem-assign-protocol"
            | "--comptime-add-protocol"
            | "--comptime-sub-protocol"
            | "--comptime-mul-protocol"
            | "--comptime-div-protocol"
            | "--comptime-rem-protocol"
            | "--comptime-lt-protocol"
            | "--comptime-gt-protocol"
            | "--comptime-neg-protocol"
            | "--comptime-not-protocol"
            | "--comptime-intrinsic"
            | "--debug-info"
            | "--debug-output"
            | "--remap-path-prefix"
            | "--opt-level"
            | "--host-intrinsic"
            | "--host-fma"
            | "--host-sqrt"
            | "--host-copysign"
            | "--format"
            | "--max-diagnostics"
            | "--overlay"
    )
}

fn parse_explain(args: &[OsString]) -> Result<Command, String> {
    let mut code: Option<String> = None;
    let mut list = false;
    let mut stage: Option<String> = None;
    let mut format = crate::agent::format::OutputFormat::Text;
    let mut format_set = false;
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].to_str().unwrap_or("");
        match flag {
            "--help" | "-h" => return Ok(Command::HelpTopic(help(&["explain"])?)),
            "--list" => list = true,
            "--stage" => once_string(&mut stage, value_utf8(args, &mut i, "--stage")?, "--stage")?,
            "--format" => {
                if format_set {
                    return Err("--format may only be specified once".into());
                }
                format = crate::agent::format::OutputFormat::parse(&value_utf8(
                    args, &mut i, "--format",
                )?)?;
                format_set = true;
            }
            s if s.starts_with('-') => return Err(format!("unknown option '{s}' for explain")),
            _ => {
                let s = args[i]
                    .to_str()
                    .ok_or("diagnostic code must be UTF-8")?
                    .to_owned();
                once_string(&mut code, s, "diagnostic code")?;
            }
        }
        i += 1;
    }
    if !list && code.is_none() {
        return Err(
            "explain requires a diagnostic code (e.g. `luna explain E6001`) or `--list`".into(),
        );
    }
    Ok(Command::Explain {
        code,
        list,
        stage,
        format,
    })
}

fn parse_outline(args: &[OsString]) -> Result<Command, String> {
    let mut input: Option<PathBuf> = None;
    let mut format = "flurry".to_string();
    let mut format_set = false;
    let mut include_private = false;
    let mut max_items: Option<usize> = None;
    let mut expand_macros = true;
    let mut overlays = crate::agent::overlay::FileOverlays::default();
    let mut output: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].to_str().unwrap_or("");
        match flag {
            "--help" | "-h" => return Ok(Command::HelpTopic(help(&["outline"])?)),
            "--format" => {
                if format_set {
                    return Err("--format may only be specified once".into());
                }
                let v = value_utf8(args, &mut i, "--format")?;
                match v.as_str() {
                    "flurry" | "text" | "json" => format = v,
                    _ => return Err("--format for outline expects flurry, text, or json".into()),
                }
                format_set = true;
            }
            "--private" => include_private = true,
            "--no-expand" => expand_macros = false,
            "--max-items" => {
                if max_items.is_some() {
                    return Err("--max-items may only be specified once".into());
                }
                let raw = value_utf8(args, &mut i, "--max-items")?;
                max_items = Some(
                    raw.parse::<usize>()
                        .map_err(|_| "--max-items must be a non-negative integer")?,
                );
            }
            "--overlay" => overlays.parse_overlay_arg(&value_utf8(args, &mut i, "--overlay")?)?,
            "--overlay-json" => {
                overlays.parse_overlay_json_arg(&value_utf8_allow_dash(
                    args,
                    &mut i,
                    "--overlay-json",
                )?)?;
            }
            "-o" | "--output" => {
                if output.is_some() {
                    return Err("--output may only be specified once".into());
                }
                output = Some(PathBuf::from(value(args, &mut i, flag)?));
            }
            s if s.starts_with('-') => return Err(format!("unknown option '{s}' for outline")),
            _ => {
                if input.is_some() {
                    return Err("outline accepts at most one input path".into());
                }
                input = Some(PathBuf::from(&args[i]));
            }
        }
        i += 1;
    }
    Ok(Command::Outline {
        input: input.unwrap_or_else(|| PathBuf::from(".")),
        format,
        include_private,
        max_items,
        expand_macros,
        overlays,
        output,
    })
}

fn parse_query(args: &[OsString]) -> Result<Command, String> {
    let Some(sub) = args.get(1).and_then(|s| s.to_str()) else {
        return Err("query requires a subcommand: symbol, def, refs, impls, or type".into());
    };
    if matches!(sub, "--help" | "-h") {
        return Ok(Command::HelpTopic(help(&["query"])?));
    }
    let mut positionals: Vec<OsString> = Vec::new();
    let mut max_results: Option<usize> = None;
    let mut why_not: Option<String> = None;
    let mut format = crate::agent::format::OutputFormat::Text;
    let mut format_set = false;
    let mut sysroot: Option<PathBuf> = None;
    let mut cache_dir: Option<PathBuf> = None;
    let mut overlays = crate::agent::overlay::FileOverlays::default();
    let mut i = 2;
    while i < args.len() {
        let flag = args[i].to_str().unwrap_or("");
        match flag {
            "--help" | "-h" => return Ok(Command::HelpTopic(help(&["query"])?)),
            "--format" => {
                if format_set {
                    return Err("--format may only be specified once".into());
                }
                format = crate::agent::format::OutputFormat::parse(&value_utf8(
                    args, &mut i, "--format",
                )?)?;
                format_set = true;
            }
            "--max-results" => {
                if max_results.is_some() {
                    return Err("--max-results may only be specified once".into());
                }
                let raw = value_utf8(args, &mut i, "--max-results")?;
                max_results = Some(
                    raw.parse::<usize>()
                        .map_err(|_| "--max-results must be a non-negative integer")?,
                );
            }
            "--why-not" => once_string(
                &mut why_not,
                value_utf8(args, &mut i, "--why-not")?,
                "--why-not",
            )?,
            "--sysroot" => {
                if sysroot.is_some() {
                    return Err("--sysroot may only be specified once".into());
                }
                sysroot = Some(PathBuf::from(value(args, &mut i, "--sysroot")?));
            }
            "--cache-dir" => {
                if cache_dir.is_some() {
                    return Err("--cache-dir may only be specified once".into());
                }
                cache_dir = Some(PathBuf::from(value(args, &mut i, "--cache-dir")?));
            }
            "--overlay" => overlays.parse_overlay_arg(&value_utf8(args, &mut i, "--overlay")?)?,
            "--overlay-json" => {
                overlays.parse_overlay_json_arg(&value_utf8_allow_dash(
                    args,
                    &mut i,
                    "--overlay-json",
                )?)?;
            }
            s if s.starts_with('-') => return Err(format!("unknown option '{s}' for query {sub}")),
            _ => positionals.push(args[i].clone()),
        }
        i += 1;
    }

    let first_utf8 = |name: &str| -> Result<String, String> {
        positionals
            .first()
            .ok_or_else(|| format!("query {sub} requires <{name}>"))?
            .to_str()
            .ok_or_else(|| format!("<{name}> must be UTF-8"))
            .map(str::to_owned)
    };
    let root = positionals
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let cmd = match sub {
        "symbol" => super::QueryCommand::Symbol {
            pattern: first_utf8("pattern")?,
            root,
            max_results,
            format,
            sysroot,
            overlays,
        },
        "def" => super::QueryCommand::Def {
            target: first_utf8("file:line:col")?,
            format,
            sysroot,
            overlays,
        },
        "refs" => super::QueryCommand::Refs {
            target: first_utf8("target")?,
            root,
            max_results,
            format,
            sysroot,
            overlays,
        },
        "impls" => super::QueryCommand::Impls {
            target: first_utf8("Type_or_Trait")?,
            root,
            why_not,
            format,
            sysroot,
            cache_dir,
            overlays,
        },
        "type" => super::QueryCommand::Type {
            target: first_utf8("file:line:col")?,
            format,
            sysroot,
            cache_dir,
            overlays,
        },
        _ => {
            return Err(format!(
                "unknown query subcommand '{sub}'; expected symbol, def, refs, impls, or type"
            ));
        }
    };
    Ok(Command::Query(cmd))
}

fn parse_inspect(args: &[OsString]) -> Result<Command, String> {
    let Some(sub) = args.get(1).and_then(|s| s.to_str()) else {
        return Err("inspect requires a subcommand: item or verify".into());
    };
    if matches!(sub, "--help" | "-h") {
        return Ok(Command::HelpTopic(help(&["inspect"])?));
    }
    let mut positionals: Vec<OsString> = Vec::new();
    let mut format = crate::agent::format::OutputFormat::Text;
    let mut format_set = false;
    let mut sysroot: Option<PathBuf> = None;
    let mut cache_dir: Option<PathBuf> = None;
    let mut overlays = crate::agent::overlay::FileOverlays::default();
    let mut i = 2;
    while i < args.len() {
        let flag = args[i].to_str().unwrap_or("");
        match flag {
            "--help" | "-h" => return Ok(Command::HelpTopic(help(&["inspect"])?)),
            "--format" => {
                if format_set {
                    return Err("--format may only be specified once".into());
                }
                format = crate::agent::format::OutputFormat::parse(&value_utf8(
                    args, &mut i, "--format",
                )?)?;
                format_set = true;
            }
            "--sysroot" => {
                if sysroot.is_some() {
                    return Err("--sysroot may only be specified once".into());
                }
                sysroot = Some(PathBuf::from(value(args, &mut i, "--sysroot")?));
            }
            "--cache-dir" => {
                if cache_dir.is_some() {
                    return Err("--cache-dir may only be specified once".into());
                }
                cache_dir = Some(PathBuf::from(value(args, &mut i, "--cache-dir")?));
            }
            "--overlay" => overlays.parse_overlay_arg(&value_utf8(args, &mut i, "--overlay")?)?,
            "--overlay-json" => {
                overlays.parse_overlay_json_arg(&value_utf8_allow_dash(
                    args,
                    &mut i,
                    "--overlay-json",
                )?)?;
            }
            s if s.starts_with('-') => {
                return Err(format!("unknown option '{s}' for inspect {sub}"));
            }
            _ => positionals.push(args[i].clone()),
        }
        i += 1;
    }
    let qualified_path = positionals
        .first()
        .ok_or_else(|| format!("inspect {sub} requires <qualified_path>"))?
        .to_str()
        .ok_or("<qualified_path> must be UTF-8")?
        .to_owned();
    let input = positionals
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let cmd = match sub {
        "item" => super::InspectCommand::Item {
            qualified_path,
            input,
            format,
            sysroot,
            cache_dir,
            overlays,
        },
        "verify" => super::InspectCommand::Verify {
            qualified_path,
            input,
            format,
            sysroot,
            cache_dir,
            overlays,
        },
        _ => {
            return Err(format!(
                "unknown inspect subcommand '{sub}'; expected item or verify"
            ));
        }
    };
    Ok(Command::Inspect(cmd))
}

fn parse_expand(args: &[OsString]) -> Result<Command, String> {
    let mut input: Option<PathBuf> = None;
    let mut item: Option<String> = None;
    let mut line: Option<usize> = None;
    let mut format = "flurry".to_string();
    let mut format_set = false;
    let mut overlays = crate::agent::overlay::FileOverlays::default();
    let mut output: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].to_str().unwrap_or("");
        match flag {
            "--help" | "-h" => return Ok(Command::HelpTopic(help(&["expand"])?)),
            "--item" => once_string(&mut item, value_utf8(args, &mut i, "--item")?, "--item")?,
            "--line" => {
                if line.is_some() {
                    return Err("--line may only be specified once".into());
                }
                let raw = value_utf8(args, &mut i, "--line")?;
                line = Some(
                    raw.parse::<usize>()
                        .ok()
                        .filter(|v| *v > 0)
                        .ok_or("--line must be a positive 1-based line number")?,
                );
            }
            "--format" => {
                if format_set {
                    return Err("--format may only be specified once".into());
                }
                let v = value_utf8(args, &mut i, "--format")?;
                match v.as_str() {
                    "flurry" | "text" | "json" => format = v,
                    _ => return Err("--format for expand expects flurry, text, or json".into()),
                }
                format_set = true;
            }
            "--overlay" => overlays.parse_overlay_arg(&value_utf8(args, &mut i, "--overlay")?)?,
            "--overlay-json" => {
                overlays.parse_overlay_json_arg(&value_utf8_allow_dash(
                    args,
                    &mut i,
                    "--overlay-json",
                )?)?;
            }
            "-o" | "--output" => {
                if output.is_some() {
                    return Err("--output may only be specified once".into());
                }
                output = Some(PathBuf::from(value(args, &mut i, flag)?));
            }
            s if s.starts_with('-') => return Err(format!("unknown option '{s}' for expand")),
            _ => {
                if input.is_some() {
                    return Err("expand accepts at most one input path".into());
                }
                input = Some(PathBuf::from(&args[i]));
            }
        }
        i += 1;
    }
    Ok(Command::Expand {
        input: input.unwrap_or_else(|| PathBuf::from(".")),
        item,
        line,
        format,
        overlays,
        output,
    })
}

fn parse_eval(args: &[OsString]) -> Result<Command, String> {
    let mut expr: Option<String> = None;
    let mut pkg: Option<PathBuf> = None;
    let mut comptime = true;
    let mut mode_set = false;
    let mut layout = false;
    let mut format = crate::agent::format::OutputFormat::Text;
    let mut format_set = false;
    let mut sysroot: Option<PathBuf> = None;
    let mut cache_dir: Option<PathBuf> = None;
    let mut overlays = crate::agent::overlay::FileOverlays::default();
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].to_str().unwrap_or("");
        match flag {
            "--help" | "-h" => return Ok(Command::HelpTopic(help(&["eval"])?)),
            "--pkg" => {
                if pkg.is_some() {
                    return Err("--pkg may only be specified once".into());
                }
                pkg = Some(PathBuf::from(value(args, &mut i, "--pkg")?));
            }
            "--comptime" => {
                if mode_set {
                    return Err("--comptime and --runtime are mutually exclusive".into());
                }
                comptime = true;
                mode_set = true;
            }
            "--runtime" => {
                if mode_set {
                    return Err("--comptime and --runtime are mutually exclusive".into());
                }
                comptime = false;
                mode_set = true;
            }
            "--layout" => layout = true,
            "--format" => {
                if format_set {
                    return Err("--format may only be specified once".into());
                }
                format = crate::agent::format::OutputFormat::parse(&value_utf8(
                    args, &mut i, "--format",
                )?)?;
                format_set = true;
            }
            "--sysroot" => {
                if sysroot.is_some() {
                    return Err("--sysroot may only be specified once".into());
                }
                sysroot = Some(PathBuf::from(value(args, &mut i, "--sysroot")?));
            }
            "--cache-dir" => {
                if cache_dir.is_some() {
                    return Err("--cache-dir may only be specified once".into());
                }
                cache_dir = Some(PathBuf::from(value(args, &mut i, "--cache-dir")?));
            }
            "--overlay" => overlays.parse_overlay_arg(&value_utf8(args, &mut i, "--overlay")?)?,
            "--overlay-json" => {
                overlays.parse_overlay_json_arg(&value_utf8_allow_dash(
                    args,
                    &mut i,
                    "--overlay-json",
                )?)?;
            }
            "--" => {
                i += 1;
                if i < args.len() {
                    let s = args[i]
                        .to_str()
                        .ok_or("expression must be UTF-8")?
                        .to_owned();
                    once_string(&mut expr, s, "expression")?;
                }
            }
            s if s.starts_with('-') => return Err(format!("unknown option '{s}' for eval")),
            _ => {
                let s = args[i]
                    .to_str()
                    .ok_or("expression must be UTF-8")?
                    .to_owned();
                once_string(&mut expr, s, "expression")?;
            }
        }
        i += 1;
    }
    let expr = expr.ok_or("eval requires an expression argument")?;
    Ok(Command::Eval {
        expr,
        pkg,
        comptime,
        layout,
        format,
        sysroot,
        cache_dir,
        overlays,
    })
}

fn parse_refactor(args: &[OsString]) -> Result<Command, String> {
    let Some(sub) = args.get(1).and_then(|s| s.to_str()) else {
        return Err("refactor requires a subcommand: rename".into());
    };
    if matches!(sub, "--help" | "-h") {
        return Ok(Command::HelpTopic(help(&["refactor"])?));
    }
    if sub != "rename" {
        return Err(format!(
            "unknown refactor subcommand '{sub}'; expected rename"
        ));
    }
    let mut positionals: Vec<String> = Vec::new();
    let mut dry_run = false;
    let mut format = crate::agent::format::OutputFormat::Text;
    let mut format_set = false;
    let mut sysroot: Option<PathBuf> = None;
    let mut overlays = crate::agent::overlay::FileOverlays::default();
    let mut i = 2;
    while i < args.len() {
        let flag = args[i].to_str().unwrap_or("");
        match flag {
            "--help" | "-h" => return Ok(Command::HelpTopic(help(&["refactor"])?)),
            "--dry-run" => dry_run = true,
            "--format" => {
                if format_set {
                    return Err("--format may only be specified once".into());
                }
                format = crate::agent::format::OutputFormat::parse(&value_utf8(
                    args, &mut i, "--format",
                )?)?;
                format_set = true;
            }
            "--sysroot" => {
                if sysroot.is_some() {
                    return Err("--sysroot may only be specified once".into());
                }
                sysroot = Some(PathBuf::from(value(args, &mut i, "--sysroot")?));
            }
            "--overlay" => overlays.parse_overlay_arg(&value_utf8(args, &mut i, "--overlay")?)?,
            "--overlay-json" => {
                overlays.parse_overlay_json_arg(&value_utf8_allow_dash(
                    args,
                    &mut i,
                    "--overlay-json",
                )?)?;
            }
            s if s.starts_with('-') => {
                return Err(format!("unknown option '{s}' for refactor rename"));
            }
            _ => {
                let s = args[i]
                    .to_str()
                    .ok_or("refactor rename arguments must be UTF-8")?
                    .to_owned();
                positionals.push(s);
            }
        }
        i += 1;
    }
    if positionals.len() != 2 {
        return Err(
            "usage: luna refactor rename <file>:<line>:<col> <new_name> [--dry-run] [--format text|json]"
                .into(),
        );
    }
    Ok(Command::RefactorRename {
        target: positionals.remove(0),
        new_name: positionals.remove(0),
        dry_run,
        format,
        sysroot,
        overlays,
    })
}
