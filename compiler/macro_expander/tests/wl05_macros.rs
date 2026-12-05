use macro_expander::{
    ExpansionContext, ExpansionMap, MacroBudget, MacroErrorKind, MacroId, MacroRegistry,
    expand_source_file, expand_source_file_with_context, scan_referenced_macro_roots,
    template::expand_template_macro_once, tokens_to_macro_tokens,
};
use rustc_span::source_map::FilePathMapping;
use rustc_span::{FileName, RealFileName, SourceMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEMP_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("flurry_wl05_{prefix}_{pid}_{seq}"));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn expand_custom(
    filename: &str,
    source: &str,
) -> Result<macro_expander::ExpandedFile, macro_expander::MacroError> {
    let sm = SourceMap::new(FilePathMapping::empty());
    let sf = sm.new_source_file(FileName::Custom(filename.into()), source.into());
    let mut budget = MacroBudget::default();
    let (expanded, lex_errors) = expand_source_file(&sm, &sf, &mut budget)?;
    assert!(
        lex_errors.is_empty(),
        "unexpected lex errors: {lex_errors:?}"
    );
    Ok(expanded)
}

fn expand_real_file(
    file_path: PathBuf,
    source: &str,
    budget: &mut MacroBudget,
) -> Result<macro_expander::ExpandedFile, macro_expander::MacroError> {
    let sm = SourceMap::new(FilePathMapping::empty());
    let sf = sm.new_source_file(
        FileName::Real(RealFileName::LocalPath(file_path)),
        source.into(),
    );
    let registry = MacroRegistry::with_builtins();
    let mut ctx = ExpansionContext::with_registry(&registry);
    let (expanded, lex_errors) = expand_source_file_with_context(&sm, &sf, &mut ctx, budget)?;
    assert!(
        lex_errors.is_empty(),
        "unexpected lex errors: {lex_errors:?}"
    );
    Ok(expanded)
}

#[test]
fn registry_registers_all_nine_builtin_macros_with_sexpr_display() {
    let reg = MacroRegistry::with_builtins();
    let expected = [
        (
            ["builtin", "str", "raw"].as_slice(),
            MacroId::BUILTIN_RAW_STR,
            "builtin-raw-str",
        ),
        (
            ["builtin", "str", "raw_aligned"].as_slice(),
            MacroId::BUILTIN_RAW_STR_ALIGNED,
            "builtin-raw-str-aligned",
        ),
        (
            ["builtin", "include_str"].as_slice(),
            MacroId::BUILTIN_INCLUDE_STR,
            "builtin-include-str",
        ),
        (
            ["builtin", "include_bytes"].as_slice(),
            MacroId::BUILTIN_INCLUDE_BYTES,
            "builtin-include-bytes",
        ),
        (
            ["builtin", "env"].as_slice(),
            MacroId::BUILTIN_ENV,
            "builtin-env",
        ),
        (
            ["builtin", "line"].as_slice(),
            MacroId::BUILTIN_LINE,
            "builtin-line",
        ),
        (
            ["builtin", "file"].as_slice(),
            MacroId::BUILTIN_FILE,
            "builtin-file",
        ),
        (
            ["builtin", "stringify"].as_slice(),
            MacroId::BUILTIN_STRINGIFY,
            "builtin-stringify",
        ),
        (
            ["builtin", "concat_idents"].as_slice(),
            MacroId::BUILTIN_CONCAT_IDENTS,
            "builtin-concat-idents",
        ),
    ];
    for (path, id, mode_str) in expected {
        let segs: Vec<String> = path.iter().map(|s| (*s).to_string()).collect();
        let desc = reg
            .lookup_path(&segs)
            .unwrap_or_else(|| panic!("missing builtin macro {path:?}"));
        assert_eq!(desc.id, id);
        assert_eq!(desc.mode.as_str(), mode_str);
    }
    let sexpr = reg.to_string();
    assert!(sexpr.starts_with("(macro-registry "));
    assert!(sexpr.contains("builtin-include-str"));
    assert!(sexpr.contains("builtin-concat-idents"));
}

#[test]
fn scan_referenced_macro_roots_treats_all_nine_builtins_as_builtin() {
    let src = r#"
@use builtin.*;
@use builtin.str.*;
let r = @raw { hello };
let a = @raw_aligned {
    hi
};
let s = @stringify(1 + 2);
let l = @line();
let f = @file();
let e = @env("HOME", .default = "fallback");
fn @concat_idents(foo, _, bar)() -> i32 { 0 }
let t = @builtin.include_str("x.txt");
let b = @builtin.include_bytes("x.bin");
"#;
    let refs = scan_referenced_macro_roots(src);
    assert!(
        !refs.has_non_builtin_macros,
        "all 9 builtins must be classified as built-in: {refs:?}"
    );
    assert!(refs.roots.is_empty(), "{refs:?}");
}

#[test]
fn builtin_stringify_concat_idents_line_and_file_expand_cleanly() {
    let src = "\
const S1 = @builtin.stringify(x + 2 * y);
const S2 = @builtin.stringify();
const F = @builtin.file();
const L = @builtin.line();
define report_line() { @builtin.line() }
const L_MACRO = $report_line();
fn @builtin.concat_idents(get, _, .value, 42, \"_ok\")() -> i32 { 7 }
";
    let expanded = expand_custom("pkg/src/demo.fl", src).unwrap();
    assert!(expanded.expanded);
    let text = expanded.source_text.as_deref().unwrap();
    assert!(text.contains("\"x + 2 * y\""), "{text}");
    assert!(text.contains("const S2 = \"\";"), "{text}");
    assert!(text.contains("const F = \"pkg/src/demo.fl\";"), "{text}");
    assert!(text.contains("const L = 4usize;"), "{text}");
    // Call site of `$report_line()` is line 6 (transparent macro attribution).
    assert!(text.contains("const L_MACRO = 6usize;"), "{text}");
    assert!(text.contains("fn get_value42_ok() -> i32"), "{text}");
}

#[test]
fn builtin_concat_idents_and_line_file_reject_invalid_inputs() {
    let kw_err = expand_custom("bad.fl", "let x = @builtin.concat_idents(f, n);").unwrap_err();
    assert_eq!(kw_err.kind, MacroErrorKind::InvalidMacroOutput, "{kw_err}");

    let digit_err = expand_custom("bad.fl", "let x = @builtin.concat_idents(9, abc);").unwrap_err();
    assert_eq!(
        digit_err.kind,
        MacroErrorKind::InvalidMacroOutput,
        "{digit_err}"
    );

    let empty_err = expand_custom("bad.fl", "let x = @builtin.concat_idents();").unwrap_err();
    assert_eq!(
        empty_err.kind,
        MacroErrorKind::AstInputParseError,
        "{empty_err}"
    );

    let line_err = expand_custom("bad.fl", "let x = @builtin.line(1);").unwrap_err();
    assert_eq!(
        line_err.kind,
        MacroErrorKind::AstInputParseError,
        "{line_err}"
    );

    let file_err = expand_custom("bad.fl", "let x = @builtin.file(\"a\");").unwrap_err();
    assert_eq!(
        file_err.kind,
        MacroErrorKind::AstInputParseError,
        "{file_err}"
    );
}

#[test]
fn builtin_env_supports_set_default_null_and_rejects_missing() {
    // Use `PATH` which is reliably set in Linux environments, plus guaranteed-unset name.
    let unset = "FLURRY_WL05_GUARANTEED_UNSET_ENV_VAR_987654321";
    let src = format!(
        r#"
const HAS_PATH = @builtin.env("PATH");
const FALLBACK = @builtin.env("{unset}", .default = "default_value");
const OPT_MISSING = @builtin.env("{unset}", .default = null);
"#
    );
    let expanded = expand_custom("env_test.fl", &src).unwrap();
    let text = expanded.source_text.as_deref().unwrap();
    assert!(
        text.contains("const FALLBACK = \"default_value\";"),
        "{text}"
    );
    assert!(text.contains("const OPT_MISSING = null;"), "{text}");
    assert!(text.contains("const HAS_PATH = \""), "{text}");

    let missing_err = expand_custom(
        "env_missing.fl",
        &format!("const X = @builtin.env(\"{unset}\");"),
    )
    .unwrap_err();
    assert_eq!(
        missing_err.kind,
        MacroErrorKind::HandlerExecutionError,
        "{missing_err}"
    );
    assert!(missing_err.message.contains(unset), "{missing_err}");
}

#[test]
fn builtin_include_str_and_include_bytes_enforce_sandbox_and_utf8() {
    let dir = TempDirGuard::new("include");
    let outside = TempDirGuard::new("outside");
    let sub = dir.path.join("assets");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("hello.txt"), "hello\nworld").unwrap();
    std::fs::write(sub.join("data.bin"), [0u8, 65u8, 255u8]).unwrap();
    std::fs::write(sub.join("empty.bin"), []).unwrap();
    std::fs::write(sub.join("bad_utf8.bin"), [0xFFu8, 0xFEu8]).unwrap();
    std::fs::write(outside.path.join("secret.txt"), "top-secret").unwrap();

    #[cfg(unix)]
    {
        let link_path = sub.join("escape_link.txt");
        std::os::unix::fs::symlink(outside.path.join("secret.txt"), &link_path).unwrap();
    }

    let main_file = dir.path.join("main.fl");
    let ok_src = r#"
const GREETING = @builtin.include_str("assets/hello.txt");
const BYTES = @builtin.include_bytes("assets/data.bin");
const EMPTY = @builtin.include_bytes("assets/empty.bin");
"#;
    let expanded =
        expand_real_file(main_file.clone(), ok_src, &mut MacroBudget::default()).unwrap();
    let text = expanded.source_text.as_deref().unwrap();
    assert!(
        text.contains("const GREETING = \"hello\\nworld\";"),
        "{text}"
    );
    assert!(text.contains("const BYTES = [0u8, 65u8, 255u8];"), "{text}");
    assert!(text.contains("const EMPTY = [];"), "{text}");

    // Path traversal, absolute path, symlink escape, invalid UTF-8, and budget overflow must fail.
    let err_parent = expand_real_file(
        main_file.clone(),
        "const X = @builtin.include_str(\"../secret.txt\");",
        &mut MacroBudget::default(),
    )
    .unwrap_err();
    assert_eq!(err_parent.kind, MacroErrorKind::HandlerExecutionError);
    assert!(
        err_parent.message.contains("path violation"),
        "{err_parent}"
    );

    let err_abs = expand_real_file(
        main_file.clone(),
        "const X = @builtin.include_str(\"/etc/passwd\");",
        &mut MacroBudget::default(),
    )
    .unwrap_err();
    assert_eq!(err_abs.kind, MacroErrorKind::HandlerExecutionError);
    assert!(err_abs.message.contains("absolute path"), "{err_abs}");

    #[cfg(unix)]
    {
        let err_symlink = expand_real_file(
            main_file.clone(),
            "const X = @builtin.include_str(\"assets/escape_link.txt\");",
            &mut MacroBudget::default(),
        )
        .unwrap_err();
        assert_eq!(err_symlink.kind, MacroErrorKind::HandlerExecutionError);
        assert!(
            err_symlink
                .message
                .contains("escapes the source directory sandbox"),
            "{err_symlink}"
        );
    }

    let err_utf8 = expand_real_file(
        main_file.clone(),
        "const X = @builtin.include_str(\"assets/bad_utf8.bin\");",
        &mut MacroBudget::default(),
    )
    .unwrap_err();
    assert_eq!(err_utf8.kind, MacroErrorKind::HandlerExecutionError);
    assert!(err_utf8.message.contains("UTF-8"), "{err_utf8}");

    let mut tiny_budget = MacroBudget {
        max_tokens: 4,
        ..Default::default()
    };
    let err_budget = expand_real_file(
        main_file,
        "const B = @builtin.include_bytes(\"assets/data.bin\");",
        &mut tiny_budget,
    )
    .unwrap_err();
    assert_eq!(
        err_budget.kind,
        MacroErrorKind::BudgetExhausted,
        "{err_budget}"
    );
}

#[test]
fn define_template_nested_scope_isolation_and_single_step_expansion() {
    // A `define` emitted inside a template expansion works locally via `$$inner()`
    // and must not leak into outer file scope.
    let ok_local_src = r#"
define outer() {
    define inner() { 99 }
    $$inner()
}
let ok = $outer();
"#;
    let expanded = expand_custom("hygiene_ok.fl", ok_local_src).unwrap();
    let ok_text = expanded.source_text.as_deref().unwrap();
    assert!(ok_text.contains("let ok = 99;"), "{ok_text}");

    let leaking_src = r#"
define outer() {
    define inner() { 99 }
    $$inner()
}
let ok = $outer();
let leak = $inner();
"#;
    let err = expand_custom("hygiene.fl", leaking_src).unwrap_err();
    assert_eq!(err.kind, MacroErrorKind::UndefinedTemplateMacro, "{err}");
    assert!(err.message.contains("$inner"), "{err}");

    // Single-step expansion expands `$outer(5)` to `$inner(5)` without recursively expanding `$inner`.
    let step_src = r#"
define inner(x) { $x + 1 }
define outer(y) { $inner($y) }
let z = $outer(5);
"#;
    let (tokens, _, lex_errors) = lex::lex(step_src, rustc_span::BytePos(0));
    assert!(lex_errors.is_empty());
    let macro_tokens = tokens_to_macro_tokens(&tokens, step_src, rustc_span::BytePos(0));
    let mut provenance = ExpansionMap::new();
    let mut budget = MacroBudget::default();
    let (once, expanded_any) =
        expand_template_macro_once(&macro_tokens, &mut provenance, &mut budget).unwrap();
    assert!(expanded_any);
    let rendered: String = once
        .iter()
        .map(|t| t.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(rendered.contains("$ inner ( 5 )"), "{rendered}");
    assert_eq!(provenance.len(), 1);
}

#[test]
fn define_template_composes_with_builtin_concat_idents_and_stringify() {
    let src = r#"
define getter(name, val) {
    fn @builtin.concat_idents(get_, $name)() -> str {
        @builtin.stringify($name = $val)
    }
}
$getter(port, 8080)
"#;
    let expanded = expand_custom("compose.fl", src).unwrap();
    let text = expanded.source_text.as_deref().unwrap();
    assert!(text.contains("fn get_port() -> str"), "{text}");
    assert!(text.contains("\"port = 8080\""), "{text}");
}
