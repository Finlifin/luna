//! End-to-end tests for Phase 4 `@define_macro1` and Mode 1 AST construction macros.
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

fn expect_err<T>(res: Result<T, String>) -> String {
    match res {
        Ok(_) => panic!("expected Err, got Ok"),
        Err(e) => e,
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

fn invoke_sysroot_project(entry: &Path, fn_name: &str) -> Result<Value, String> {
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
    frontend::invoke_comptime(&options, fn_name, 30_000_000, None, None)
}

#[test]
fn official_alternatives_define_macro1_works_in_comptime_and_native() {
    let dir = unique_temp_dir("luna-macro1-alternatives");
    fs::create_dir_all(dir.join("scripts")).unwrap();

    // Official `alternatives` example from docs/macro/construction-macro.md
    fs::write(
        dir.join("scripts/macros.fl"),
        r#"
@use meta.macros.*;

const alternatives = @define_macro1 {
    fn(...patterns: Repetition<meta.ast.FlurryPattern>) -> TokenBuffer {
        let combined_pattern = patterns.fold({{ (not _) }}, |acc, pattern_ast| {
            {{ $acc or $pattern_ast }}
        });

        {{ $combined_pattern => }}
    }
}
"#,
    )
    .unwrap();

    fs::write(
        dir.join("main.fl"),
        r#"
@use scripts.macros.alternatives;
use std.prelude.*;

pure comptime fn classify_comptime(answer: str) -> Integer {
    if answer is do {
        @alternatives("yes", "Y") 1,
        @alternatives("no", "N",) 2,
        @alternatives() 99,
        _ => 3,
    }
}

comptime fn check_comptime() -> bool {
    classify_comptime("yes") == 1
        and classify_comptime("Y") == 1
        and classify_comptime("no") == 2
        and classify_comptime("N") == 2
        and classify_comptime("maybe") == 3
}

fn classify_runtime(answer: str) -> i32 {
    if answer is do {
        @alternatives("yes", "Y") 1,
        @alternatives("no", "N",) 2,
        @alternatives() 99,
        _ => 3,
    }
}

fn run() -> bool {
    let a = classify_runtime("Y");
    let b = classify_runtime("no");
    let c = classify_runtime("other");
    println("{},{},{}", a, b, c) match {
        _! => a == 1 and b == 2 and c == 3,
        error _ => false,
    }
}
"#,
    )
    .unwrap();

    let comptime_val = invoke_sysroot_project(&dir.join("main.fl"), "check_comptime").unwrap();
    assert_eq!(comptime_val, Value::Bool(true));

    let build = ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
        .current_dir(&dir)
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
        .arg(library_dir())
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = ProcessCommand::new(dir.join("program"))
        .current_dir(&dir)
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&dir);
    assert!(run.status.success(), "{run:?}");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert_eq!(stdout, "1,2,3\n(bool true)\n");
}

#[test]
fn all_ten_flurry_ast_node_kinds_optional_and_multi_param_work() {
    let dir = unique_temp_dir("luna-macro1-all-kinds");
    fs::create_dir_all(dir.join("scripts")).unwrap();

    fs::write(
        dir.join("scripts/macros.fl"),
        r#"
@use meta.macros.*;
use meta.ComptimeTextBytes;

const emit_default_answer = @define_macro1 {
    fn() -> TokenBuffer {
        {{ 7 }}
    }
}

const wrap_default = @define_macro1 {
    fn() -> TokenBuffer {
        {{ @emit_default_answer() + 3 }}
    }
};

const add_optional = @define_macro1 {
    fn(base: FlurryExpr, extra: ?FlurryExpr) -> TokenBuffer {
        extra match {
            ext? => {{ ($base) + ($ext) }},
            null => {{ $base }},
        }
    }
};

const make_binding = @define_macro1 {
    fn(name: FlurryIdent, ty: FlurryType, val: FlurryLiteral) -> TokenBuffer {
        {{ let $name: $ty = $val; }}
    }
};

const match_pat_block = @define_macro1 {
    fn(target: FlurryExpr, pat: FlurryPattern, body: FlurryBlock) -> TokenBuffer {
        {{
            $target match {
                $pat => $body,
                _ => 0,
            }
        }}
    }
};

const inspect_item_stmt_ext_path = @define_macro1 {
    fn(
        item_ast: FlurryItem,
        stmt_ast: FlurryStatement,
        ext_ast: FlurryExtendedStatement,
        path_ast: FlurryPath,
    ) -> TokenBuffer {
        let item_ok = item_ast.syntax_node() match {
            n? => n.kind == .struct_def,
            null => false,
        };
        let child_ok = item_ast.syntax_tree().children_of(0).length() >= 1;
        let stmt_ok = stmt_ast.text().as(ComptimeTextBytes).contains("let");
        let ext_ok = ext_ast.text().as(ComptimeTextBytes).contains("fn");
        let path_ok = path_ast.text().as(ComptimeTextBytes).contains(".");
        let all_ok = item_ok and child_ok and stmt_ok and ext_ok and path_ok;
        {{
            $item_ast
            $ext_ast
            const INSPECT_ALL_OK: bool = $all_ok;
        }}
    }
};
"#,
    )
    .unwrap();

    fs::write(
        dir.join("main.fl"),
        r#"
@use scripts.macros.*;

@inspect_item_stmt_ext_path(
    struct Boxed { value: Integer },
    let dummy = 1;,
    comptime fn twice(x: Integer) -> Integer { x * 2 },
    std.io.Reader
)

comptime fn verify_all() -> bool {
    @make_binding(base_lit, Integer, 10)
    let sum_none = @add_optional(base_lit);
    let sum_some = @add_optional(base_lit, 5);
    let matched = @match_pat_block(
        sum_some,
        15 or 16,
        {
            7 + 3
        }
    );
    let wrapped = @wrap_default();
    let base_answer = @emit_default_answer();
    let boxed = Boxed { value: twice(matched) };
    INSPECT_ALL_OK
        and sum_none == 10
        and sum_some == 15
        and boxed.value == 20
        and wrapped == 10
        and base_answer == 7
}
"#,
    )
    .unwrap();

    let val = invoke_sysroot_project(&dir.join("main.fl"), "verify_all").unwrap();
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(val, Value::Bool(true));
}

#[test]
fn ast_macro_dependency_visibility_delimiters_and_parse_errors_are_diagnosed() {
    let dir = unique_temp_dir("luna-macro1-diag");
    fs::create_dir_all(dir.join("dep_pkg")).unwrap();
    fs::create_dir_all(dir.join("app_pkg/scripts")).unwrap();

    fs::write(
        dir.join("dep_pkg/lib.fl"),
        r#"
@use meta.macros.*;

pub const add_two = @define_macro1 {
    fn(a: FlurryExpr, b: FlurryExpr) -> TokenBuffer {
        {{ ($a) + ($b) }}
    }
};

pub const only_id = @define_macro1 {
    fn(id: FlurryIdent) -> TokenBuffer {
        {{ $id }}
    }
};

private const secret_ast = @define_macro1 {
    fn() -> TokenBuffer {
        {{ 1 }}
    }
};
"#,
    )
    .unwrap();

    fs::write(
        dir.join("app_pkg/main.fl"),
        r#"
@use dep_alias.add_two;

comptime fn check_dep() -> Integer {
    @add_two(19, 23)
}
"#,
    )
    .unwrap();

    let (pkgs, deps, builtin_id, base_protocols) = sysroot_packages(
        vec![
            SourcePackage {
                resolution_id: 0,
                identity: 100,
                name: "app_pkg".into(),
                entry: dir.join("app_pkg/main.fl"),
            },
            SourcePackage {
                resolution_id: 1,
                identity: 101,
                name: "dep_pkg".into(),
                entry: dir.join("dep_pkg/lib.fl"),
            },
        ],
        vec![DependencyEdge {
            requester: 0,
            alias: "dep_alias".into(),
            provider: 1,
        }],
    );
    let items = LoadedLanguageItems::load();
    let sel = items.selectors();
    let target = Some(nir::target::TargetData::new(64).unwrap());

    let artifact = packages::compile_with_source_protocols_for_target(
        &pkgs,
        &deps,
        0,
        Some(builtin_id),
        &base_protocols,
        sel,
        target,
    )
    .unwrap();
    let luna::frontend::Artifact::Nir(nir) = artifact else {
        panic!("expected NIR artifact");
    };
    let val = luna::invocation::invoke(&nir, "check_dep", 10_000_000).unwrap();
    assert_eq!(val.to_string(), "(integer (sign positive) (hex \"2a\"))");

    // 1. Private Mode 1 dependency macro -> visibility error [4010]
    fs::write(
        dir.join("app_pkg/main.fl"),
        r#"
@use dep_alias.secret_ast;
const X = @secret_ast();
"#,
    )
    .unwrap();
    let vis_err = expect_err(packages::compile_with_source_protocols_for_target(
        &pkgs,
        &deps,
        0,
        Some(builtin_id),
        &base_protocols,
        items.selectors(),
        target,
    ));
    assert!(vis_err.contains("macro expansion"), "{vis_err}");

    // 2. Wrong delimiter (`{ ... }` instead of `( ... )`) -> [4011]
    fs::write(
        dir.join("app_pkg/main.fl"),
        r#"
@use dep_alias.add_two;
const X: Integer = @add_two { 1, 2 };
"#,
    )
    .unwrap();
    let delim_err = expect_err(packages::compile_with_source_protocols_for_target(
        &pkgs,
        &deps,
        0,
        Some(builtin_id),
        &base_protocols,
        items.selectors(),
        target,
    ));
    assert!(delim_err.contains("macro expansion"), "{delim_err}");

    // 3. Invalid AST arg, missing arg, extra arg -> [4012]
    for bad_call in [
        "@use dep_alias.only_id; comptime fn f() -> Integer { @only_id(1 + 2) }",
        "@use dep_alias.add_two; const X: Integer = @add_two(1);",
        "@use dep_alias.add_two; const X: Integer = @add_two(1, 2, 3);",
    ] {
        fs::write(dir.join("app_pkg/main.fl"), bad_call).unwrap();
        let arg_err = expect_err(packages::compile_with_source_protocols_for_target(
            &pkgs,
            &deps,
            0,
            Some(builtin_id),
            &base_protocols,
            items.selectors(),
            target,
        ));
        assert!(arg_err.contains("macro expansion"), "{bad_call}: {arg_err}");
    }

    // 4. Invalid `@define_macro1` definitions in scripts/
    let bad_defs = [
        // Non-trailing `...`
        r#"@use meta.macros.*; const m = @define_macro1 { fn(...a: Repetition<FlurryPattern>, b: FlurryExpr) -> TokenBuffer { {{ 1 }} } };"#,
        // `...` on non-`Repetition` type
        r#"@use meta.macros.*; const m = @define_macro1 { fn(...a: FlurryPattern) -> TokenBuffer { {{ 1 }} } };"#,
        // `Repetition` without `...`
        r#"@use meta.macros.*; const m = @define_macro1 { fn(a: Repetition<FlurryPattern>) -> TokenBuffer { {{ 1 }} } };"#,
        // Bare `@define_macro1` outside `const`
        r#"@use meta.macros.*; fn main() { @define_macro1 { fn() -> TokenBuffer { {{ 1 }} } } }"#,
    ];
    for (idx, bad_script) in bad_defs.iter().enumerate() {
        let dir_bad = unique_temp_dir("luna-macro1-baddef");
        fs::create_dir_all(dir_bad.join("scripts")).unwrap();
        fs::write(dir_bad.join("scripts/macros.fl"), bad_script).unwrap();
        fs::write(
            dir_bad.join("main.fl"),
            "@use scripts.macros.*; fn run() -> i32 { 0 }",
        )
        .unwrap();
        let def_err = expect_err(compile_sysroot_project(&dir_bad.join("main.fl")));
        assert!(!def_err.is_empty(), "bad def #{idx} unexpectedly succeeded");
        let _ = fs::remove_dir_all(&dir_bad);
    }

    let _ = fs::remove_dir_all(&dir);
}
