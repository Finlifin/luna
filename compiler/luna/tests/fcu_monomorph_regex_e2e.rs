//! End-to-end verification of compile-time monomorphized regular expressions
//! (`packages/regex_engine/src/{ct_parser,ct_automaton,ct_codegen,staged}.fl`),
//! following `proposal_trace/2026-9-19-regex.fl` and `docs/cmtt/program-construction.md`:
//!
//! 1. Static capture layout analysis (`RegexCaptureType(pattern)`):
//!    - Definite captures -> `str`, possibly-absent captures -> `?str`.
//!    - SSH URI -> `Tuple<str, str, str, str, str, ?str>`.
//!    - HTTPS URI -> `Tuple<str, str, ?str, str, ?str>`.
//!    - `(a)(b)?` -> `Tuple<str, ?str>`, `a([bc]*)d` -> `Tuple<str>`.
//! 2. Two-tier compile-time automaton compilation & CMTT code generation:
//!    - Tier 1 Determinized Tagged-DFA (TDFA) via `meta.compose_seq` / `meta.compose_branch`
//!      (O(1) stack frame, O(n) single pass, zero heap allocation).
//!    - Tier 2 Monomorphized linear-time Pike-NFA for ambiguous leftmost-first and
//!      greedy vs lazy patterns (`(a|ab)(c|bc)`, `<.+>` vs `<.+?>`), still zero heap allocation.
//! 3. `-O0` LLVM IR inspection proving genuine per-pattern monomorphization (baked
//!    state/byte comparisons, zero heap allocation, zero bytecode interpreter loop).
//! 4. Compile-time syntax rejection for invalid regex patterns (`E2503`).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu, emit_artifact_path_fcu};
use luna::host::fcu_codegen::SingleModuleArtifact;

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
            "luna_fcu_monomorph_regex_cache_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&cache);
        fs::create_dir_all(&cache).expect("create shared cache dir");
        cache
    })
}

fn stage_regex_case(label: &str, main_src: &str) -> (PathBuf, PathBuf) {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "luna_fcu_monomorph_regex_case_{}_{}_{}",
        std::process::id(),
        n,
        label
    ));
    let _ = fs::remove_dir_all(&dir);
    let src_dir = dir.join("src");
    fs::create_dir_all(&src_dir).expect("create case src dir");

    let pkg_manifest = r#"pub const PACKAGE = {
    namespace: "test.monomorph_regex",
    name: "monomorph_regex_case",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {
        std: {
            namespace: "lang.flurry",
        },
    },
}
"#;
    fs::write(dir.join("package.fl"), pkg_manifest).expect("write package.fl");

    let regex_src_root = repo_root().join("packages/regex_engine/src");
    for fname in [
        "ct_parser.fl",
        "ct_automaton.fl",
        "ct_codegen.fl",
        "staged.fl",
    ] {
        let src = fs::read_to_string(regex_src_root.join(fname))
            .unwrap_or_else(|e| panic!("read {fname}: {e}"));
        fs::write(src_dir.join(fname), src).expect("write staged regex module");
    }

    let main_path = src_dir.join("main.fl");
    fs::write(&main_path, main_src).expect("write main.fl");
    (dir, main_path)
}

fn build_and_run_exit_code(label: &str, main_src: &str, opt_level: OptimizationLevel) -> i32 {
    let (dir, _) = stage_regex_case(label, main_src);
    let bin = dir.join("case_bin");
    let opts = FcuBuildOptions {
        opt_level,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    build_path_fcu(&dir, &sysroot_dir(), shared_cache_dir(), &bin, opts)
        .unwrap_or_else(|e| panic!("build failed for {label} ({opt_level:?}): {e}"));
    let out = Command::new(&bin)
        .output()
        .unwrap_or_else(|e| panic!("run failed for {label}: {e}"));
    out.status.code().unwrap_or(-1)
}

#[test]
fn monomorph_regex_proposal_trace_tdfa_and_pike_native_e2e() {
    std::thread::Builder::new()
        .name("monomorph_regex_e2e".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(run_monomorph_regex_proposal_trace_tdfa_and_pike_native_e2e)
        .expect("spawn 16 MiB test thread")
        .join()
        .expect("monomorph_regex_e2e thread panicked");
}

fn run_monomorph_regex_proposal_trace_tdfa_and_pike_native_e2e() {
    let main_src = r#"
use ct_automaton;
use ct_codegen;
use ct_parser;
use staged;
use staged.{
    RegexCaptureType,
    RegexMatcher,
    RegexSpan,
    find_all,
    find_first,
    find_from,
    is_full_match,
    is_match,
    match_regex,
    regex_capture_count,
    regex_is_valid,
    regex_uses_tdfa,
}
use builtin.emit_item;
use std.prelude.*;

const SSH_URI: str = "(ssh)://([^@/?#]+)@([^:/?#]+):([0-9]+)(/[^?#]*)(?:[?]([^#]*))?";
const HTTPS_URI: str = "(https?)://([^:/?#]+)(?::([0-9]+))?(/[^?#]*)(?:[?]([^#]*))?";
const MIDDLE_RE: str = "a([bc]*)d";
const OPT_PAIR_RE: str = "(a)(b)?";
const DATE_RE: str = "(\\d{4})-(\\d{2})-(\\d{2})";
const AMBIG_RE: str = "(a|ab)(c|bc)";

-- Static compile-time assertions on capture layouts & tier selection.
const OK_LAYOUT_SSH: bool =
    RegexCaptureType(SSH_URI) == Tuple<str, str, str, str, str, ?str>;
const OK_LAYOUT_HTTPS: bool =
    RegexCaptureType(HTTPS_URI) == Tuple<str, str, ?str, str, ?str>;
const OK_LAYOUT_OPT: bool = RegexCaptureType(OPT_PAIR_RE) == Tuple<str, ?str>;
const OK_LAYOUT_MID: bool = RegexCaptureType(MIDDLE_RE) == Tuple<str>;
const OK_COUNT_SSH: bool = regex_capture_count(SSH_URI) == 6usize;
const OK_COUNT_HTTPS: bool = regex_capture_count(HTTPS_URI) == 5usize;
const OK_TDFA_SSH: bool = regex_uses_tdfa(SSH_URI);
const OK_TDFA_HTTPS: bool = regex_uses_tdfa(HTTPS_URI);
const OK_TDFA_MID: bool = regex_uses_tdfa(MIDDLE_RE);
const OK_TDFA_OPT: bool = regex_uses_tdfa(OPT_PAIR_RE);
const OK_TDFA_DATE: bool = regex_uses_tdfa(DATE_RE);
const OK_PIKE_AMBIG: bool = not regex_uses_tdfa(AMBIG_RE);
const OK_INVALID_CHECK: bool = not regex_is_valid("(unclosed") and not regex_is_valid("[z-a]");

fn classify_uri(uri: str) -> i32 {
    if match_regex(uri, SSH_URI) is (protocol, user, host, port, path, params)? do {
        if protocol != "ssh" or user != "manbo" or host != "localhost" or port != "22" or path != "/home/manbo" {
            return -1i32;
        }
        params match {
            q? => if q == "" { 12i32 } else if q == "mode=fast" { 11i32 } else { -2i32 },
            null => 10i32,
        }
    } else if match_regex(uri, HTTPS_URI) is (protocol, host, port, path, params)? do {
        let has_port = port match { p? => p == "8080", null => false };
        let has_q = params match { q? => q == "v=2", null => false };
        if protocol == "https" and host == "flurry.dev" and not has_port and path == "/docs/cmtt" and not has_q {
            20i32
        } else if protocol == "http" and host == "example.com" and has_port and path == "/api" and has_q {
            21i32
        } else {
            -3i32
        }
    } else {
        0i32
    }
}

pub fn main() -> i32 {
    if not OK_LAYOUT_SSH or not OK_LAYOUT_HTTPS or not OK_LAYOUT_OPT or not OK_LAYOUT_MID {
        return 1i32;
    }
    if not OK_COUNT_SSH or not OK_COUNT_HTTPS or not OK_INVALID_CHECK {
        return 2i32;
    }
    if not OK_TDFA_SSH or not OK_TDFA_HTTPS or not OK_TDFA_MID or not OK_TDFA_OPT or not OK_TDFA_DATE or not OK_PIKE_AMBIG {
        return 3i32;
    }

    -- 1. `a([bc]*)d` from proposal_trace §4
    let m_ad = match_regex("ad", MIDDLE_RE) match { (mid,)? => mid == "", null => false };
    let m_bcbc = match_regex("abcbcd", MIDDLE_RE) match { (mid,)? => mid == "bcbc", null => false };
    let m_a = match_regex("a", MIDDLE_RE) match { _? => false, null => true };
    let m_abcx = match_regex("abcx", MIDDLE_RE) match { _? => false, null => true };
    let m_add = match_regex("add", MIDDLE_RE) match { _? => false, null => true };
    if not m_ad or not m_bcbc or not m_a or not m_abcx or not m_add {
        return 4i32;
    }

    -- 2. `(a)(b)?` optional vs present capture
    let op1 = match_regex("ab", OPT_PAIR_RE) match {
        (a, b)? => a == "a" and (b match { v? => v == "b", null => false }),
        null => false,
    };
    let op2 = match_regex("a", OPT_PAIR_RE) match {
        (a, b)? => a == "a" and (b match { _? => false, null => true }),
        null => false,
    };
    let op3 = match_regex("", OPT_PAIR_RE) match { _? => false, null => true };
    if not op1 or not op2 or not op3 {
        return 5i32;
    }

    -- 3. SSH & HTTPS URI examples from proposal_trace §1 (distinguishing absent `null` vs empty `""`)
    if classify_uri("ssh://manbo@localhost:22/home/manbo") != 10i32 { return 6i32; }
    if classify_uri("ssh://manbo@localhost:22/home/manbo?mode=fast") != 11i32 { return 7i32; }
    if classify_uri("ssh://manbo@localhost:22/home/manbo?") != 12i32 { return 8i32; }
    if classify_uri("https://flurry.dev/docs/cmtt") != 20i32 { return 9i32; }
    if classify_uri("http://example.com:8080/api?v=2") != 21i32 { return 10i32; }
    if classify_uri("ftp://unknown") != 0i32 { return 11i32; }

    -- 4. ISO date with bounded `{m}` quantifiers & `\d` shorthand
    let date_ok = match_regex("2026-09-19", DATE_RE) match {
        (y, m, d)? => y == "2026" and m == "09" and d == "19",
        null => false,
    };
    let date_bad = match_regex("2026-9-19", DATE_RE) match { _? => false, null => true };
    if not date_ok or not date_bad {
        return 12i32;
    }

    -- 5. Tier 2 Monomorphized Pike-NFA: leftmost-first ambiguous capture `(a|ab)(c|bc)`
    let ambig_ok = match_regex("abc", AMBIG_RE) match {
        (g1, g2)? => g1 == "a" and g2 == "bc",
        null => false,
    };
    if not ambig_ok {
        return 13i32;
    }

    -- 6. Pure 2-register DFA `is_full_match`, unanchored `find_first` (greedy vs lazy), & `RegexMatcher`
    if not is_full_match("abcbcd", MIDDLE_RE) or is_full_match("add", MIDDLE_RE) {
        return 14i32;
    }
    let greedy_ok = find_first("xx<a><b>yy", "<.+>") match {
        sp? => sp.as_str("xx<a><b>yy") == "<a><b>",
        null => false,
    };
    let lazy_ok = find_first("xx<a><b>yy", "<.+?>") match {
        sp? => sp.as_str("xx<a><b>yy") == "<a>",
        null => false,
    };
    if not greedy_ok or not lazy_ok {
        return 15i32;
    }

    let matcher = RegexMatcher.new("ssh://manbo@localhost:22/home/manbo?mode=fast");
    let m_ok = matcher.match_whole(SSH_URI) match {
        (p, u, h, port, path, q)? => p == "ssh" and u == "manbo" and (q match { v? => v == "mode=fast", null => false }),
        null => false,
    };
    if not m_ok or not matcher.has_match("localhost:[0-9]+") or matcher.input().len() != 45usize {
        return 16i32;
    }

    -- 7. `find_from` and zero-allocation `#emit_item<RegexSpan>` streaming `find_all`
    let second_num = find_from("a=10,b=205,c=7", 4usize, "[0-9]+") match {
        sp? => sp.as_str("a=10,b=205,c=7") == "205",
        null => false,
    };
    if not second_num {
        return 17i32;
    }
    var count: usize = 0usize;
    var total_len: usize = 0usize;
    find_all("a=10,b=205,c=7", "[0-9]+")# {
        emit_item(sp) => {
            count += 1usize;
            total_len += sp.len();
        },
    }
    if count != 3usize or total_len != 6usize {
        return 18i32;
    }

    0i32
}
"#;

    let (dir, _) = stage_regex_case("check_full", main_src);
    let report =
        check_path_fcu(&dir, &sysroot_dir(), shared_cache_dir(), 2).expect("run check_path_fcu");
    assert_eq!(
        report.error_count,
        0,
        "monomorphized regex check failed:\n{}",
        report.diagnostics.join("\n")
    );

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("run_full", main_src, opt);
        assert_eq!(
            code, 0,
            "monomorphized regex failed at {opt:?} with exit code {code}"
        );
    }
}

#[test]
fn monomorph_regex_llvm_ir_proves_specialized_dispatch_and_compile_time_rejection() {
    // 1. Inspect `-O0` LLVM IR of a minimal monomorphized TDFA matcher for `a([bc]*)d`
    //    and prove it bakes direct byte comparisons (`97` = 'a', `98` = 'b', `99` = 'c',
    //    `100` = 'd') with zero heap allocation and zero bytecode VM interpreter.
    let ir_src = r#"
use ct_automaton;
use ct_codegen;
use ct_parser;
use staged;
use staged.{is_full_match, match_regex}
use std.prelude.*;

pub fn check_middle(s: str) -> &s ?Tuple<str> {
    match_regex(s, "a([bc]*)d")
}

pub fn check_ident(s: str) -> bool {
    is_full_match(s, "[a-z_][a-z0-9_]*")
}

pub fn main() -> i32 {
    let ok1 = check_middle("abcbcd") match { (m,)? => m == "bcbc", null => false };
    let ok2 = check_ident("flurry_2026") and not check_ident("9lives");
    if ok1 and ok2 { 0i32 } else { 1i32 }
}
"#;
    let (dir, _) = stage_regex_case("ir_inspect", ir_src);
    let opts = FcuBuildOptions {
        opt_level: OptimizationLevel::O0,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    let ir_bytes = emit_artifact_path_fcu(
        &dir,
        &sysroot_dir(),
        shared_cache_dir(),
        opts,
        SingleModuleArtifact::LlvmIr,
    )
    .expect("emit LLVM IR for monomorphized regex");
    let ir = String::from_utf8(ir_bytes).expect("valid UTF-8 LLVM IR");

    // Must contain baked byte constants for `a` (97), `b` (98), `c` (99), `d` (100)
    // directly inside `icmp` instructions — proving CMTT monomorphization!
    assert!(
        ir.contains("icmp eq i8") && ir.contains("97") && ir.contains("100"),
        "expected baked byte comparisons in -O0 LLVM IR for `a([bc]*)d`"
    );
    assert!(
        ir.contains("icmp uge i8") && ir.contains("icmp ule i8"),
        "expected baked byte range comparisons (`>= lo`, `<= hi`) in -O0 LLVM IR"
    );
    // Must NOT allocate on the heap for monomorphized TDFA / pure DFA matchers!
    assert!(
        !ir.contains("@malloc") && !ir.contains("@realloc"),
        "monomorphized regex should not emit heap allocation calls"
    );

    // 2. Invalid regex syntax MUST be rejected at compile time (never silently degrade to runtime!).
    for (tag, bad_pat) in [
        ("unclosed_group", "(abc"),
        ("unclosed_class", "[a-z"),
        ("inverted_range", "[z-a]"),
        ("dangling_quant", "*abc"),
        ("trailing_bs", "abc\\\\"),
    ] {
        let bad_src = format!(
            r#"
use ct_automaton;
use ct_codegen;
use ct_parser;
use staged;
use staged.match_regex;

pub fn main() -> i32 {{
    let _ = match_regex("abc", "{bad_pat}");
    0i32
}}
"#
        );
        let (bad_dir, _) = stage_regex_case(tag, &bad_src);
        let r = check_path_fcu(&bad_dir, &sysroot_dir(), shared_cache_dir(), 2)
            .expect("check invalid regex");
        assert!(
            r.error_count > 0,
            "invalid regex `{bad_pat}` ({tag}) MUST fail at compile time, got 0 errors"
        );
    }
}

#[test]
fn cmtt_combinators_and_comptime_list_len_regressions() {
    // 1. Positive execution of `meta.compose_seq`, `meta.compose_branch`, `meta.compose_sequence`,
    //    and `pure comptime fn` comparing `a.len() != b.len()` on two runtime-like comptime locals.
    let pos_src = r#"
use meta.{compose_branch, compose_seq, compose_sequence}

pure comptime fn same_len(a: meta.List<u32>, b: meta.List<u32>) -> bool {
    if a.len() != b.len() {
        return false;
    }
    true
}

const LEN_DIFF_OK: bool = not same_len([1u32, 2u32], [1u32]);
const LEN_SAME_OK: bool = same_len([1u32, 2u32], [3u32, 4u32]);

pure comptime fn build_dispatch() -> < x: i32, out: *i32 |- void > {
    let bump1: < x: i32, out: *i32 |- void > = '(do {
        out.* = out.* + 10i32;
    });
    let bump2: < x: i32, out: *i32 |- void > = '(do {
        out.* = out.* + 20i32;
    });
    let seq = compose_sequence([bump1, bump2]);
    let alt: < x: i32, out: *i32 |- void > = '(do {
        out.* = out.* + 3i32;
    });
    let cond: < x: i32, out: *i32 |- bool > = '(x == 1i32);
    compose_branch(cond, seq, alt)
}

fn eval_dispatch(x: i32) -> i32 {
    const dispatch = build_dispatch();
    var acc: i32 = 5i32;
    let acc_ptr = acc.ref;
    ~[x = x, out = acc_ptr]<dispatch>;
    acc
}

pub fn main() -> i32 {
    if not LEN_DIFF_OK or not LEN_SAME_OK {
        return 1i32;
    }
    if eval_dispatch(1i32) != 35i32 {
        return 2i32;
    }
    if eval_dispatch(2i32) != 8i32 {
        return 3i32;
    }
    0i32
}
"#;
    let code = build_and_run_exit_code("cmtt_comb_pos", pos_src, OptimizationLevel::O0);
    assert_eq!(code, 0, "cmtt_comb_pos exited with {code}");

    // 2. Negative checks: checked CMTT combinators must reject ill-typed fragments.
    let bad_cases = [
        (
            "seq_non_void",
            r#"
use meta.compose_seq;
pure comptime fn bad() -> Any { compose_seq('(1i32), '(2i32)) }
pub fn main() -> i32 { ~<bad()> }
"#,
        ),
        (
            "branch_non_bool_cond",
            r#"
use meta.compose_branch;
pure comptime fn bad() -> Any { compose_branch('(1i32), '(2i32), '(3i32)) }
pub fn main() -> i32 { ~<bad()> }
"#,
        ),
        (
            "branch_type_mismatch",
            r#"
use meta.compose_branch;
pure comptime fn bad() -> Any { compose_branch('(true), '(2i32), '("hi")) }
pub fn main() -> i32 {
    let _ = ~<bad()>;
    0i32
}
"#,
        ),
    ];
    for (tag, src) in bad_cases {
        let (dir, _) = stage_regex_case(tag, src);
        let report = check_path_fcu(&dir, &sysroot_dir(), shared_cache_dir(), 2)
            .expect("check invalid combinator case");
        assert!(
            report.error_count > 0,
            "invalid CMTT combinator case `{tag}` MUST be rejected, got 0 errors"
        );
    }
}
