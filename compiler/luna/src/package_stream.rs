//! Versioned, bounded stdio framing for the resident `luna serve packages-v1`
//! pure-FCU package compiler stream.
//!
//! Wire protocol (`packages-v1`):
//! - Request: one LF-terminated line of space-separated hex-encoded native OS
//!   argument bytes (`-` encodes an empty argument). Frames are bounded to
//!   [`MAX_FRAME_BYTES`] (1 MiB) and [`MAX_ARGUMENTS`] (4096).
//! - Response: one LF-terminated S-expression line:
//!   `(package-response (version 1) (sequence N) (exit-code C) (reused B) (payload (string "...")))`
//! - Request parse/compilation failures return exit-code `2` / `1` without
//!   terminating the stream; transport write/flush failures terminate cleanly.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use flurry_hash::Sha256;

use crate::fcu_driver::{
    FlimgBuildContext, check_path_fcu_with_context, dump_ast_or_hir, dump_iir_path_fcu_with_options,
};
use crate::package_cache::IncrementalConfig;
use crate::packages::discover_sources_excluding;
use crate::pkg::sysroot::{SysrootContext, resolve_sysroot};

pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MAX_ARGUMENTS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamEmit {
    Check,
    Ast,
    Hir,
    Iir,
}

impl StreamEmit {
    fn tag(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Ast => "ast",
            Self::Hir => "hir",
            Self::Iir => "iir",
        }
    }
}

#[derive(Debug, Clone)]
struct PackageArg {
    id: u32,
    _version: String,
    _name: String,
    path: PathBuf,
}

#[derive(Debug, Clone)]
struct StreamRequest {
    entry: PathBuf,
    emit: StreamEmit,
    sysroot: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    jobs: Option<usize>,
    with_inputs: bool,
    extra_input_roots: Vec<PathBuf>,
}

/// Parse one decoded argument vector from `luna serve packages-v1`.
fn parse_stream_request(args: Vec<OsString>) -> Result<StreamRequest, String> {
    if args.is_empty() {
        return Err("empty package stream request".into());
    }
    let mut emit = StreamEmit::Check;
    let mut sysroot: Option<PathBuf> = None;
    let mut cache_dir: Option<PathBuf> = None;
    let mut jobs: Option<usize> = None;
    let mut with_inputs = false;
    let mut input: Option<PathBuf> = None;
    let mut packages: Vec<PackageArg> = Vec::new();
    let mut primary_id: Option<u32> = None;

    let mut i = 0;
    while i < args.len() {
        let arg_os = &args[i];
        let Some(arg) = arg_os.to_str() else {
            if input.is_some() {
                return Err("unexpected extra positional input".into());
            }
            input = Some(PathBuf::from(arg_os));
            i += 1;
            continue;
        };
        match arg {
            "check" if i == 0 => {
                emit = StreamEmit::Check;
                i += 1;
            }
            "dump" if i == 0 => {
                i += 1;
            }
            "--emit" => {
                let val = args
                    .get(i + 1)
                    .and_then(|s| s.to_str())
                    .ok_or("--emit requires one of: check, ast, hir, iir")?;
                emit = match val {
                    "check" => StreamEmit::Check,
                    "ast" => StreamEmit::Ast,
                    "hir" => StreamEmit::Hir,
                    "iir" => StreamEmit::Iir,
                    other => {
                        return Err(format!(
                            "unsupported package stream emit `{other}`; supported: check, ast, hir, iir"
                        ));
                    }
                };
                i += 2;
            }
            "--sysroot" => {
                let val = args
                    .get(i + 1)
                    .ok_or("--sysroot requires a directory path")?;
                sysroot = Some(PathBuf::from(val));
                i += 2;
            }
            "--cache-dir" => {
                let val = args
                    .get(i + 1)
                    .ok_or("--cache-dir requires a directory path")?;
                cache_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--jobs" | "-j" => {
                let val = args
                    .get(i + 1)
                    .and_then(|s| s.to_str())
                    .ok_or("--jobs requires a positive integer")?;
                let n: usize = val
                    .parse()
                    .map_err(|_| format!("invalid --jobs value `{val}`"))?;
                if n == 0 {
                    return Err("--jobs must be >= 1".into());
                }
                jobs = Some(n);
                i += 2;
            }
            "--with-inputs" => {
                with_inputs = true;
                i += 1;
            }
            "--package" => {
                if i + 4 >= args.len() {
                    return Err("--package requires <id> <version> <name> <path>".into());
                }
                let id_str = args[i + 1]
                    .to_str()
                    .ok_or("--package <id> must be an unsigned integer")?;
                let id: u32 = id_str
                    .parse()
                    .map_err(|_| format!("invalid --package id `{id_str}`"))?;
                let version = args[i + 2]
                    .to_str()
                    .ok_or("--package <version> must be UTF-8")?
                    .to_owned();
                let name = args[i + 3]
                    .to_str()
                    .ok_or("--package <name> must be UTF-8")?
                    .to_owned();
                let path = PathBuf::from(&args[i + 4]);
                packages.push(PackageArg {
                    id,
                    _version: version,
                    _name: name,
                    path,
                });
                i += 5;
            }
            "--primary" => {
                let val = args
                    .get(i + 1)
                    .and_then(|s| s.to_str())
                    .ok_or("--primary requires a package id")?;
                let id: u32 = val
                    .parse()
                    .map_err(|_| format!("invalid --primary id `{val}`"))?;
                primary_id = Some(id);
                i += 2;
            }
            "--dep" | "--dependency" => {
                if i + 3 >= args.len() {
                    return Err(format!("{arg} requires <requester> <alias> <provider>"));
                }
                i += 4;
            }
            "--output" | "-o" | "--run" | "--test" | "build" | "run" | "test" => {
                return Err(
                    "package stream supports check and AST/HIR/IIR inspection to replies only; execution actions and --output are not accepted"
                        .into(),
                );
            }
            "--" => {
                let next = args.get(i + 1).ok_or("missing input path after `--`")?;
                if input.is_some() {
                    return Err("unexpected extra positional input".into());
                }
                input = Some(PathBuf::from(next));
                if i + 2 < args.len() {
                    return Err("unexpected extra positional arguments after input".into());
                }
                break;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown package stream option `{flag}`"));
            }
            "" => {
                return Err("empty path argument in package stream request".into());
            }
            _ => {
                if input.is_some() {
                    return Err(format!("unexpected extra positional argument `{arg}`"));
                }
                input = Some(PathBuf::from(arg_os));
                i += 1;
            }
        }
    }

    let (entry, extra_input_roots) = if !packages.is_empty() {
        if input.is_some() {
            return Err("cannot combine positional input path with `--package`".into());
        }
        let target_id = primary_id.unwrap_or_else(|| packages.last().map_or(0, |p| p.id));
        let primary = packages
            .iter()
            .find(|p| p.id == target_id)
            .ok_or_else(|| format!("--primary package id `{target_id}` was not declared"))?;
        let extras = packages
            .iter()
            .filter(|p| p.id != target_id)
            .map(|p| p.path.clone())
            .collect();
        (primary.path.clone(), extras)
    } else {
        let path = input.ok_or("package stream request requires an input path or `--package`")?;
        (path, Vec::new())
    };

    Ok(StreamRequest {
        entry,
        emit,
        sysroot,
        cache_dir,
        jobs,
        with_inputs,
        extra_input_roots,
    })
}

/// One request per LF-terminated line. Each argument is hex-encoded native
/// bytes, separated by one ASCII space; `-` encodes an empty argument.
pub(crate) fn decode_frame(frame: &[u8]) -> Result<Vec<OsString>, String> {
    if frame.is_empty() {
        return Err("empty package stream request".into());
    }
    let mut arguments = Vec::new();
    for word in frame.split(|byte| *byte == b' ') {
        if arguments.len() == MAX_ARGUMENTS {
            return Err("too many package stream arguments".into());
        }
        let bytes = if word == b"-" {
            Vec::new()
        } else {
            if word.is_empty() || word.len() % 2 != 0 {
                return Err("invalid hexadecimal argument".into());
            }
            let digit = |value: u8| match value {
                b'0'..=b'9' => Some(value - b'0'),
                b'a'..=b'f' => Some(value - b'a' + 10),
                b'A'..=b'F' => Some(value - b'A' + 10),
                _ => None,
            };
            word.chunks_exact(2)
                .map(|pair| {
                    Ok(digit(pair[0]).ok_or("invalid hexadecimal argument")? * 16
                        + digit(pair[1]).ok_or("invalid hexadecimal argument")?)
                })
                .collect::<Result<Vec<_>, String>>()?
        };
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            arguments.push(OsString::from_vec(bytes));
        }
        #[cfg(not(unix))]
        {
            arguments.push(
                String::from_utf8(bytes)
                    .map_err(|_| "this platform requires UTF-8 stream arguments")?
                    .into(),
            );
        }
    }
    Ok(arguments)
}

/// Hex-encode a slice of arguments into a `packages-v1` request line (excluding trailing `\n`).
pub fn encode_frame(args: &[impl AsRef<std::ffi::OsStr>]) -> Vec<u8> {
    let mut out = Vec::new();
    for (idx, arg) in args.iter().enumerate() {
        if idx > 0 {
            out.push(b' ');
        }
        #[cfg(unix)]
        let bytes = {
            use std::os::unix::ffi::OsStrExt;
            arg.as_ref().as_bytes()
        };
        #[cfg(not(unix))]
        let bytes = arg.as_ref().to_string_lossy().into_owned().into_bytes();
        if bytes.is_empty() {
            out.push(b'-');
        } else {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            for &b in bytes.iter() {
                out.push(HEX[(b >> 4) as usize]);
                out.push(HEX[(b & 0x0f) as usize]);
            }
        }
    }
    out
}

/// Drains oversized records without allocating their full length, so the next
/// line remains an independent request. EOF may only terminate between frames.
fn read_frame(input: &mut impl BufRead) -> std::io::Result<Option<Result<Vec<u8>, String>>> {
    let mut result = Vec::new();
    let mut oversized = false;
    loop {
        let buffer = input.fill_buf()?;
        if buffer.is_empty() {
            return Ok(if result.is_empty() && !oversized {
                None
            } else {
                Some(Err("unterminated package stream request".into()))
            });
        }
        let newline = buffer.iter().position(|byte| *byte == b'\n');
        let count = newline.unwrap_or(buffer.len());
        if !oversized {
            if count > MAX_FRAME_BYTES - result.len() {
                oversized = true;
                result.clear();
            } else {
                result.extend_from_slice(&buffer[..count]);
            }
        }
        input.consume(count + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(Some(if oversized {
                Err("package stream request exceeds 1 MiB".into())
            } else {
                Ok(result)
            }));
        }
    }
}

/// Collect and hash all input files reachable from `entry` and any extra package roots.
pub(crate) fn fingerprint_inputs(
    entry: &Path,
    extra_roots: &[PathBuf],
    tag: &str,
    sysroot: Option<&Path>,
) -> Result<([u8; 32], Vec<PathBuf>), String> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut collect_root = |root: &Path| -> Result<(), String> {
        let norm = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        if norm.is_file() {
            files.push(norm);
        } else if norm.is_dir() {
            let (discovered, _) = discover_sources_excluding(&norm, &[])?;
            for rel in discovered {
                files.push(norm.join(rel));
            }
        } else {
            return Err(format!("input path '{}' does not exist", root.display()));
        }
        Ok(())
    };
    collect_root(entry)?;
    for extra in extra_roots {
        collect_root(extra)?;
    }
    files.sort();
    files.dedup();

    let mut hasher = Sha256::new();
    hasher.update(b"flurry:serve-v1:");
    hasher.update(tag.as_bytes());
    hasher.update(b"\0");
    if let Some(sr) = sysroot {
        hasher.update(sr.to_string_lossy().as_bytes());
    }
    hasher.update(b"\0");
    for f in &files {
        let bytes =
            fs::read(f).map_err(|e| format!("failed to read input '{}': {e}", f.display()))?;
        hasher.update(f.to_string_lossy().as_bytes());
        hasher.update(b"\0");
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok((hasher.finalize(), files))
}

#[derive(Clone)]
struct CachedEntry {
    fingerprint: [u8; 32],
    exit_code: u8,
    artifact: Arc<String>,
    inputs_sexpr: Arc<String>,
}

/// Bounded in-memory LRU compilation cache keyed by content-addressed SHA-256
/// input fingerprints.
struct StreamCache {
    capacity: usize,
    entries: VecDeque<CachedEntry>,
}

impl StreamCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: VecDeque::with_capacity(capacity.min(64)),
        }
    }

    fn get(&mut self, fingerprint: &[u8; 32]) -> Option<CachedEntry> {
        if self.capacity == 0 {
            return None;
        }
        let pos = self
            .entries
            .iter()
            .position(|e| &e.fingerprint == fingerprint)?;
        let entry = self.entries.remove(pos)?;
        self.entries.push_front(entry.clone());
        Some(entry)
    }

    fn insert(&mut self, entry: CachedEntry) {
        if self.capacity == 0 {
            return;
        }
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.fingerprint == entry.fingerprint)
        {
            self.entries.remove(pos);
        }
        while self.entries.len() >= self.capacity {
            self.entries.pop_back();
        }
        self.entries.push_front(entry);
    }
}

struct EscapedSexpr<'a>(&'a str);

impl std::fmt::Display for EscapedSexpr<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fcu::write_escaped_sexpr_str(f, self.0)
    }
}

fn format_inputs_sexpr(files: &[PathBuf]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("(inputs");
    for f in files {
        let s = f.to_string_lossy();
        let _ = write!(out, " (file {})", EscapedSexpr(&s));
    }
    out.push(')');
    out
}

fn execute_request(req: &StreamRequest, cache: &mut StreamCache) -> (u8, bool, String) {
    let start_dir = if req.entry.is_dir() {
        Some(req.entry.as_path())
    } else {
        req.entry.parent()
    };
    let resolved_sysroot = match req.emit {
        StreamEmit::Ast | StreamEmit::Hir => req.sysroot.clone(),
        StreamEmit::Check | StreamEmit::Iir => {
            match resolve_sysroot(
                req.sysroot.as_deref(),
                false,
                SysrootContext::Package,
                start_dir,
            ) {
                Ok(Some(sr)) => Some(sr),
                Ok(None) => {
                    return (
                        1,
                        false,
                        "cannot locate Flurry sysroot; pass `--sysroot <dir>` or set LUNA_SYSROOT"
                            .into(),
                    );
                }
                Err(e) => return (1, false, e),
            }
        }
    };

    let (fp, files) = match fingerprint_inputs(
        &req.entry,
        &req.extra_input_roots,
        req.emit.tag(),
        resolved_sysroot.as_deref(),
    ) {
        Ok(res) => res,
        Err(e) => return (1, false, e),
    };

    if let Some(hit) = cache.get(&fp) {
        let payload = if req.with_inputs && hit.exit_code == 0 {
            format!(
                "(compilation-result (version 1) (result {}) {})",
                hit.artifact, hit.inputs_sexpr
            )
        } else {
            (*hit.artifact).clone()
        };
        return (hit.exit_code, true, payload);
    }

    let cache_dir = req
        .cache_dir
        .clone()
        .unwrap_or_else(|| IncrementalConfig::default().effective_cache_dir());
    let jobs = req
        .jobs
        .unwrap_or_else(|| IncrementalConfig::default().effective_jobs());

    let (exit_code, artifact) = match req.emit {
        StreamEmit::Ast => match dump_ast_or_hir(&req.entry, true) {
            Ok(s) => (0, s),
            Err(e) => (1, e),
        },
        StreamEmit::Hir => match dump_ast_or_hir(&req.entry, false) {
            Ok(s) => (0, s),
            Err(e) => (1, e),
        },
        StreamEmit::Check => {
            let sysroot = resolved_sysroot.as_deref().unwrap();
            let build_ctx = FlimgBuildContext::default();
            match check_path_fcu_with_context(
                &req.entry, sysroot, &cache_dir, jobs, None, &build_ctx,
            ) {
                Ok(report) if !report.has_errors() => (
                    0,
                    format!(
                        "(fcu-check (version 1) (status ok) (package {:?}) (units {}) (fast-hits {}))",
                        report.primary_package, report.total_units_executed, report.total_fast_hits
                    ),
                ),
                Ok(report) => {
                    let msg = if report.diagnostics.is_empty() {
                        "compilation failed".to_owned()
                    } else {
                        report.diagnostics.join("")
                    };
                    (1, msg)
                }
                Err(e) => (1, e),
            }
        }
        StreamEmit::Iir => {
            let sysroot = resolved_sysroot.as_deref().unwrap();
            let build_ctx = FlimgBuildContext::default();
            match dump_iir_path_fcu_with_options(
                &req.entry, sysroot, &cache_dir, jobs, None, &build_ctx,
            ) {
                Ok(s) => (0, s),
                Err(e) => (1, e),
            }
        }
    };

    let inputs_sexpr = Arc::new(format_inputs_sexpr(&files));
    let artifact_arc = Arc::new(artifact);
    if exit_code == 0 {
        cache.insert(CachedEntry {
            fingerprint: fp,
            exit_code,
            artifact: Arc::clone(&artifact_arc),
            inputs_sexpr: Arc::clone(&inputs_sexpr),
        });
    }

    let payload = if req.with_inputs && exit_code == 0 {
        format!(
            "(compilation-result (version 1) (result {}) {})",
            artifact_arc, inputs_sexpr
        )
    } else {
        (*artifact_arc).clone()
    };
    (exit_code, false, payload)
}

/// Serve bounded `packages-v1` requests from `input` and write single-line
/// S-expression replies to `output`, keeping an in-memory LRU cache of size
/// `capacity` across requests.
pub fn serve(
    input: &mut impl BufRead,
    output: &mut impl Write,
    capacity: usize,
) -> Result<(), String> {
    let mut cache = StreamCache::new(capacity);
    let mut sequence = 0u64;
    while let Some(frame) = read_frame(input).map_err(|error| error.to_string())? {
        sequence = sequence
            .checked_add(1)
            .ok_or("package stream sequence exhausted")?;
        let parsed = frame
            .and_then(|raw| decode_frame(&raw))
            .and_then(parse_stream_request);
        let (code, reused, payload) = match parsed {
            Err(error) => (2, false, error),
            Ok(req) => execute_request(&req, &mut cache),
        };
        writeln!(
            output,
            "(package-response (version 1) (sequence {sequence}) (exit-code {code}) (reused {reused}) (payload (string {})))",
            EscapedSexpr(&payload)
        )
        .map_err(|error| error.to_string())?;
        output.flush().map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    #[test]
    fn frame_limits_drain_and_preserve_following_records() {
        let mut bytes = vec![b'a'; MAX_FRAME_BYTES + 17];
        bytes.extend_from_slice(b"\nzz\n-\n00");
        let mut output = Vec::new();
        serve(
            &mut BufReader::with_capacity(7, Cursor::new(bytes)),
            &mut output,
            1,
        )
        .unwrap();
        let output = String::from_utf8(output).unwrap();
        let lines: Vec<_> = output.lines().collect();
        assert_eq!(lines.len(), 4);
        for (index, line) in lines.iter().enumerate() {
            assert!(line.contains(&format!("(sequence {})", index + 1)));
            assert!(line.contains("(exit-code 2)"));
        }
        assert!(lines[0].contains("exceeds 1 MiB"));
        assert!(lines[1].contains("invalid hexadecimal"));
        assert!(lines[3].contains("unterminated"));
    }

    #[test]
    fn argument_encoding_is_strict_and_bounded() {
        assert_eq!(
            decode_frame(b"61622063 -").unwrap(),
            vec![OsString::from("ab c"), OsString::new()]
        );
        for invalid in [b"".as_slice(), b"6", b"gg", b"61  62", b"61\r"] {
            assert!(decode_frame(invalid).is_err());
        }
        assert!(decode_frame("61 ".repeat(MAX_ARGUMENTS).trim_end().as_bytes()).is_ok());
        assert!(decode_frame("61 ".repeat(MAX_ARGUMENTS + 1).trim_end().as_bytes()).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            assert_eq!(decode_frame(b"61ff62").unwrap()[0].as_bytes(), b"a\xffb");
        }
    }

    #[test]
    fn response_write_failure_stops_inside_payload_before_reading_next_frame() {
        struct Limited {
            bytes: Vec<u8>,
            limit: usize,
        }
        impl Write for Limited {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if self.bytes.len() == self.limit {
                    return Err(std::io::Error::other("closed payload transport"));
                }
                let count = bytes.len().min(self.limit - self.bytes.len());
                self.bytes.extend_from_slice(&bytes[..count]);
                Ok(count)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let prefix = "(package-response (version 1) (sequence 1) (exit-code 2) (reused false) (payload (string \"";
        let mut output = Limited {
            bytes: vec![],
            limit: prefix.len() + 7,
        };
        let mut input = Cursor::new(b"zz\nzz\n");
        let error = serve(&mut input, &mut output, 1).unwrap_err();
        assert!(error.contains("closed payload transport"), "{error}");
        assert_eq!(output.bytes, format!("{prefix}invalid").as_bytes());
        assert_eq!(input.position(), 3);
    }

    #[test]
    fn response_flush_failure_terminates_transport() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::Error::other("closed transport"))
            }
        }
        let mut input = Cursor::new(b"zz\nzz\n");
        assert!(
            serve(&mut input, &mut Broken, 1)
                .unwrap_err()
                .contains("closed transport")
        );
        assert_eq!(input.position(), 3);
    }

    #[test]
    fn ast_and_hir_requests_reuse_lru_cache_and_invalidate_on_edit() {
        let dir = std::env::temp_dir().join(format!("luna_pkg_stream_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("main.fl");
        fs::write(&src, "pub fn answer() -> i32 { 42i32 }\n").unwrap();

        let line1 = encode_frame(&["--emit", "ast", "--with-inputs", src.to_str().unwrap()]);
        let mut stream = Vec::new();
        stream.extend_from_slice(&line1);
        stream.push(b'\n');
        stream.extend_from_slice(&line1);
        stream.push(b'\n');

        let mut out = Vec::new();
        serve(&mut Cursor::new(stream), &mut out, 4).unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("(exit-code 0)"), "{}", lines[0]);
        assert!(lines[0].contains("(reused false)"), "{}", lines[0]);
        assert!(
            lines[0].contains("(compilation-result (version 1)"),
            "{}",
            lines[0]
        );
        assert!(lines[1].contains("(exit-code 0)"), "{}", lines[1]);
        assert!(lines[1].contains("(reused true)"), "{}", lines[1]);

        // Editing the file changes the SHA-256 fingerprint, forcing a fresh compile.
        fs::write(&src, "pub fn answer() -> i32 { 99i32 }\n").unwrap();
        let mut out2 = Vec::new();
        let mut stream2 = Vec::new();
        stream2.extend_from_slice(&line1);
        stream2.push(b'\n');
        let mut cache = StreamCache::new(4);
        let req = parse_stream_request(decode_frame(&line1).unwrap()).unwrap();
        let (c1, r1, _) = execute_request(&req, &mut cache);
        assert_eq!((c1, r1), (0, false));
        let (c2, r2, _) = execute_request(&req, &mut cache);
        assert_eq!((c2, r2), (0, true));
        fs::write(&src, "pub fn answer() -> i32 { 100i32 }\n").unwrap();
        let (c3, r3, _) = execute_request(&req, &mut cache);
        assert_eq!((c3, r3), (0, false));
        let _ = serve(&mut Cursor::new(stream2), &mut out2, 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
