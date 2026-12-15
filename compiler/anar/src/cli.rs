//! The in-process `luna lsp` entrypoint. Stdout belongs to JSON-RPC in server mode.
use crate::{ANAR_VERSION, LanguageServer, SemanticProvider, WorkspaceAnalyzer};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

pub fn help() -> String {
    format!(
        "\
Usage: luna lsp [options]
Language Server for Flurry with full FCU semantic diagnostics (luna {ANAR_VERSION})

  --stdio                  Communicate over standard input/output (default)
  --sysroot <DIR>          Explicit Flurry library directory
  --cache-dir <DIR>        Explicit `.flimg` / artifact cache directory
  --jobs <N>               Worker threads for FCU elaboration (default: 4)
  --check <PATH>           One-shot LSP diagnostics (syntax, resolve, HIR, and FCU type/effect/verify)
  --ignore-resolve-errors  Suppress name-resolution diagnostics (E4xxx)
  -h, --help               Print help
  -V, --version            Print version

--check and --stdio are separate modes.
Path arguments need not be UTF-8.\n"
    )
}

/// CLI-supplied runtime configuration passed to a [`SemanticProvider`] factory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LspProviderConfig {
    pub cache_dir: Option<PathBuf>,
    pub jobs: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
enum Request {
    Help,
    Version,
    Serve {
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
        jobs: Option<usize>,
        ignore_resolve_errors: bool,
    },
    Check {
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
        jobs: Option<usize>,
        target: PathBuf,
        ignore_resolve_errors: bool,
    },
}

fn parse(args: Vec<OsString>) -> Result<Request, String> {
    let mut sysroot = None;
    let mut cache_dir = None;
    let mut jobs = None;
    let mut target = None;
    let mut stdio = false;
    let mut ignore_resolve_errors = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--stdio") => {
                if stdio {
                    return Err("--stdio may only be specified once".into());
                }
                stdio = true;
            }
            Some("--ignore-resolve-errors") => {
                ignore_resolve_errors = true;
            }
            Some(flag @ ("--sysroot" | "--cache-dir" | "--check")) => {
                let value = args
                    .next()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| format!("{flag} requires a path"))?;
                let slot = match flag {
                    "--sysroot" => &mut sysroot,
                    "--cache-dir" => &mut cache_dir,
                    _ => &mut target,
                };
                if slot.replace(PathBuf::from(value)).is_some() {
                    return Err(format!("{flag} may only be specified once"));
                }
            }
            Some(flag @ ("--jobs" | "-j")) => {
                let value = args
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| format!("{flag} requires a positive integer"))?;
                let parsed = value
                    .parse::<usize>()
                    .map_err(|_| format!("invalid {flag} value `{value}`"))?;
                if parsed == 0 {
                    return Err("--jobs must be >= 1".into());
                }
                if jobs.replace(parsed).is_some() {
                    return Err("--jobs may only be specified once".into());
                }
            }
            Some(value) if value.starts_with("--sysroot=") => {
                let value = &value["--sysroot=".len()..];
                if value.is_empty() {
                    return Err("--sysroot requires a path".into());
                }
                if sysroot.replace(PathBuf::from(value)).is_some() {
                    return Err("--sysroot may only be specified once".into());
                }
            }
            Some(value) if value.starts_with("--cache-dir=") => {
                let value = &value["--cache-dir=".len()..];
                if value.is_empty() {
                    return Err("--cache-dir requires a path".into());
                }
                if cache_dir.replace(PathBuf::from(value)).is_some() {
                    return Err("--cache-dir may only be specified once".into());
                }
            }
            Some("-h" | "--help") => return Ok(Request::Help),
            Some("-V" | "--version") => return Ok(Request::Version),
            _ => return Err(format!("unrecognized option {arg:?} (try luna lsp --help)")),
        }
    }
    match target {
        Some(_) if stdio => Err("--check cannot be combined with --stdio".into()),
        Some(target) => Ok(Request::Check {
            sysroot,
            cache_dir,
            jobs,
            target,
            ignore_resolve_errors,
        }),
        None => Ok(Request::Serve {
            sysroot,
            cache_dir,
            jobs,
            ignore_resolve_errors,
        }),
    }
}

pub fn run(args: Vec<OsString>) -> ExitCode {
    run_with_provider(args, None)
}

pub fn run_with_provider(
    args: Vec<OsString>,
    provider: Option<Arc<dyn SemanticProvider>>,
) -> ExitCode {
    run_with_provider_factory(args, move |_cfg| provider.clone())
}

pub fn run_with_provider_factory<F>(args: Vec<OsString>, make_provider: F) -> ExitCode
where
    F: FnOnce(&LspProviderConfig) -> Option<Arc<dyn SemanticProvider>>,
{
    let request = match parse(args) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("luna lsp: {error}");
            return ExitCode::from(2);
        }
    };
    match request {
        Request::Help => {
            print!("{}", help());
            ExitCode::SUCCESS
        }
        Request::Version => {
            println!("luna lsp {ANAR_VERSION}");
            ExitCode::SUCCESS
        }
        Request::Check {
            sysroot,
            cache_dir,
            jobs,
            target,
            ignore_resolve_errors,
        } => {
            let cfg = LspProviderConfig { cache_dir, jobs };
            check(sysroot, target, ignore_resolve_errors, make_provider(&cfg))
        }
        Request::Serve {
            sysroot,
            cache_dir,
            jobs,
            ignore_resolve_errors,
        } => {
            let cfg = LspProviderConfig { cache_dir, jobs };
            match LanguageServer::new(sysroot)
                .with_semantic_provider(make_provider(&cfg))
                .with_ignore_name_resolution_errors(ignore_resolve_errors)
                .run_stdio()
            {
                Ok(0) => ExitCode::SUCCESS,
                Ok(_) => ExitCode::FAILURE,
                Err(error) => {
                    eprintln!("luna lsp: fatal I/O error: {error}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn check(
    sysroot: Option<PathBuf>,
    target: PathBuf,
    ignore_resolve_errors: bool,
    provider: Option<Arc<dyn SemanticProvider>>,
) -> ExitCode {
    if let Err(error) = std::fs::read_to_string(&target) {
        eprintln!("luna lsp: cannot read {}: {error}", target.display());
        return ExitCode::FAILURE;
    }
    let mut analyzer = WorkspaceAnalyzer::new(sysroot).with_semantic_provider(provider);
    analyzer.set_ignore_name_resolution_errors(ignore_resolve_errors);
    let snapshot = analyzer.ensure_snapshot(&target).clone();
    let mut errors = false;
    let mut files: Vec<_> = snapshot.diagnostics.keys().collect();
    files.sort();
    for file in files {
        let filtered = analyzer.filter_diagnostics(&snapshot.diagnostics[file]);
        for diagnostic in &filtered {
            let is_error = diagnostic.severity == crate::analysis::lsp_severity::ERROR;
            errors |= is_error;
            eprintln!(
                "{}:{}:{}: {}{}: {}",
                file.display(),
                diagnostic.range.start.line + 1,
                diagnostic.range.start.character + 1,
                if is_error { "error" } else { "warning" },
                diagnostic
                    .code
                    .as_ref()
                    .map(|code| format!("[{code}]"))
                    .unwrap_or_default(),
                diagnostic.message
            );
        }
    }
    if errors {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_and_options_do_not_mix_protocol_output_with_batch_diagnostics() {
        let parse = |args: &[&str]| super::parse(args.iter().map(OsString::from).collect());
        assert_eq!(
            parse(&[]).unwrap(),
            Request::Serve {
                sysroot: None,
                cache_dir: None,
                jobs: None,
                ignore_resolve_errors: false,
            }
        );
        assert_eq!(
            parse(&[
                "--stdio",
                "--sysroot",
                "library",
                "--cache-dir",
                "cache",
                "--jobs",
                "2",
                "--ignore-resolve-errors",
            ])
            .unwrap(),
            Request::Serve {
                sysroot: Some("library".into()),
                cache_dir: Some("cache".into()),
                jobs: Some(2),
                ignore_resolve_errors: true,
            }
        );
        assert_eq!(
            parse(&["--check", "file.fl", "--sysroot=library", "--cache-dir=c"]).unwrap(),
            Request::Check {
                sysroot: Some("library".into()),
                cache_dir: Some("c".into()),
                jobs: None,
                target: "file.fl".into(),
                ignore_resolve_errors: false,
            }
        );
        for args in [
            vec!["--sysroot"],
            vec!["--cache-dir"],
            vec!["--cache-dir="],
            vec!["--jobs"],
            vec!["--jobs", "0"],
            vec!["--check"],
            vec!["--sysroot="],
            vec!["--stdio", "--check", "file.fl"],
            vec!["--stdio", "--stdio"],
            vec!["--sysroot=a", "--sysroot", "b"],
            vec!["--unknown"],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn path_arguments_preserve_non_utf8_bytes() {
        use std::os::unix::ffi::OsStringExt;
        let path = OsString::from_vec(b"library-\xff".to_vec());
        assert_eq!(
            parse(vec!["--sysroot".into(), path.clone()]).unwrap(),
            Request::Serve {
                sysroot: Some(path.into()),
                cache_dir: None,
                jobs: None,
                ignore_resolve_errors: false,
            }
        );
    }
}
