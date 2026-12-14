//! Wave 1F (`frontend-cli`) E2E and CLI regression tests:
//! - `SND-07-01`: `.flimg` cache invalidation across build modes, optimization levels, target CPU,
//!   and debug options.
//! - `SND-07-02`: `luna clean` symlink guard (both library API and CLI binary invocation).
//! - `SND-03-01`: `pattern_automata` budget exhaustion emits explicit `E2304` diagnostic instead
//!   of silently skipping exhaustiveness/reachability/disjointness checks.
//! - `GAP-01-18` / `SND-01-01`: HIR three-tier item & struct field visibility preservation.
//! - `GAP-01-15`: Escaped Lisp S-expression AST `Display` via `dump_ast_or_hir`.
//! - `GAP-01-07` & `GAP-01-04`: Member/path keyword escaping and Emoji-start identifier rejection.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::OptimizationLevel;
use luna::debug_info::{DebugLevel, DebugOptions};
use luna::fcu_driver::{
    FlimgBuildContext, check_path_fcu, check_path_fcu_with_context, dump_ast_or_hir,
};
use luna::package_cache::clean_cache;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("compiler dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

fn shared_cache_dir() -> &'static PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        let cache = std::env::temp_dir().join(format!(
            "luna_w1_frontend_cli_shared_cache_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&cache);
        fs::create_dir_all(&cache).expect("create shared cache dir");
        cache
    })
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "luna_w1_frontend_cli_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn flimg_cache_invalidates_across_build_mode_opt_level_and_debug_flags() {
    let dir = TempDir::new("flimg_mode_cache");
    let cache = dir.path().join("cache");
    fs::create_dir_all(&cache).unwrap();
    let src_path = dir.path().join("main.fl");
    fs::write(&src_path, "pub fn main() -> i32 { 0i32 }\n").unwrap();
    let sysroot = sysroot_dir();

    // 1. Cold check in debug / O0 mode writes upstream `.flimg` files.
    let debug_ctx = FlimgBuildContext {
        build_mode: "debug".to_string(),
        opt_level: OptimizationLevel::O0,
        ..FlimgBuildContext::default()
    };
    let rep_cold =
        check_path_fcu_with_context(&src_path, &sysroot, &cache, 2, None, &debug_ctx).unwrap();
    assert_eq!(rep_cold.error_count, 0, "{:?}", rep_cold.diagnostics);
    assert!(
        !rep_cold.written_flimg_paths.is_empty(),
        "cold debug check should write upstream .flimg images"
    );
    let debug_flimgs: BTreeSet<PathBuf> = rep_cold.written_flimg_paths.iter().cloned().collect();

    // 2. Warm check with identical build context mounts cached `.flimg` images.
    let rep_warm =
        check_path_fcu_with_context(&src_path, &sysroot, &cache, 2, None, &debug_ctx).unwrap();
    assert_eq!(rep_warm.error_count, 0, "{:?}", rep_warm.diagnostics);
    assert!(
        !rep_warm.mounted_flimg_packages.is_empty(),
        "warm check in identical mode should reuse .flimg cache"
    );
    assert!(rep_warm.written_flimg_paths.is_empty());

    // 3. Switching build_mode from `debug` to `release` must invalidate `.flimg` keys.
    let release_ctx = FlimgBuildContext {
        build_mode: "release".to_string(),
        opt_level: OptimizationLevel::O0,
        ..FlimgBuildContext::default()
    };
    let rep_rel =
        check_path_fcu_with_context(&src_path, &sysroot, &cache, 2, None, &release_ctx).unwrap();
    assert_eq!(rep_rel.error_count, 0, "{:?}", rep_rel.diagnostics);
    assert!(
        rep_rel.mounted_flimg_packages.is_empty(),
        "switching build_mode must not reuse debug .flimg images: {:?}",
        rep_rel.mounted_flimg_packages
    );
    let release_flimgs: BTreeSet<PathBuf> = rep_rel.written_flimg_paths.iter().cloned().collect();
    assert!(!release_flimgs.is_empty());
    assert!(
        debug_flimgs.is_disjoint(&release_flimgs),
        "debug and release .flimg keys must be disjoint"
    );

    // 4. Switching optimization level (O0 -> O2) must also invalidate `.flimg` keys.
    let o2_ctx = FlimgBuildContext {
        build_mode: "release".to_string(),
        opt_level: OptimizationLevel::O2,
        ..FlimgBuildContext::default()
    };
    let rep_o2 =
        check_path_fcu_with_context(&src_path, &sysroot, &cache, 2, None, &o2_ctx).unwrap();
    assert_eq!(rep_o2.error_count, 0, "{:?}", rep_o2.diagnostics);
    assert!(
        rep_o2.mounted_flimg_packages.is_empty(),
        "switching optimization level must not reuse O0 .flimg images"
    );
    let o2_flimgs: BTreeSet<PathBuf> = rep_o2.written_flimg_paths.iter().cloned().collect();
    assert!(release_flimgs.is_disjoint(&o2_flimgs));

    // 5. Enabling debug info (`DebugLevel::Lines`) must not reuse non-debug `.flimg`s.
    let dbg_lines_ctx = FlimgBuildContext {
        build_mode: "debug".to_string(),
        opt_level: OptimizationLevel::O0,
        debug: DebugOptions {
            level: DebugLevel::Lines,
            separate: false,
            prefixes: Vec::new(),
        },
        ..FlimgBuildContext::default()
    };
    let rep_dbg_lines =
        check_path_fcu_with_context(&src_path, &sysroot, &cache, 2, None, &dbg_lines_ctx).unwrap();
    assert_eq!(
        rep_dbg_lines.error_count, 0,
        "{:?}",
        rep_dbg_lines.diagnostics
    );
    assert!(
        rep_dbg_lines.mounted_flimg_packages.is_empty(),
        "enabling debug flags must not reuse non-debug .flimg images"
    );

    // 6. Returning to original debug / O0 context hits original cached `.flimg` images again.
    let rep_back =
        check_path_fcu_with_context(&src_path, &sysroot, &cache, 2, None, &debug_ctx).unwrap();
    assert_eq!(rep_back.error_count, 0, "{:?}", rep_back.diagnostics);
    assert!(!rep_back.mounted_flimg_packages.is_empty());
}

#[cfg(unix)]
#[test]
fn luna_clean_cli_and_api_never_follow_symlinks() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("clean_symlink");
    let cache = dir.path().join("cache");
    let outside = dir.path().join("outside_target");
    let sentinel = outside.join("precious.txt");
    fs::create_dir_all(cache.join("cgu")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(&sentinel, b"must survive").unwrap();
    fs::write(cache.join("cgu").join("unit.flobj"), b"obj").unwrap();

    symlink(&outside, cache.join("flimg")).unwrap();
    symlink(&outside, cache.join("cgu").join("escape_link")).unwrap();

    // Run the real `luna clean --cache-dir <dir>` CLI binary.
    let output = Command::new(env!("CARGO_BIN_EXE_luna"))
        .args(["clean", "--cache-dir"])
        .arg(&cache)
        .output()
        .expect("run luna clean");
    assert!(
        output.status.success(),
        "luna clean failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        fs::symlink_metadata(cache.join("flimg")).is_err(),
        "symlinked flimg entry itself should be removed"
    );
    assert!(
        sentinel.is_file(),
        "external file must NEVER be deleted through symlink!"
    );
    assert_eq!(fs::read(&sentinel).unwrap(), b"must survive");

    // Also verify symlinked cache root is refused cleanly.
    let linked_root = dir.path().join("linked_cache_root");
    symlink(&outside, &linked_root).unwrap();
    let err = clean_cache(Some(&linked_root)).expect_err("symlinked root must fail");
    assert!(err.contains("symlinked cache root"), "{err}");
    assert!(sentinel.is_file());
}

#[test]
fn pattern_budget_exhaustion_emits_explicit_e2304_diagnostic() {
    let dir = TempDir::new("pattern_budget");
    let cache = shared_cache_dir();

    // 17 pairs of `((true, a_k) or (a_k, true))` expand `Or` rows across pairs, triggering
    // `CompileError::BudgetExceeded` cleanly within budget without exhausting host RAM.
    // Before SND-03-01, `fcu_elab` silently swallowed `BudgetExceeded` and returned `MatchPlanIdx::NONE`.
    const PAIRS: usize = 17;
    let vals = vec!["(false, false)"; PAIRS].join(", ");
    let pats: Vec<String> = (0..PAIRS)
        .map(|k| format!("((true, a{k}) or (a{k}, true))"))
        .collect();
    let uses: Vec<String> = (0..PAIRS).map(|k| format!("let _ = a{k};")).collect();
    let src = format!(
        "pub fn main() -> i32 {{\n    let x = ({vals});\n    x match {{\n        ({}) => {{\n            {}\n            1i32\n        }},\n        _ => 0i32,\n    }}\n}}\n",
        pats.join(", "),
        uses.join(" ")
    );
    let src_path = dir.path().join("budget.fl");
    fs::write(&src_path, src).unwrap();

    let rep = check_path_fcu(&src_path, &sysroot_dir(), cache, 1).unwrap();
    assert!(
        rep.error_count > 0,
        "pattern budget exhaustion must fail compilation instead of silently skipping checks"
    );
    let joined = rep.diagnostics.join("\n");
    assert!(
        joined.contains("2304") && joined.contains("budget exceeded"),
        "expected explicit E2304 budget diagnostic, got:\n{joined}"
    );
}

#[test]
fn visibility_preservation_and_escaped_ast_sexpr_dump_e2e() {
    let dir = TempDir::new("vis_and_ast");
    let cache = shared_cache_dir();
    let src_path = dir.path().join("main.fl");
    let src = r#"
pub struct Record {
    pub public_id: i32,
    private secret_id: i32,
    internal_id: i32,
}

private fn hidden_helper() -> i32 {
    1i32
}

fn package_helper() -> i32 {
    2i32
}

pub fn main() -> i32 {
    let s = "paren ) and quote \" inside";
    let c = ')';
    let r = Record { public_id: 1i32, secret_id: 2i32, internal_id: 3i32 };
    let _ = s;
    let _ = c;
    r.public_id + hidden_helper() + package_helper()
}
"#;
    fs::write(&src_path, src).unwrap();

    let rep = check_path_fcu(&src_path, &sysroot_dir(), cache, 1).unwrap();
    assert_eq!(rep.error_count, 0, "{:?}", rep.diagnostics);

    let hir_dump = dump_ast_or_hir(&src_path, false).unwrap();
    assert!(hir_dump.contains("(public-owners"), "{hir_dump}");
    assert!(hir_dump.contains("(private-owners"), "{hir_dump}");
    assert!(hir_dump.contains("(field-visibilities"), "{hir_dump}");

    let ast_dump = dump_ast_or_hir(&src_path, true).unwrap();
    assert!(ast_dump.contains("(FileScope"), "{ast_dump}");
    assert!(ast_dump.contains("(Char \"')'\")"), "{ast_dump}");

    // Verify the AST S-expression has balanced parentheses outside quoted strings.
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escaped = false;
    for ch in ast_dump.chars() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
        } else {
            match ch {
                '"' => in_str = true,
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    assert!(depth >= 0, "unbalanced `)` in AST dump:\n{ast_dump}");
                }
                _ => {}
            }
        }
    }
    assert!(!in_str, "unterminated string in AST dump:\n{ast_dump}");
    assert_eq!(depth, 0, "unbalanced AST S-expression:\n{ast_dump}");
}

#[test]
fn keyword_member_escape_and_emoji_identifier_rejection_e2e() {
    let dir = TempDir::new("kw_emoji");
    let cache = shared_cache_dir();

    // 1. Member/path positions escape reserved & contextual keywords.
    let kw_src = dir.path().join("kw.fl");
    fs::write(
        &kw_src,
        r#"
use attrs.mem.static as mem_static;
use attrs.mem.{inline as mem_inline, case as mem_case, atomic as mem_atomic};

pub fn inspect(x: i32) -> i32 {
    let _ = x.static;
    let _ = x.inline;
    let _ = x.case;
    let _ = x.catch;
    let _ = x.atomic;
    let _ = x.spec;
    let _ = x.verified;
    let _ = x.ghost;
    let _ = x.opaque;
    let _ = x.opens;
    let _ = x.extend;
    let _ = x.axiom;
    let _ = x.lemma;
    let _ = x.Fn;
    x
}
"#,
    )
    .unwrap();
    let ast_dump = dump_ast_or_hir(&kw_src, true).expect("keyword member escapes must parse");
    assert!(ast_dump.contains("(Id static)"), "{ast_dump}");
    assert!(ast_dump.contains("(Id Fn)"), "{ast_dump}");

    // 2. Emoji-start identifiers must be rejected end-to-end.
    let emoji_src = dir.path().join("emoji.fl");
    fs::write(
        &emoji_src,
        "pub fn main() -> i32 {\n    let 🚀 = 1i32;\n    🚀\n}\n",
    )
    .unwrap();
    let emoji_res = check_path_fcu(&emoji_src, &sysroot_dir(), cache, 1);
    assert!(
        emoji_res.is_err() || emoji_res.as_ref().is_ok_and(|r| r.error_count > 0),
        "emoji-start identifier must be rejected, got: {emoji_res:?}"
    );
}
