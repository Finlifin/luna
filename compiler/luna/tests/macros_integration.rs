//! Cross-layer integration tests covering all five macro layers together:
//! file-local template macros (`define` / `$name`), `@define_macro1` (Mode 1 AST),
//! `@define_macro2` (Mode 2 PEG), `^macro3` (Mode 3 TokenBuffer), `^macro4` / `@builtin.str.raw`
//! (Mode 4 raw source), `TokenBuffer` / `ToTokens`, `scripts/` + dependency macro preparation,
//! `CompilationInputs`, CLI `dump` / `build` / `test`, and cross-layer diagnostic provenance.
use comptime_interpretor::Value;
use luna::cli::{self, Command};
use luna::frontend;
use luna::packages::{self, SourcePackage};
use resolve::DependencyEdge;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn unique_temp_dir(prefix: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}-{seq}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn library_dir() -> PathBuf {
    if let Ok(path) = std::env::var("LUNA_TEST_SYSROOT") {
        return PathBuf::from(path);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library")
}

fn sysroot_packages(
    mut user_packages: Vec<SourcePackage>,
    mut user_deps: Vec<DependencyEdge>,
) -> (
    Vec<SourcePackage>,
    Vec<DependencyEdge>,
    u32,
    elaboration::program::Protocols,
) {
    let lib = library_dir();
    let mut builtin_id = None;
    let mut next_id = user_packages
        .iter()
        .map(|p| p.resolution_id)
        .max()
        .unwrap_or(0)
        + 1;
    let mut next_identity = user_packages.iter().map(|p| p.identity).max().unwrap_or(0) + 1;

    let mut sysroot_ids = Vec::new();
    for name in ["builtin", "meta", "attrs"] {
        let entry = lib.join(name).join("lib.fl");
        if !entry.is_file() {
            continue;
        }
        let res_id = next_id;
        let ident = next_identity;
        next_id += 1;
        next_identity += 1;
        if name == "builtin" {
            builtin_id = Some(res_id);
        }
        sysroot_ids.push((name.to_string(), res_id, ident));
        user_packages.push(SourcePackage {
            resolution_id: res_id,
            identity: ident,
            name: name.to_string(),
            entry,
        });
    }

    for i in 0..user_packages.len() {
        let req_id = user_packages[i].resolution_id;
        for (name, prov_id, _) in &sysroot_ids {
            if req_id != *prov_id {
                user_deps.push(DependencyEdge {
                    requester: req_id,
                    alias: name.clone(),
                    provider: *prov_id,
                });
            }
        }
    }

    let mut protocols = elaboration::program::Protocols::default();
    protocols
        .builtin_implementation_packages
        .extend(sysroot_ids.iter().map(|(_, _, ident)| *ident));
    (
        user_packages,
        user_deps,
        builtin_id.expect("builtin sysroot package must exist"),
        protocols,
    )
}

#[derive(Default)]
struct LoadedLanguageItems {
    comptime_intrinsics: Vec<(nir::intrinsics::Operation, String)>,
    host_intrinsics: Vec<(nir::intrinsics::Operation, String)>,
    clone: Option<String>,
    copy: Option<String>,
    default_trait: Option<String>,
    drop: Option<String>,
    index: Option<String>,
    index_mut: Option<String>,
    space_apply: Option<String>,
    comptime_index: Option<String>,
    ordering: Option<String>,
    equality: Option<String>,
    comptime_ordering: Option<String>,
    comptime_equality: Option<String>,
    list_pattern: Option<String>,
    comptime_list_pattern: Option<String>,
    stable_list_pattern: Option<String>,
    list_pattern_endless: Option<String>,
    stable_list_pattern_endless: Option<String>,
    range_full: Option<String>,
    range_from: Option<String>,
    range_to: Option<String>,
    range_to_inclusive: Option<String>,
    range: Option<String>,
    range_inclusive: Option<String>,
    range_end: Option<String>,
    range_pattern: Option<String>,
    stable_range_pattern: Option<String>,
    concat: Option<String>,
    comptime_concat: Option<String>,
    concat_pattern: Option<String>,
    stable_concat_pattern: Option<String>,
    map_pattern: Option<String>,
    stable_map_pattern: Option<String>,
    struct_pattern: Option<String>,
    stable_struct_pattern: Option<String>,
    type_pattern: Option<String>,
    iterator: Option<String>,
    into_iterator: Option<String>,
    variadic_collector: Option<String>,
    try_variadic_collector: Option<String>,
    extended_variadic_collector: Option<String>,
    literal_into: Option<String>,
    implies: Option<String>,
    comptime_implies: Option<String>,
    handle_error: Option<String>,
    deref: Option<String>,
    deref_mut: Option<String>,
    reference: Option<String>,
    as_cell: Option<String>,
    implicit_passing: Option<String>,
    call_context: Option<String>,
    call_description: Option<String>,
    source_span: Option<String>,
    arithmetic: [Option<String>; 7],
    compound_arithmetic: [Option<String>; 5],
    comptime_compound_arithmetic: [Option<String>; 5],
    comptime_arithmetic: [Option<String>; 7],
    splice: Option<String>,
    meta_list: Option<String>,
    tuple: Option<String>,
    array: Option<String>,
    maybe_uninit_storage: Option<String>,
    manually_drop_storage: Option<String>,
}

impl LoadedLanguageItems {
    fn load() -> Self {
        let conf = fs::read_to_string(library_dir().join("language-items.conf"))
            .expect("read language-items.conf");
        let mut items = Self::default();
        for line in conf.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim().to_string();
            if key == "version" {
                continue;
            }
            if let Some(name) = key.strip_prefix("comptime-intrinsic.") {
                if !value.starts_with("std.")
                    && let Some(op) = nir::intrinsics::Operation::from_name(name)
                {
                    items.comptime_intrinsics.push((op, value));
                }
                continue;
            }
            if let Some(name) = key.strip_prefix("host-intrinsic.") {
                if !value.starts_with("std.")
                    && let Some(op) = nir::intrinsics::Operation::from_name(name)
                {
                    items.host_intrinsics.push((op, value));
                }
                continue;
            }
            let target = match key {
                "clone-protocol" => &mut items.clone,
                "copy-protocol" => &mut items.copy,
                "default-protocol" => &mut items.default_trait,
                "drop-protocol" => &mut items.drop,
                "index-protocol" => &mut items.index,
                "index-mut-protocol" => &mut items.index_mut,
                "space-apply-protocol" => &mut items.space_apply,
                "comptime-index-protocol" => &mut items.comptime_index,
                "ord-protocol" => &mut items.ordering,
                "eq-protocol" => &mut items.equality,
                "comptime-ord-protocol" => &mut items.comptime_ordering,
                "comptime-eq-protocol" => &mut items.comptime_equality,
                "list-pattern-protocol" => &mut items.list_pattern,
                "comptime-list-pattern-protocol" => &mut items.comptime_list_pattern,
                "stable-list-pattern-protocol" => &mut items.stable_list_pattern,
                "list-pattern-endless-protocol" => &mut items.list_pattern_endless,
                "stable-list-pattern-endless-protocol" => &mut items.stable_list_pattern_endless,
                "range-full-type" => &mut items.range_full,
                "range-from-type" => &mut items.range_from,
                "range-to-type" => &mut items.range_to,
                "range-to-inclusive-type" => &mut items.range_to_inclusive,
                "range-type" => &mut items.range,
                "range-inclusive-type" => &mut items.range_inclusive,
                "range-end-type" => &mut items.range_end,
                "range-pattern-protocol" => &mut items.range_pattern,
                "stable-range-pattern-protocol" => &mut items.stable_range_pattern,
                "concat-protocol" => &mut items.concat,
                "comptime-concat-protocol" => &mut items.comptime_concat,
                "concat-pattern-protocol" => &mut items.concat_pattern,
                "stable-concat-pattern-protocol" => &mut items.stable_concat_pattern,
                "map-pattern-protocol" => &mut items.map_pattern,
                "stable-map-pattern-protocol" => &mut items.stable_map_pattern,
                "struct-pattern-protocol" => &mut items.struct_pattern,
                "stable-struct-pattern-protocol" => &mut items.stable_struct_pattern,
                "type-pattern-protocol" => &mut items.type_pattern,
                "iterator-protocol" => &mut items.iterator,
                "into-iterator-protocol" => &mut items.into_iterator,
                "variadic-collector-protocol" => &mut items.variadic_collector,
                "try-variadic-collector-protocol" => &mut items.try_variadic_collector,
                "extended-variadic-collector-protocol" => &mut items.extended_variadic_collector,
                "literal-into-protocol" => &mut items.literal_into,
                "implies-protocol" => &mut items.implies,
                "comptime-implies-protocol" => &mut items.comptime_implies,
                "handle-error-protocol" => &mut items.handle_error,
                "deref-protocol" => &mut items.deref,
                "deref-mut-protocol" => &mut items.deref_mut,
                "reference-protocol" => &mut items.reference,
                "as-cell-protocol" => &mut items.as_cell,
                "implicit-passing-protocol" => &mut items.implicit_passing,
                "call-context-type" => &mut items.call_context,
                "call-description-type" => &mut items.call_description,
                "source-span-type" => &mut items.source_span,
                "add-protocol" => &mut items.arithmetic[0],
                "sub-protocol" => &mut items.arithmetic[1],
                "mul-protocol" => &mut items.arithmetic[2],
                "div-protocol" => &mut items.arithmetic[3],
                "rem-protocol" => &mut items.arithmetic[4],
                "neg-protocol" => &mut items.arithmetic[5],
                "not-protocol" => &mut items.arithmetic[6],
                "add-assign-protocol" => &mut items.compound_arithmetic[0],
                "sub-assign-protocol" => &mut items.compound_arithmetic[1],
                "mul-assign-protocol" => &mut items.compound_arithmetic[2],
                "div-assign-protocol" => &mut items.compound_arithmetic[3],
                "rem-assign-protocol" => &mut items.compound_arithmetic[4],
                "comptime-add-assign-protocol" => &mut items.comptime_compound_arithmetic[0],
                "comptime-sub-assign-protocol" => &mut items.comptime_compound_arithmetic[1],
                "comptime-mul-assign-protocol" => &mut items.comptime_compound_arithmetic[2],
                "comptime-div-assign-protocol" => &mut items.comptime_compound_arithmetic[3],
                "comptime-rem-assign-protocol" => &mut items.comptime_compound_arithmetic[4],
                "comptime-add-protocol" => &mut items.comptime_arithmetic[0],
                "comptime-sub-protocol" => &mut items.comptime_arithmetic[1],
                "comptime-mul-protocol" => &mut items.comptime_arithmetic[2],
                "comptime-div-protocol" => &mut items.comptime_arithmetic[3],
                "comptime-rem-protocol" => &mut items.comptime_arithmetic[4],
                "comptime-neg-protocol" => &mut items.comptime_arithmetic[5],
                "comptime-not-protocol" => &mut items.comptime_arithmetic[6],
                "splice-protocol" => &mut items.splice,
                "meta-list-type" => &mut items.meta_list,
                "tuple-type" => &mut items.tuple,
                "array-type" => &mut items.array,
                "maybe-uninit-storage-type" => &mut items.maybe_uninit_storage,
                "manually-drop-storage-type" => &mut items.manually_drop_storage,
                other => panic!("unrecognized key in language-items.conf: {other}"),
            };
            *target = Some(value);
        }
        items
    }

    fn selectors(&self) -> luna::protocols::type_constructors::Selectors<'_> {
        luna::protocols::type_constructors::Selectors {
            dispatch_fuel: None,
            host_fma: None,
            host_sqrt: None,
            host_copysign: None,
            comptime_intrinsics: &self.comptime_intrinsics,
            host_intrinsics: &self.host_intrinsics,
            clone: self.clone.as_deref(),
            copy: self.copy.as_deref(),
            default_trait: self.default_trait.as_deref(),
            drop: self.drop.as_deref(),
            index: self.index.as_deref(),
            index_mut: self.index_mut.as_deref(),
            space_apply: self.space_apply.as_deref(),
            comptime_index: self.comptime_index.as_deref(),
            ordering: self.ordering.as_deref(),
            equality: self.equality.as_deref(),
            comptime_ordering: self.comptime_ordering.as_deref(),
            comptime_equality: self.comptime_equality.as_deref(),
            list_pattern: self.list_pattern.as_deref(),
            comptime_list_pattern: self.comptime_list_pattern.as_deref(),
            stable_list_pattern: self.stable_list_pattern.as_deref(),
            list_pattern_endless: self.list_pattern_endless.as_deref(),
            stable_list_pattern_endless: self.stable_list_pattern_endless.as_deref(),
            range_full: self.range_full.as_deref(),
            range_from: self.range_from.as_deref(),
            range_to: self.range_to.as_deref(),
            range_to_inclusive: self.range_to_inclusive.as_deref(),
            range: self.range.as_deref(),
            range_inclusive: self.range_inclusive.as_deref(),
            range_end: self.range_end.as_deref(),
            range_pattern: self.range_pattern.as_deref(),
            stable_range_pattern: self.stable_range_pattern.as_deref(),
            concat: self.concat.as_deref(),
            comptime_concat: self.comptime_concat.as_deref(),
            concat_pattern: self.concat_pattern.as_deref(),
            stable_concat_pattern: self.stable_concat_pattern.as_deref(),
            map_pattern: self.map_pattern.as_deref(),
            stable_map_pattern: self.stable_map_pattern.as_deref(),
            struct_pattern: self.struct_pattern.as_deref(),
            stable_struct_pattern: self.stable_struct_pattern.as_deref(),
            type_pattern: self.type_pattern.as_deref(),
            iterator: self.iterator.as_deref(),
            into_iterator: self.into_iterator.as_deref(),
            variadic_collector: self.variadic_collector.as_deref(),
            try_variadic_collector: self.try_variadic_collector.as_deref(),
            extended_variadic_collector: self.extended_variadic_collector.as_deref(),
            literal_into: self.literal_into.as_deref(),
            implies: self.implies.as_deref(),
            comptime_implies: self.comptime_implies.as_deref(),
            handle_error: self.handle_error.as_deref(),
            deref: self.deref.as_deref(),
            deref_mut: self.deref_mut.as_deref(),
            reference: self.reference.as_deref(),
            as_cell: self.as_cell.as_deref(),
            implicit_passing: self.implicit_passing.as_deref(),
            call_context: self.call_context.as_deref(),
            call_description: self.call_description.as_deref(),
            source_span: self.source_span.as_deref(),
            arithmetic: std::array::from_fn(|i| self.arithmetic[i].as_deref()),
            compound_arithmetic: std::array::from_fn(|i| self.compound_arithmetic[i].as_deref()),
            comptime_compound_arithmetic: std::array::from_fn(|i| {
                self.comptime_compound_arithmetic[i].as_deref()
            }),
            comptime_arithmetic: std::array::from_fn(|i| self.comptime_arithmetic[i].as_deref()),
            splice: self.splice.as_deref(),
            meta_list: self.meta_list.as_deref(),
            tuple: self.tuple.as_deref(),
            array: self.array.as_deref(),
            maybe_uninit_storage: self.maybe_uninit_storage.as_deref(),
            manually_drop_storage: self.manually_drop_storage.as_deref(),
        }
    }
}

fn compile_sysroot_project(entry: &Path) -> Result<luna::frontend::Artifact, String> {
    let Command::Check(options) = cli::parse([
        "check".into(),
        entry.as_os_str().to_os_string(),
        "--sysroot".into(),
        library_dir().into_os_string(),
        "--build-target".into(),
        "x86_64".into(),
        "linux".into(),
        "64".into(),
    ])
    .unwrap() else {
        panic!("expected check options")
    };
    frontend::compile(&options)
}

fn expect_err<T>(res: Result<T, String>) -> String {
    match res {
        Ok(_) => panic!("expected Err, got Ok"),
        Err(e) => e,
    }
}

#[test]
fn all_five_macro_layers_compose_in_comptime_native_and_cli_emits() {
    // Part A: Multi-package comptime + runtime composition combining:
    // - Mode 4 (^macro4) -> Mode 3 (^macro3) across dependency boundary
    // - Mode 2 (@define_macro2) -> Template (define / $)
    // - Template -> Mode 1 (@define_macro1)
    // - @builtin.str.raw
    let dir_multi = unique_temp_dir("luna-macro-integration-multi");
    fs::create_dir_all(dir_multi.join("macro_dep")).unwrap();
    fs::create_dir_all(dir_multi.join("app_pkg/scripts")).unwrap();

    fs::write(
        dir_multi.join("macro_dep/lib.fl"),
        r#"
@use meta.macros.*;
use meta.ast.*;
use meta.macros.macro3;

^macro3
pub comptime fn wrap_add(tokens: TokenBuffer) -> TokenBuffer {
    {{ ($tokens + 1) }}
}

pub const alternatives = @define_macro1 {
    fn(...patterns: Repetition<FlurryPattern>) -> TokenBuffer {
        patterns.fold({{ (not _) }}, |acc, item| {{ $acc or $item }})
    }
};
"#,
    )
    .unwrap();

    fs::write(
        dir_multi.join("app_pkg/scripts/macros.fl"),
        r#"
@use meta.macros.*;
use meta.ast.{PegNode, TokenBuffer};
use meta.macros.macro4;

^macro4
pub comptime fn raw_const_and_bump(src: str) -> TokenBuffer {
    {{
        const RAW_TAG: str = $src;
        const BUMPED_CT: Integer = @macro_dep.wrap_add { 40 };
        const BUMPED_RT: i32 = @macro_dep.wrap_add { 40 };
    }}
}

pub const pipeline = @define_macro2 {
    Entry -> Step+;
    Step -> ("add" ~ FlurryExpr ~ ";") | ("mul" ~ FlurryExpr ~ ";");

    fn(tree: PegNode) -> TokenBuffer {
        let steps = tree.children();
        var acc = {{}};
        var i: Integer = 0;
        while i < steps.length() {
            let parts = steps[i].children();
            let op_text = parts[0].text();
            let val_node = parts[1];
            let call_buf = if op_text == "add" {
                {{ $$step_add(acc, $val_node) }}
            } else {
                {{ $$step_mul(acc, $val_node) }}
            };
            acc = acc.concat(call_buf);
            i = i + 1;
        }
        acc
    }
};
"#,
    )
    .unwrap();

    fs::write(
        dir_multi.join("app_pkg/main.fl"),
        r#"
@use scripts.macros.{raw_const_and_bump, pipeline};
@use macro_dep.{wrap_add, alternatives};
@use builtin.str.raw as raw;

define step_add(target, delta) {
    $target = $target + $delta;
}

define step_mul(target, factor) {
    $target = $target * $factor;
}

define match_any(val, p1, p2) {
    $val match {
        @alternatives($p1, $p2) => true,
        _ => false,
    }
}

@raw_const_and_bump { tag: $ @ ^ " \ }

const VERBATIM: str = @raw { verbatim: $ @ };

comptime fn verify_comptime() -> bool {
    RAW_TAG == " tag: $ @ ^ \" \\ "
        and BUMPED_CT == 41
        and VERBATIM == " verbatim: $ @ "
        and @wrap_add { 9 } == 10
}

fn run() -> bool {
    var acc: i32 = 0;
    @pipeline {
        add 10;
        mul 3;
        add 2;
    }
    let two: i32 = 2;
    let nine: i32 = 9;
    BUMPED_RT == 41
        and acc == 32
        and $match_any(two, 1, 2)
        and not $match_any(nine, 1, 2)
}
"#,
    )
    .unwrap();

    let raw_packages = vec![
        SourcePackage {
            resolution_id: 0,
            identity: 100,
            name: "app_pkg".into(),
            entry: dir_multi.join("app_pkg/main.fl"),
        },
        SourcePackage {
            resolution_id: 1,
            identity: 101,
            name: "macro_dep".into(),
            entry: dir_multi.join("macro_dep/lib.fl"),
        },
    ];
    let raw_deps = vec![DependencyEdge {
        requester: 0,
        alias: "macro_dep".into(),
        provider: 1,
    }];
    let (all_packages, all_deps, builtin_id, protocols) = sysroot_packages(raw_packages, raw_deps);
    let items = LoadedLanguageItems::load();
    let sel = items.selectors();
    let target = Some(nir::target::TargetData::new(64).unwrap());

    let (artifact, _) = packages::compile_with_target_and_inputs(
        &all_packages,
        &all_deps,
        0,
        Some(builtin_id),
        &protocols,
        sel,
        target,
    )
    .unwrap();
    let frontend::Artifact::Nir(nir) = artifact else {
        panic!("expected NIR artifact");
    };
    assert_eq!(
        luna::invocation::invoke(&nir, "verify_comptime", 20_000_000).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        luna::execution::interpret(&nir, "run", 20_000_000).unwrap(),
        Value::Bool(true)
    );
    let _ = fs::remove_dir_all(&dir_multi);

    // Part B: Single-package native LLVM build + CLI `dump --emit ast/hir/nir` + `luna test`
    let dir_cli = unique_temp_dir("luna-macro-integration-cli");
    fs::create_dir_all(dir_cli.join("scripts")).unwrap();
    fs::write(
        dir_cli.join("scripts/macros.fl"),
        r#"
@use meta.macros.*;
use meta.ast.*;
use meta.macros.{macro3, macro4};

pub const alternatives = @define_macro1 {
    fn(...patterns: Repetition<FlurryPattern>) -> TokenBuffer {
        patterns.fold({{ (not _) }}, |acc, item| {{ $acc or $item }})
    }
};

pub const statements = @define_macro2 {
    Entry -> FlurryExtendedStatement*;

    fn(body: Repetition<meta.ast.FlurryExtendedStatement>) -> TokenBuffer {
        {{ $body }}
    }
};

^macro3
pub comptime fn wrap_add(tokens: TokenBuffer) -> TokenBuffer {
    {{ ($tokens + 1) }}
}

^macro4
pub comptime fn raw_msg(src: str) -> TokenBuffer {
    {{ $src }}
}
"#,
    )
    .unwrap();

    fs::write(
        dir_cli.join("main.fl"),
        r#"
@use scripts.macros.{alternatives, statements, wrap_add, raw_msg};
use std.prelude.*;

define bump_var(v) {
    $v = @wrap_add { $v };
}

fn match_code(code: i32) -> bool {
    code match {
        @alternatives(1, 3, 5) => true,
        _ => false,
    }
}

fn run_io() -> !std.io.IoErr bool {
    var count: i32 = 10;
    $bump_var(count)
    @statements {
        let msg = @raw_msg {raw: $ @};
        println("{}", msg)!;
        println("{}", @builtin.str.raw {verbatim: #1})!;
    }
    count == 11 and match_code(3) and not match_code(4)
}

fn run() -> bool {
    run_io() match {
        ok! => ok,
        error _ => false,
    }
}

test {
    var x: i32 = 4;
    $bump_var(x)
    @statements {
        assumes x == 5;
        assumes match_code(5);
    }
}
"#,
    )
    .unwrap();

    let sysroot = library_dir();
    for emit_kind in ["ast", "hir", "nir"] {
        let mut cmd = ProcessCommand::new(env!("CARGO_BIN_EXE_luna"));
        cmd.current_dir(&dir_cli)
            .args(["dump", "main.fl", "--emit", emit_kind, "--sysroot"])
            .arg(&sysroot);
        if emit_kind == "nir" {
            cmd.args(["--build-target", "x86_64", "linux", "64"]);
        }
        let dump = cmd.output().unwrap();
        assert!(
            dump.status.success(),
            "luna dump --emit {emit_kind} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&dump.stdout),
            String::from_utf8_lossy(&dump.stderr)
        );
    }

    let build = ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
        .current_dir(&dir_cli)
        .args([
            "build",
            "main.fl",
            "--entry",
            "run",
            "--output",
            "program",
            "--opt-level",
            "0",
            "--sysroot",
        ])
        .arg(&sysroot)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "luna build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let run = ProcessCommand::new(dir_cli.join("program"))
        .current_dir(&dir_cli)
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "raw: $ @\nverbatim: #1\n(bool true)\n"
    );

    let test_cmd = ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
        .current_dir(&dir_cli)
        .args(["test", "main.fl", "--sysroot"])
        .arg(&sysroot)
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&dir_cli);
    assert!(
        test_cmd.status.success(),
        "luna test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&test_cmd.stdout),
        String::from_utf8_lossy(&test_cmd.stderr)
    );
}

#[test]
fn scripts_consume_dependency_macros_and_track_compilation_inputs() {
    let dir = unique_temp_dir("luna-macro-integration-scripts-deps");
    fs::create_dir_all(dir.join("dep_macros")).unwrap();
    fs::create_dir_all(dir.join("app_pkg/scripts")).unwrap();

    fs::write(
        dir.join("dep_macros/lib.fl"),
        r#"
@use meta.macros.*;
use meta.ast.{FlurryExpr, TokenBuffer};
use meta.macros.macro3;

pub const double_expr = @define_macro1 {
    fn(e: FlurryExpr) -> TokenBuffer {
        {{ ($e + $e) }}
    }
};

^macro3
pub comptime fn emit_double(tokens: TokenBuffer) -> TokenBuffer {
    {{ @dep_macros.double_expr($tokens) }}
}
"#,
    )
    .unwrap();

    // Multi-file `scripts/` without `scripts/lib.fl`: scripts/a.fl uses `dep_macros` both inside its
    // own body (`@dep_macros.double_expr`) and via emitted Mode 3 -> Mode 1 expansion (`@dep_macros.emit_double`).
    fs::write(
        dir.join("app_pkg/scripts/a.fl"),
        r#"
@use dep_macros.double_expr;
use meta.ast.TokenBuffer;
use meta.macros.macro3;

^macro3
pub comptime fn twice_plus_local(tokens: TokenBuffer) -> TokenBuffer {
    let local = @double_expr(5);
    {{ ($local + @dep_macros.emit_double { $tokens }) }}
}
"#,
    )
    .unwrap();

    fs::write(
        dir.join("app_pkg/scripts/b.fl"),
        r#"
use meta.ast.TokenBuffer;
use meta.macros.macro3;

^macro3
pub comptime fn add_ten(tokens: TokenBuffer) -> TokenBuffer {
    {{ ($tokens + 10) }}
}
"#,
    )
    .unwrap();

    fs::write(
        dir.join("app_pkg/main.fl"),
        r#"
@use scripts.a.{twice_plus_local as expand_num};
@use scripts.b.*;

comptime fn compute() -> Integer {
    @add_ten { @expand_num { 6 } }
}
"#,
    )
    .unwrap();

    let raw_packages = vec![
        SourcePackage {
            resolution_id: 0,
            identity: 100,
            name: "app_pkg".into(),
            entry: dir.join("app_pkg/main.fl"),
        },
        SourcePackage {
            resolution_id: 1,
            identity: 101,
            name: "dep_macros".into(),
            entry: dir.join("dep_macros/lib.fl"),
        },
    ];
    let raw_deps = vec![DependencyEdge {
        requester: 0,
        alias: "dep_macros".into(),
        provider: 1,
    }];
    let (all_packages, all_deps, builtin_id, protocols) = sysroot_packages(raw_packages, raw_deps);
    let items = LoadedLanguageItems::load();
    let sel = items.selectors();
    let target = Some(nir::target::TargetData::new(64).unwrap());

    let (artifact, mut inputs) = packages::compile_with_target_and_inputs(
        &all_packages,
        &all_deps,
        0,
        Some(builtin_id),
        &protocols,
        sel,
        target,
    )
    .unwrap();
    let frontend::Artifact::Nir(nir) = artifact else {
        panic!("expected NIR artifact");
    };
    // (5 + 5) + ((6 + 6)) + 10 = 32
    assert_eq!(
        luna::invocation::invoke(&nir, "compute", 20_000_000).unwrap(),
        Value::Integer(comptime_runtime::Integer::from_i128(32))
    );

    assert!(
        inputs
            .sources
            .iter()
            .any(|s| s.path.ends_with("app_pkg/scripts/a.fl")),
        "missing scripts/a.fl in CompilationInputs: {:?}",
        inputs.sources.iter().map(|s| &s.path).collect::<Vec<_>>()
    );
    assert!(
        inputs
            .sources
            .iter()
            .any(|s| s.path.ends_with("app_pkg/scripts/b.fl")),
        "missing scripts/b.fl in CompilationInputs: {:?}",
        inputs.sources.iter().map(|s| &s.path).collect::<Vec<_>>()
    );
    assert!(
        inputs
            .sources
            .iter()
            .any(|s| s.path.ends_with("dep_macros/lib.fl")),
        "missing dep_macros/lib.fl in CompilationInputs: {:?}",
        inputs.sources.iter().map(|s| &s.path).collect::<Vec<_>>()
    );

    assert!(inputs.changed_sources().unwrap().is_empty());
    fs::write(dir.join("app_pkg/scripts/b.fl"), "// edited\n").unwrap();
    let changed = inputs.changed_sources().unwrap();
    assert_eq!(changed.len(), 1);
    assert!(changed[0].path.ends_with("app_pkg/scripts/b.fl"));
    inputs.sources.clear();

    let _ = fs::remove_dir_all(&dir);

    // Pure on-demand preparation: neither `app_ondemand/main.fl` nor `scripts/macros.fl`
    // mentions `@dep_only` outside `{{ ... }}`; expanding `@emit_triple` emits `@dep_only.triple`
    // and triggers on-demand preparation of direct dependency `dep_only`.
    let dir_od = unique_temp_dir("luna-macro-integration-ondemand");
    fs::create_dir_all(dir_od.join("dep_only")).unwrap();
    fs::create_dir_all(dir_od.join("app_od/scripts")).unwrap();

    fs::write(
        dir_od.join("dep_only/lib.fl"),
        r#"
use meta.ast.TokenBuffer;
use meta.macros.macro3;

^macro3
pub comptime fn triple(tokens: TokenBuffer) -> TokenBuffer {
    {{ ($tokens * 3) }}
}
"#,
    )
    .unwrap();

    fs::write(
        dir_od.join("app_od/scripts/macros.fl"),
        r#"
use meta.ast.TokenBuffer;
use meta.macros.macro3;

^macro3
pub comptime fn emit_triple(tokens: TokenBuffer) -> TokenBuffer {
    {{ @dep_only.triple { $tokens } }}
}
"#,
    )
    .unwrap();

    fs::write(
        dir_od.join("app_od/main.fl"),
        r#"
@use scripts.macros.emit_triple;

comptime fn compute() -> Integer {
    @emit_triple { 7 }
}
"#,
    )
    .unwrap();

    let od_packages = vec![
        SourcePackage {
            resolution_id: 0,
            identity: 200,
            name: "app_od".into(),
            entry: dir_od.join("app_od/main.fl"),
        },
        SourcePackage {
            resolution_id: 1,
            identity: 201,
            name: "dep_only".into(),
            entry: dir_od.join("dep_only/lib.fl"),
        },
    ];
    let od_deps = vec![DependencyEdge {
        requester: 0,
        alias: "dep_only".into(),
        provider: 1,
    }];
    let (all_od_pkgs, all_od_deps, od_builtin, od_protocols) =
        sysroot_packages(od_packages, od_deps);
    let (od_artifact, _) = packages::compile_with_target_and_inputs(
        &all_od_pkgs,
        &all_od_deps,
        0,
        Some(od_builtin),
        &od_protocols,
        items.selectors(),
        Some(nir::target::TargetData::new(64).unwrap()),
    )
    .unwrap();
    let frontend::Artifact::Nir(od_nir) = od_artifact else {
        panic!("expected NIR artifact");
    };
    assert_eq!(
        luna::invocation::invoke(&od_nir, "compute", 20_000_000).unwrap(),
        Value::Integer(comptime_runtime::Integer::from_i128(21))
    );
    let _ = fs::remove_dir_all(&dir_od);
}

#[test]
fn cross_layer_diagnostics_preserve_provenance_and_reject_invalid_boundaries() {
    // 1. Post-expansion type error through Mode 2 + Template chain
    let dir_type = unique_temp_dir("luna-macro-integration-post-type-err");
    fs::create_dir_all(dir_type.join("scripts")).unwrap();
    fs::write(
        dir_type.join("scripts/macros.fl"),
        r#"
@use meta.macros.*;
use meta.ast.{PegNode, TokenBuffer};

pub const wrap_stmt = @define_macro2 {
    Entry -> FlurryExpr;

    fn(n: PegNode) -> TokenBuffer {
        {{ let generated: i32 = $n; }}
    }
};
"#,
    )
    .unwrap();
    fs::write(
        dir_type.join("main.fl"),
        r#"
@use scripts.macros.wrap_stmt;
define bool_lit() { true }
fn bad() -> i32 {
    @wrap_stmt { $bool_lit() }
    0
}
"#,
    )
    .unwrap();
    let err_type = expect_err(compile_sysroot_project(&dir_type.join("main.fl")));
    assert!(!err_type.is_empty());
    let _ = fs::remove_dir_all(&dir_type);

    // 2. Mode 4 invoked from generated token stream (`^macro3` returning `@builtin.str.raw { ... }`)
    let dir_mode4_gen = unique_temp_dir("luna-macro-integration-mode4-generated");
    fs::create_dir_all(dir_mode4_gen.join("scripts")).unwrap();
    fs::write(
        dir_mode4_gen.join("scripts/macros.fl"),
        r#"
use meta.ast.TokenBuffer;
use meta.macros.macro3;

^macro3
pub comptime fn emit_raw(tokens: TokenBuffer) -> TokenBuffer {
    {{ @builtin.str.raw { nope } }}
}
"#,
    )
    .unwrap();
    fs::write(
        dir_mode4_gen.join("main.fl"),
        r#"
@use scripts.macros.emit_raw;
const X: str = @emit_raw { x };
"#,
    )
    .unwrap();
    let err_mode4_gen = expect_err(compile_sysroot_project(&dir_mode4_gen.join("main.fl")));
    assert!(
        err_mode4_gen.contains("main.fl"),
        "expected consumer call site span in main.fl: {err_mode4_gen}"
    );
    assert!(
        err_mode4_gen.contains("cannot be invoked from generated token streams"),
        "{err_mode4_gen}"
    );
    assert!(
        err_mode4_gen.contains("scripts.macros.emit_raw"),
        "{err_mode4_gen}"
    );
    let _ = fs::remove_dir_all(&dir_mode4_gen);

    // 3. Infinite recursive macro depth limit with provenance chain
    let dir_depth = unique_temp_dir("luna-macro-integration-depth");
    fs::create_dir_all(dir_depth.join("scripts")).unwrap();
    fs::write(
        dir_depth.join("scripts/macros.fl"),
        r#"
use meta.ast.TokenBuffer;
use meta.macros.macro3;

^macro3
pub comptime fn self_loop(tokens: TokenBuffer) -> TokenBuffer {
    {{ @self_loop { $tokens } }}
}
"#,
    )
    .unwrap();
    fs::write(
        dir_depth.join("main.fl"),
        r#"
@use scripts.macros.self_loop;
const X: Integer = @self_loop { 1 };
"#,
    )
    .unwrap();
    let err_depth = expect_err(compile_sysroot_project(&dir_depth.join("main.fl")));
    assert!(
        err_depth.contains("depth limit") || err_depth.contains("4005"),
        "{err_depth}"
    );
    assert!(err_depth.contains("self_loop"), "{err_depth}");
    let _ = fs::remove_dir_all(&dir_depth);

    // 4. Invalid handler return type (`Integer` instead of `TokenBuffer`)
    let dir_ret = unique_temp_dir("luna-macro-integration-bad-ret");
    fs::create_dir_all(dir_ret.join("scripts")).unwrap();
    fs::write(
        dir_ret.join("scripts/macros.fl"),
        r#"
use meta.ast.TokenBuffer;
use meta.macros.macro3;

^macro3
pub comptime fn bad_ret(tokens: TokenBuffer) -> Integer {
    1
}
"#,
    )
    .unwrap();
    fs::write(
        dir_ret.join("main.fl"),
        r#"
@use scripts.macros.bad_ret;
const X: Integer = @bad_ret { 1 };
"#,
    )
    .unwrap();
    let err_ret = expect_err(compile_sysroot_project(&dir_ret.join("main.fl")));
    assert!(
        err_ret.contains("return type must be") && err_ret.contains("TokenBuffer"),
        "{err_ret}"
    );
    let _ = fs::remove_dir_all(&dir_ret);
}
