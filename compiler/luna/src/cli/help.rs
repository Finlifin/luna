//! Command-scoped help for the public CLI.
pub const USAGE: &str = "Usage: luna <command> [options]\n       luna help [command]";

pub const HELP: &str = "Luna — Flurry compiler and package manager\n\nUsage: luna <command> [options]\n\nCommands:\n  check       Type-check a source, package, or workspace without emitting a dump\n  build       Build a host executable (or --emit object|bitcode)\n  run         Compile and execute a binary target or source file\n  test        Run tests (--engine native|reference; default native)\n  init        Initialize a Flurry package or umbrella in an existing directory\n  new         Create a new Flurry package or umbrella directory\n  add         Add a dependency to package.fl\n  tree        Display the resolved package dependency tree\n  lock        Generate or verify luna.lock\n  metadata    Output resolved package and workspace metadata (JSON or text)\n  outline     Render public API declarations for a file, module, or package\n  query       Query symbols, definitions, references, impls, or inferred types\n  inspect     Inspect elaborated items or FCU verification/resource summaries\n  expand      Show macro-expanded Flurry code and provenance\n  explain     Explain a Flurry diagnostic code (e.g. E6001) or list codes\n  eval        Evaluate a comptime/runtime expression or inspect type layout\n  refactor    Perform semantic refactoring (e.g. cross-file rename)\n  demangle    Decode FL3 symbols from arguments or stdin\n  symbolize   Resolve a linked ELF address or Flurry path\n  fmt         Format Flurry source files or check formatting\n  lsp         Serve editor requests over stdio (syntax, HIR, and FCU semantic diagnostics)\n  mcp         Serve the Model Context Protocol (MCP) over stdio\n  clean       Remove cached package artifacts\n  dump        Emit AST, HIR, IIR, LLVM, or assembly (supports --item filtering)\n  comptime    Invoke a comptime function\n  help        Show command-specific help\n\nUse luna <command> --help for options and examples.\nSource-first invocations and --packages-v1/--packages-stream-v1 remain\ncompatibility entries; new automation should use subcommands.\n";

const FRONTEND: &str = "
Frontend & Agent options:
  --format text|json|jsonl|concise
  --max-diagnostics <count>
  --no-ansi
  -q, --quiet
  --overlay <target>=<source> (repeatable; source '-' reads stdin)
  --overlay-json <path|->
  --sysroot <path>
  --no-sysroot
  --cache-dir <path>
  --no-cache
  -j, --jobs <count>
  --dispatch-fuel <steps>
  --build-mode <mode>
  --target <triple>
  --build-target <arch> <os> <bits>
  --build-feature <name=true|false|+name|-name>
  --target-cpu <cpu>
  --package-build-mode <identity=mode>
  --package-build-target <identity> <arch> <os> <bits>
  --package-build-feature <identity> <name=true|false>
  --comptime-intrinsic <operation=selector> (repeatable)

Use luna help bindings for compiler protocol binding overrides.
--build-target and --target drive both comptime build.target and effective LLVM target triple/ABI selection.
Paths need not be UTF-8. Use -- before a source path beginning with a dash.
";

const WORKSPACE_OPTS: &str = "
Package / umbrella options:
  --workspace                Operate on all umbrella members in topological order
  -p, --member <name>        Select a specific umbrella member package
  --locked                   Verify luna.lock before executing
  --release                  Compile in release mode
";

const TARGET_OPTS: &str = "  --bin <name>               Select a named binary target\n  --example <name>           Select a named example target (includes dev_dependencies)\n";

const HOST: &str = "
Host options (build, run, native tests, LLVM/assembly dumps):
  --opt-level 0|1|2|3
  --debug-output embedded|separate   Write a separate .debug file for Linux ELF
  --debug-info none|lines|full   Emit DWARF (-g for full, -g0 for none)
  --remap-path-prefix FROM=TO    Rewrite debug file paths (repeatable)
  --host-intrinsic <operation=selector> (repeatable)
  --host-fma <selector>, --host-sqrt <selector>, --host-copysign <selector>
";

const PACKAGE_INPUTS: &str = "
Package inputs:
  --package <id> <identity> <name> <entry> (repeatable)
  --primary <id>
  --dependency <requester> <alias> <provider> (repeatable)
  --builtin <id>, --builtin-impl-package <id>
  --package-metadata-v1 <hex>
  --with-inputs (except check)
No positional source path is accepted.
";

const BINDINGS: &str = "Compiler binding overrides:
  --copy-protocol <trait>, --drop-protocol <trait>
  --splice-protocol, --meta-list-type, --tuple-type, --array-type,
  --maybe-uninit-storage-type, --manually-drop-storage-type, --index-protocol,
  --space-apply-protocol, --comptime-index-protocol,
  --ord-protocol, --eq-protocol, --comptime-ord-protocol,
  --comptime-eq-protocol, --list-pattern-protocol,
  --comptime-list-pattern-protocol, --stable-list-pattern-protocol,
  --list-pattern-endless-protocol, --stable-list-pattern-endless-protocol,
  --range-full-type, --range-from-type, --range-to-type,
  --range-to-inclusive-type, --range-type, --range-inclusive-type,
  --range-end-type, --range-pattern-protocol, --stable-range-pattern-protocol,
  --concat-pattern-protocol, --stable-concat-pattern-protocol,
  --map-pattern-protocol, --stable-map-pattern-protocol,
  --struct-pattern-protocol, --stable-struct-pattern-protocol,
  --type-pattern-protocol,
  --literal-into-protocol, --implies-protocol, --comptime-implies-protocol,
  --deref-protocol, --deref-mut-protocol,
  --reference-protocol, --implicit-passing-protocol, --call-context-type,
  --call-description-type, --source-span-type, --iterator-protocol, --into-iterator-protocol,
  --variadic-collector-protocol, --try-variadic-collector-protocol,
  --extended-variadic-collector-protocol,
  --add-protocol, --sub-protocol, --mul-protocol, --div-protocol,
  --rem-protocol, --lt-protocol, --gt-protocol, --neg-protocol, --not-protocol,
  --add-assign-protocol, --sub-assign-protocol, --mul-assign-protocol,
  --div-assign-protocol, --rem-assign-protocol,
  --comptime-add-assign-protocol, --comptime-sub-assign-protocol,
  --comptime-mul-assign-protocol, --comptime-div-assign-protocol,
  --comptime-rem-assign-protocol
  --comptime-add-protocol, --comptime-sub-protocol, --comptime-mul-protocol,
  --comptime-div-protocol, --comptime-rem-protocol, --comptime-lt-protocol,
  --comptime-gt-protocol, --comptime-neg-protocol,
  --comptime-not-protocol <source-selector>
Selectors use dotted source paths. Availability depends on the selected
pipeline. Normal applications obtain bindings from --sysroot.
";

fn command_help(name: &str) -> Result<String, String> {
    if name == "lsp" {
        return Ok(anar::cli::help());
    }
    if name == "mcp" {
        return Ok("Usage: luna mcp [--workspace <dir>] [--sysroot <path>] [--cache-dir <path>]\n  Serve the Model Context Protocol (MCP) JSON-RPC 2.0 server over stdio\n  with persistent in-memory workspace snapshots and .flimg caching.\n".into());
    }
    if name == "outline" {
        return Ok("Usage: luna outline [<path>] [--format flurry|json] [--private] [--max-items <N>] [--no-expand] [--overlay <target>=<src>] [--overlay-json <path|->] [-o <path>]\n  Extract public API declarations (types, traits, impls, function signatures)\n  without function bodies, including macro-expanded declarations.\n".into());
    }
    if name == "query" {
        return Ok("Usage: luna query <symbol|def|refs|impls|type> [args] [options]\n\nSubcommands:\n  symbol <pattern> [<path>] [--max-results <N>]\n  def <file>:<line>:<col>\n  refs <file:line:col|symbol> [<path>] [--max-results <N>]\n  impls <Type|Trait> [<path>] [--why-not <Trait>]\n  type <file>:<line>:<col>\n\nOptions:\n  --format text|json         Output format (default text)\n  --sysroot <path>           Override Flurry sysroot\n  --cache-dir <path>         Override .flimg cache directory\n  --overlay <target>=<src>   In-memory file overlay (repeatable)\n  --overlay-json <path|->    JSON file or stdin map of overlays\n".into());
    }
    if name == "inspect" {
        return Ok("Usage: luna inspect <item|verify> <qualified_path> [<path>] [options]\n\nSubcommands:\n  item <qualified_path> [<path>]     Elaborated declaration signature, types, rows, and deps\n  verify <qualified_path> [<path>]   FCU verification summary (moves, drops, Once, reachability)\n\nOptions:\n  --format text|json         Output format (default text)\n  --sysroot <path>           Override Flurry sysroot\n  --cache-dir <path>         Override .flimg cache directory\n  --overlay <target>=<src>   In-memory file overlay (repeatable)\n  --overlay-json <path|->    JSON file or stdin map of overlays\n".into());
    }
    if name == "expand" {
        return Ok("Usage: luna expand [<path>] [--item <name>] [--line <N>] [--format flurry|json] [--overlay <target>=<src>] [--overlay-json <path|->] [-o <path>]\n  Run macro expansion and emit expanded Flurry tokens/items with provenance.\n".into());
    }
    if name == "explain" {
        return Ok("Usage: luna explain [<E-code>] [--list] [--stage <stage>] [--format text|json]\n  Show structured explanation, examples, and fixes for a Flurry diagnostic code\n  (e.g. E6001, W4001), or list documented codes with --list.\n".into());
    }
    if name == "eval" {
        return Ok("Usage: luna eval <expr> [--pkg <path>] [--comptime|--runtime] [--layout] [--format text|json] [--sysroot <path>] [--cache-dir <path>] [--overlay ...]\n  Evaluate an ad-hoc Flurry expression in a temporary overlay context without\n  modifying workspace files (defaults to --comptime).\n".into());
    }
    if name == "refactor" {
        return Ok("Usage: luna refactor rename <file>:<line>:<col> <new_name> [--dry-run] [--format text|json] [--sysroot <path>] [--overlay ...]\n  Perform semantic cross-file rename via the workspace analyzer.\n".into());
    }
    if name == "fmt" {
        return Ok(fmt::render_help());
    }
    if name == "symbolize" {
        return Ok("luna symbolize --object <ELF> (--address <link address> | --lookup <Flurry path>)\nAddresses use decimal or 0x-prefixed hexadecimal. Subtract the module load bias for a runtime PC.\n".into());
    }
    if name == "demangle" {
        return Ok("luna demangle [--verbose] [symbol ...]\nRead one symbol per line from stdin when no names are given.\n".into());
    }
    let usage = match name {
        "check" => {
            "check [<input.fl|dir>] [options]\n  Type-check through NIR and run flow/resource/move verification when\n  Copy/Drop protocols are bound (e.g., via --sysroot or package auto-discovery)\n  without emitting an artifact. Omit the path inside a package or umbrella."
        }
        "build" => {
            "build [<input.fl|dir>] [-o <path>] [--entry <name>] [--emit executable|object|bitcode]\n  Entry defaults to main. For package manifests, output defaults to\n  <pkg_root>/target/luna/<target_name>; bare .fl inputs require -o <path>."
        }
        "run" => {
            "run [<input.fl|dir>] [--bin <name>] [--example <name>] [-p <pkg>] [--release] [--locked] [options] [-- <args>...]\n  Compile a package target or source file to a native executable and run it,\n  inheriting stdio and returning its exit code."
        }
        "test" => {
            "test [<input.fl|dir>] [--engine native|reference] [--list] [--filter <text>]\n  --timeout-ms <ms> sets the native per-test deadline. --list only discovers\n  tests and cannot be combined with --engine or --timeout-ms.\n  Includes primary package dev_dependencies."
        }
        "init" => {
            "init [--lib | --bin | --umbrella] [--name <name>] [--namespace <ns>] [dir]\n  Initialize a Flurry package or umbrella workspace in an existing directory\n  (defaults to --lib in the current directory)."
        }
        "new" => {
            "new <dir> [--lib | --bin | --umbrella] [--name <name>] [--namespace <ns>]\n  Create a new directory and initialize a Flurry package or umbrella workspace\n  (defaults to --lib)."
        }
        "add" => {
            "add <dep_path_or_member> [--alias <name>] [--dev] [--version <req>] [--manifest-path <path>]\n  Safely add a dependency entry to package.fl and validate the resulting graph."
        }
        "tree" => {
            "tree [path] [--workspace] [-p <pkg>] [--depth <n>] [--duplicates]\n  Render the resolved package dependency tree with versions, paths, and\n  repeated-node (*) markers."
        }
        "lock" => {
            "lock [path] [--check]\n  Generate or update luna.lock (v1) with SHA-256 package content checksums.\n  With --check, verify the existing luna.lock and exit non-zero on drift."
        }
        "metadata" => {
            "metadata [path] [--format json|text]\n  Emit resolved package and umbrella workspace metadata (defaults to json)."
        }
        "dump" => {
            "dump [<input.fl|dir>] [--emit ast|hir|iir|llvm|asm] [--item <path>] [--max-lines <N>] [--with-deps]\n  Defaults to hir. --entry <name> (default main) applies to iir, llvm and asm."
        }
        "comptime" => {
            "comptime [<input.fl|dir>] --entry <name> [--definition-fuel <steps>]\n  Invoke a comptime function and print its result.\n  --fuel includes source phase preparation and execution."
        }
        "interpret" => {
            "interpret [<input.fl|dir>] [--entry <name>]\n  Reference-execute a runtime entry (default main) and print its value."
        }
        "analyze" => {
            "analyze <resources|text-regions> [<input.fl|dir>] [--entry <name>]\n  Entry defaults to main. resources requires --copy-protocol; optional\n  --drop-protocol supplies cleanup planning. Analysis is not verification."
        }
        "packages" => {
            "packages <check|build|test|dump|comptime|interpret|analyze> [command options]\n  --package <id> <identity> <name> <entry> (repeatable)\n  --primary <id> [--dependency <requester> <alias> <provider>]\n  [--builtin <id>] [--builtin-impl-package <id>] [--with-inputs]\n  [--package-metadata-v1 <hex>]\n  No positional source path; actions and options match source commands."
        }
        "serve" => {
            "serve packages-v1 [--cache-entries <count>]\n       luna serve rpc [--workspace <dir>] [--sysroot <dir>] [--cache-dir <dir>] [--cache-entries <count>] [--jobs <n>]\n  Run a resident pure-FCU compiler server over stdio.\n  - packages-v1: bounded 1 MiB hex-encoded LF-framed requests with S-expression replies (default cache size: 8).\n  - rpc:         JSON-RPC 2.0 daemon (NDJSON or Content-Length) with warm WorkspaceAnalyzer and LRU cache (default: 16)."
        }
        "clean" => {
            "clean [--cache-dir <path>]\n  Remove cached .flpkg package snapshots from the cache directory\n  (defaults to LUNA_CACHE_DIR or the system cache directory)."
        }
        _ => return Err(format!("unknown command '{name}'")),
    };
    let mut text = format!("Usage: luna {usage}\n");
    if matches!(
        name,
        "serve"
            | "packages"
            | "analyze"
            | "clean"
            | "init"
            | "new"
            | "add"
            | "tree"
            | "lock"
            | "metadata"
    ) {
        return Ok(text);
    }
    if name != "check" {
        if name != "run" {
            text.push_str("\n  -o, --output <path>        Write output to a file\n");
        }
        if name == "dump" {
            text.push_str(&format!(
                "  --fuel <steps>             Action budget (default {}; dump: iir/llvm/asm only)\n",
                super::DEFAULT_ACTION_FUEL
            ));
        } else {
            text.push_str(&format!(
                "  --fuel <steps>             Action budget (default {})\n",
                super::DEFAULT_ACTION_FUEL
            ));
        }
    }
    if matches!(name, "build" | "run" | "test" | "dump") {
        text.push_str(HOST);
    }
    if matches!(name, "build" | "run" | "test" | "dump" | "interpret") {
        text.push_str(
            "\n  --inline-functions        Requires resource bindings; not test --list\n",
        );
    }
    if matches!(name, "build" | "run" | "dump") {
        text.push_str(
            "  --discard-result          Retire result silently; requires Copy/Drop bindings\n",
        );
    }
    text.push_str(WORKSPACE_OPTS);
    if matches!(name, "build" | "run" | "check" | "dump" | "interpret") {
        text.push_str(TARGET_OPTS);
    }
    text.push_str(FRONTEND);
    Ok(text)
}

/// Resolve a complete command path, shared by `help` and trailing `--help`.
pub fn help(path: &[&str]) -> Result<String, String> {
    match path {
        [] => Ok(HELP.into()),
        ["bindings"] => Ok(BINDINGS.into()),
        [name] => command_help(name),
        ["serve", "packages-v1"] => command_help("serve"),
        ["serve", "rpc"] => Ok(
            "Usage: luna serve rpc [--workspace <dir>] [--sysroot <dir>] [--cache-dir <dir>] [--cache-entries <count>] [--jobs <n>]\n  Serve resident pure-FCU compiler JSON-RPC 2.0 requests over stdio (NDJSON or Content-Length).\n  Methods: initialize, ping, stats, cache/clear, workspace/notifyChanged, shutdown,\n           compiler/check, compiler/build, compiler/test, compiler/dump, compiler/outline,\n           compiler/query, compiler/inspect, compiler/eval, compiler/format, compiler/explain.\n"
                .into(),
        ),
        ["query", _] => command_help("query"),
        ["inspect", _] => command_help("inspect"),
        ["refactor", "rename"] => command_help("refactor"),
        ["analyze", topic @ ("resources" | "text-regions")] => {
            let details = if *topic == "resources" {
                "Requires --copy-protocol <trait>; optional --drop-protocol <trait>."
            } else {
                "--inline-functions analyzes expanded bodies. Resource flags are not accepted."
            };
            Ok(format!(
                "Usage: luna analyze {topic} [<input.fl|dir>] [options]\n  --entry <name> (default main)\n  --fuel <steps>\n  -o, --output <path>\n{details}\nAnalysis is not verification.\n{WORKSPACE_OPTS}{FRONTEND}"
            ))
        }
        ["packages", rest @ ..]
            if !rest.is_empty()
                && !matches!(
                    rest[0],
                    "packages"
                        | "serve"
                        | "bindings"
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
                ) =>
        {
            let text = help(rest)?;
            Ok(format!(
                "{}{PACKAGE_INPUTS}",
                text.replacen("Usage: luna ", "Usage: luna packages ", 1)
                    .replace(" [<input.fl|dir>]", "")
                    .replace(" <input.fl>", "")
                    .replace(
                        "Paths need not be UTF-8. Use -- before a source path beginning with a dash.",
                        "Package entry paths need not be UTF-8."
                    )
            ))
        }
        _ => Err(format!("unknown command path '{}'", path.join(" "))),
    }
}
