//! Command-scoped help for the public CLI.
pub const USAGE: &str = "Usage: luna <command> [options]\n       luna help [command]";

pub const HELP: &str = "Luna — Flurry compiler\n\nUsage: luna <command> [options]\n\nCommands:\n  check       Type-check a source without emitting a dump\n  build       Build a host executable (or --emit object|bitcode)\n  test        Run tests (--engine native|reference; default native)\n  fmt         Format Flurry source files or check formatting\n  lsp         Serve editor requests over stdio (syntax and HIR)\n  clean       Remove cached package artifacts\n  dump        Emit AST, HIR, NIR, IIR, LLVM, assembly or attributes\n  comptime    Invoke a comptime function\n  interpret   Execute a runtime entry in the reference interpreter\n  analyze     Inspect resources or text regions\n  packages    Apply a command to explicit package inputs\n  serve       Serve the versioned package stream protocol\n  help        Show command-specific help\n\nUse luna <command> --help for options and examples.\nSource-first invocations and --packages-v1/--packages-stream-v1 remain\ncompatibility entries; new automation should use subcommands.\n";

const FRONTEND: &str = "
Frontend options:
  --sysroot <path>
  --cache-dir <path>
  --no-cache
  -j, --jobs <count>
  --dispatch-fuel <steps>
  --build-mode <mode>
  --build-target <arch> <os> <bits>
  --build-feature <name=true|false>
  --package-build-mode <identity=mode>
  --package-build-target <identity> <arch> <os> <bits>
  --package-build-feature <identity> <name=true|false>
  --comptime-intrinsic <operation=selector> (repeatable)

Use luna help bindings for compiler protocol binding overrides.
Targets describe build context, not cross-compiling backend selection.
Paths need not be UTF-8. Use -- before a source path beginning with a dash.
";

const HOST: &str = "
Host options (build, native tests, LLVM/assembly dumps):
  --opt-level 0|1|2|3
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
  --index-mut-protocol, --space-apply-protocol,
  --comptime-index-protocol,
  --ord-protocol, --eq-protocol, --comptime-ord-protocol,
  --comptime-eq-protocol, --list-pattern-protocol,
  --comptime-list-pattern-protocol, --stable-list-pattern-protocol,
  --list-pattern-endless-protocol, --stable-list-pattern-endless-protocol,
  --range-full-type, --range-from-type, --range-to-type,
  --range-to-inclusive-type, --range-type, --range-inclusive-type,
  --range-end-type, --range-pattern-protocol, --stable-range-pattern-protocol,
  --concat-protocol, --comptime-concat-protocol,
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
  --rem-protocol, --neg-protocol, --not-protocol,
  --add-assign-protocol, --sub-assign-protocol, --mul-assign-protocol,
  --div-assign-protocol, --rem-assign-protocol,
  --comptime-add-assign-protocol, --comptime-sub-assign-protocol,
  --comptime-mul-assign-protocol, --comptime-div-assign-protocol,
  --comptime-rem-assign-protocol
  --comptime-add-protocol, --comptime-sub-protocol, --comptime-mul-protocol,
  --comptime-div-protocol, --comptime-rem-protocol, --comptime-neg-protocol,
  --comptime-not-protocol <source-selector>
Selectors use dotted source paths. Availability depends on the selected
pipeline. Normal applications obtain bindings from --sysroot.
";

fn command_help(name: &str) -> Result<String, String> {
    if name == "lsp" {
        return Ok(anar::cli::help());
    }
    if name == "fmt" {
        return Ok(fmt::render_help());
    }
    let usage = match name {
        "check" => {
            "check <input.fl> [options]\n  Type-check through NIR and run flow/resource/move verification when\n  Copy/Drop protocols are bound (e.g., via --sysroot) without emitting\n  an output artifact."
        }
        "build" => {
            "build <input.fl> -o <path> [--entry <name>] [--emit executable|object|bitcode]\n  Entry defaults to main; output is required."
        }
        "test" => {
            "test <input.fl> [--engine native|reference] [--list] [--filter <text>]\n  --timeout-ms <ms> sets the native per-test deadline. --list only discovers\n  tests and cannot be combined with --engine or --timeout-ms."
        }
        "dump" => {
            "dump <input.fl> [--emit ast|hir|nir|iir|llvm|asm|attributes|merged-attributes]\n  Defaults to nir. --entry <name> (default main) applies to iir, llvm and asm."
        }
        "comptime" => {
            "comptime <input.fl> --entry <name> [--definition-fuel <steps>]\n  Invoke a comptime function and print its result.\n  --fuel includes source phase preparation and execution."
        }
        "interpret" => {
            "interpret <input.fl> [--entry <name>]\n  Reference-execute a runtime entry (default main) and print its value."
        }
        "analyze" => {
            "analyze <resources|text-regions> <input.fl> [--entry <name>]\n  Entry defaults to main. resources requires --copy-protocol; optional\n  --drop-protocol supplies cleanup planning. Analysis is not verification."
        }
        "packages" => {
            "packages <check|build|test|dump|comptime|interpret|analyze> [command options]\n  --package <id> <identity> <name> <entry> (repeatable)\n  --primary <id> [--dependency <requester> <alias> <provider>]\n  [--builtin <id>] [--builtin-impl-package <id>] [--with-inputs]\n  [--package-metadata-v1 <hex>]\n  No positional source path; actions and options match source commands."
        }
        "serve" => {
            "serve packages-v1 [--cache-entries <count>]\n  Read versioned package requests from stdin; write protocol responses to\n  stdout. The request wire format remains unchanged. Default cache size: 8."
        }
        "clean" => {
            "clean [--cache-dir <path>]\n  Remove cached .flpkg package snapshots from the cache directory\n  (defaults to LUNA_CACHE_DIR or the system cache directory)."
        }
        _ => return Err(format!("unknown command '{name}'")),
    };
    let mut text = format!("Usage: luna {usage}\n");
    if matches!(name, "serve" | "packages" | "analyze" | "clean") {
        return Ok(text);
    }
    if name != "check" {
        text.push_str("\n  -o, --output <path>        Write output to a file\n");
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
    if matches!(name, "build" | "test" | "dump") {
        text.push_str(HOST);
    }
    if matches!(name, "build" | "test" | "dump" | "interpret") {
        text.push_str(
            "\n  --inline-functions        Requires resource bindings; not test --list\n",
        );
    }
    if matches!(name, "build" | "dump") {
        text.push_str(
            "  --discard-result          Retire result silently; requires Copy/Drop bindings\n",
        );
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
        ["analyze", topic @ ("resources" | "text-regions")] => {
            let details = if *topic == "resources" {
                "Requires --copy-protocol <trait>; optional --drop-protocol <trait>."
            } else {
                "--inline-functions analyzes expanded bodies. Resource flags are not accepted."
            };
            Ok(format!(
                "Usage: luna analyze {topic} <input.fl> [options]\n  --entry <name> (default main)\n  --fuel <steps>\n  -o, --output <path>\n{details}\nAnalysis is not verification.\n{FRONTEND}"
            ))
        }
        ["packages", rest @ ..]
            if !rest.is_empty()
                && !matches!(
                    rest[0],
                    "packages" | "serve" | "bindings" | "fmt" | "lsp" | "clean"
                ) =>
        {
            let text = help(rest)?;
            Ok(format!("{}{PACKAGE_INPUTS}", text.replacen("Usage: luna ", "Usage: luna packages ", 1)
                .replace(" <input.fl>", "")
                .replace("Paths need not be UTF-8. Use -- before a source path beginning with a dash.",
                         "Package entry paths need not be UTF-8.")))
        }
        _ => Err(format!("unknown command path '{}'", path.join(" "))),
    }
}
