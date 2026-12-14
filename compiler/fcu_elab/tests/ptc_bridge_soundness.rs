//! Regression tests for Issue 0059: `fcu_elab` `ptc_bridge` canonical identity
//! gating for `Type.predicates.*` and layout queries (`size_of`, `align_of`,
//! `stride_of`, `bit_width_of`).
//!
//! Verifies that:
//! 1. User-defined comptime methods/functions (`Checker.is_struct`, `Checker.is_int`,
//!    `Foo.eq`, `my_mod.is_int`, `my_size_of`, `size_of`, `my_align_of`,
//!    `my_stride_of`, `my_bit_width_of`, `FakeLayout.size_of`) are NEVER hijacked
//!    by PTC predicate or layout lowering in `inline if` or occurrence refinement.
//! 2. A user `struct Type {}` shadowing builtin `Type` is NEVER treated as
//!    `TermId::TYPE` for layout/predicate shortcuts.
//! 3. Canonical `Type.predicates.*` (including through aliases of `Type`),
//!    `Type.{size_of,align_of,stride_of,bit_width_of}`, and PTC `requires`
//!    entailment continue to lower and fold properly.

use ast_lowering::lower_to_hir;
use body_ir::RawOp;
use fcu::{AnalUnit, Fcu, PackageId};
use fcu_elab::{collect_package_check_roots, elaborate_and_check_fcu, ingest_single_hir_package};
use hir::{HirArena, Package};
use resolve::{Resolver, build_module_tree};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};

/// Minimal primitive aliases matching `library/builtin/primitives.fl` so parsed
/// single-file test packages exercise the exact same `ResolvedDef(TypeAlias ->
/// .Type'builtin)` HIR shape as full sysroot compilations.
const PRELUDE: &str = r#"
pub typealias Type = .Type'builtin;
pub typealias bool = .bool'builtin;
pub typealias i32 = .i32'builtin;
pub typealias i64 = .i64'builtin;
pub typealias u32 = .u32'builtin;
pub typealias u64 = .u64'builtin;
pub typealias usize = .usize'builtin;
pub typealias BitVec = .BitVec'builtin;
"#;

fn lower_source<'hir>(arena: &'hir HirArena, src: &str) -> Package<'hir> {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut vfs = vfs::Vfs::new("app", "/app".into());
    let sf = map.new_source_file(FileName::Custom("app/lib.fl".into()), src.into());
    let id = vfs.add_file("lib.fl".into(), sf);
    vfs.selected_root = Some(id);

    let module_tree = build_module_tree(&map, &diagnostics, &mut vfs);
    assert!(
        !diagnostics.has_errors(),
        "parse errors: {:?}",
        diagnostics.diagnostics()
    );
    assert!(
        module_tree.errors.is_empty(),
        "resolve errors: {:?}",
        module_tree.errors
    );

    let mut package = Package::new();
    let mut resolver = Resolver::new(&module_tree);
    let ast = vfs.get_ast(id).expect("parsed AST");
    let file_scope = module_tree.file_scopes[&id];
    lower_to_hir(
        ast,
        id,
        arena,
        &map,
        &diagnostics,
        &mut package,
        &mut resolver,
        file_scope,
    );
    assert!(
        !diagnostics.has_errors(),
        "lowering errors: {:?}",
        diagnostics.diagnostics()
    );
    package
}

fn elaborate_source(src: &str) -> (Fcu, fcu_elab::IngestReport) {
    let arena = HirArena::new();
    let pkg = lower_source(&arena, src);
    let mut fcu = Fcu::new(1);
    let ingest = ingest_single_hir_package(&mut fcu, "app", "lib.fl", &pkg);
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    let report = elaborate_and_check_fcu(&fcu, &roots, false, 1);
    assert!(
        !report.has_errors(),
        "elaboration errors: {:?}",
        report.diagnostics
    );
    (fcu, ingest)
}

fn body_contains_int_lit(
    fcu: &Fcu,
    ingest: &fcu_elab::IngestReport,
    fn_name: &str,
    val: u64,
) -> bool {
    let decl = ingest.name_to_decl[&(PackageId(0), fn_name.to_string())];
    let handle = fcu.decls.bodies.get(decl.0);
    let body = fcu
        .body_store
        .get(handle)
        .unwrap_or_else(|| panic!("BodyIr missing for `{fn_name}`"));
    body.ops
        .iter()
        .enumerate()
        .any(|(i, &op)| op == RawOp::LIT_I64 && body.data[i] == val)
}

#[test]
fn user_methods_and_modules_never_hijacked_by_ptc_predicates() {
    let src = format!(
        r#"{PRELUDE}
pub struct Checker {{}}
impl Checker {{
    pub pure comptime fn is_struct(T: Type) -> bool {{
        true
    }}
    pub pure comptime fn is_int(T: Type) -> bool {{
        false
    }}
}}

pub struct Foo {{}}
impl Foo {{
    pub pure comptime fn eq(A: Type, B: Type) -> bool {{
        false
    }}
}}

pub mod my_mod {{
    use app.Type;
    use app.bool;
    pub pure comptime fn is_int(T: Type) -> bool {{
        false
    }}
    pub mod predicates {{
        use app.Type;
        use app.bool;
        pub pure comptime fn is_int(T: Type) -> bool {{
            false
        }}
    }}
}}

pub fn test_checker_is_struct() -> i32 {{
    inline if Checker.is_struct(i32) {{
        10i32
    }} else {{
        99i32
    }}
}}

pub fn test_checker_is_int() -> i32 {{
    inline if Checker.is_int(i32) {{
        99i32
    }} else {{
        20i32
    }}
}}

pub fn test_foo_eq() -> i32 {{
    inline if Foo.eq(i32, i32) {{
        99i32
    }} else {{
        42i32
    }}
}}

pub fn test_mod_is_int() -> i32 {{
    inline if my_mod.is_int(i32) {{
        99i32
    }} else {{
        77i32
    }}
}}

pub fn test_mod_predicates_is_int() -> i32 {{
    inline if my_mod.predicates.is_int(i32) {{
        99i32
    }} else {{
        88i32
    }}
}}
"#
    );

    let (fcu, ingest) = elaborate_source(&src);

    assert!(body_contains_int_lit(
        &fcu,
        &ingest,
        "test_checker_is_struct",
        10
    ));
    assert!(!body_contains_int_lit(
        &fcu,
        &ingest,
        "test_checker_is_struct",
        99
    ));

    assert!(body_contains_int_lit(
        &fcu,
        &ingest,
        "test_checker_is_int",
        20
    ));
    assert!(!body_contains_int_lit(
        &fcu,
        &ingest,
        "test_checker_is_int",
        99
    ));

    assert!(body_contains_int_lit(&fcu, &ingest, "test_foo_eq", 42));
    assert!(!body_contains_int_lit(&fcu, &ingest, "test_foo_eq", 99));

    assert!(body_contains_int_lit(&fcu, &ingest, "test_mod_is_int", 77));
    assert!(!body_contains_int_lit(&fcu, &ingest, "test_mod_is_int", 99));

    assert!(body_contains_int_lit(
        &fcu,
        &ingest,
        "test_mod_predicates_is_int",
        88
    ));
    assert!(!body_contains_int_lit(
        &fcu,
        &ingest,
        "test_mod_predicates_is_int",
        99
    ));
}

#[test]
fn user_layout_named_functions_never_hijacked_in_inline_if() {
    let src = format!(
        r#"{PRELUDE}
pub comptime fn my_size_of(T: Type) -> i64 {{
    999i64
}}

pub comptime fn size_of(T: Type) -> i64 {{
    999i64
}}

pub comptime fn my_align_of(T: Type) -> i64 {{
    999i64
}}

pub comptime fn my_stride_of(T: Type) -> i64 {{
    999i64
}}

pub comptime fn my_bit_width_of(T: Type) -> i64 {{
    999i64
}}

pub struct FakeLayout {{}}
impl FakeLayout {{
    pub pure comptime fn size_of(T: Type) -> i64 {{
        999i64
    }}
}}

pub fn test_my_size_of_eq() -> i32 {{
    inline if my_size_of(i32) == 4i64 {{
        99i32
    }} else {{
        42i32
    }}
}}

pub fn test_user_exact_size_of_eq() -> i32 {{
    inline if size_of(i32) == 4i64 {{
        99i32
    }} else {{
        43i32
    }}
}}

pub fn test_my_align_of_eq() -> i32 {{
    inline if my_align_of(i64) == 8i64 {{
        99i32
    }} else {{
        44i32
    }}
}}

pub fn test_my_stride_of_eq() -> i32 {{
    inline if my_stride_of(i32) == 4i64 {{
        99i32
    }} else {{
        45i32
    }}
}}

pub fn test_my_bit_width_of_eq_const() -> i32 {{
    inline if my_bit_width_of(i32) == 32i64 {{
        99i32
    }} else {{
        46i32
    }}
}}

pub fn test_my_bit_width_of_pair() -> i32 {{
    -- Both sides return 999i64, so equality is TRUE (whereas Type.bit_width_of(i32) == Type.bit_width_of(i64) is FALSE).
    inline if my_bit_width_of(i32) == my_bit_width_of(i64) {{
        47i32
    }} else {{
        99i32
    }}
}}

pub fn test_fake_layout_method() -> i32 {{
    inline if FakeLayout.size_of(i32) == 4i64 {{
        99i32
    }} else {{
        48i32
    }}
}}

pub fn test_my_size_of_cmp() -> i32 {{
    inline if my_size_of(i32) > 100i64 {{
        49i32
    }} else {{
        99i32
    }}
}}
"#
    );

    let (fcu, ingest) = elaborate_source(&src);

    for (fn_name, expected) in [
        ("test_my_size_of_eq", 42),
        ("test_user_exact_size_of_eq", 43),
        ("test_my_align_of_eq", 44),
        ("test_my_stride_of_eq", 45),
        ("test_my_bit_width_of_eq_const", 46),
        ("test_my_bit_width_of_pair", 47),
        ("test_fake_layout_method", 48),
        ("test_my_size_of_cmp", 49),
    ] {
        assert!(
            body_contains_int_lit(&fcu, &ingest, fn_name, expected),
            "`{fn_name}` should have selected branch `{expected}`"
        );
        assert!(
            !body_contains_int_lit(&fcu, &ingest, fn_name, 99),
            "`{fn_name}` must not have been hijacked into dead branch 99"
        );
    }
}

#[test]
fn canonical_type_predicates_and_layout_queries_still_lower_to_ptc() {
    let src = format!(
        r#"{PRELUDE}
pub typealias AliasType = Type;

pub struct Point {{
    x: i32,
    y: i32,
}}

pub fn test_type_predicates_concrete() -> i32 {{
    inline if Type.predicates.is_struct(Point)
        and Type.predicates.is_int(i32)
        and not Type.predicates.is_struct(i32)
        and Type.predicates.eq(i32, i32)
        and AliasType.predicates.is_struct(Point)
    {{
        11i32
    }} else {{
        99i32
    }}
}}

pub fn test_type_layout_queries() -> i32 {{
    inline if Type.size_of(i32) == 4usize
        and Type.align_of(i64) == 8usize
        and Type.stride_of(Point) == 8usize
        and Type.bit_width_of(BitVec<8>) == Type.bit_width_of(BitVec<8>)
        and not (Type.bit_width_of(BitVec<8>) == Type.bit_width_of(BitVec<16>))
        and AliasType.size_of(Point) == 8usize
    {{
        22i32
    }} else {{
        99i32
    }}
}}

pub fn test_ptc_requires_lattice() -> i32
where
    .T: Type = i32,
    requires Type.predicates.is_signed_integer(T),
{{
    inline if Type.predicates.is_integer(T) and not Type.predicates.is_unsigned_integer(T) {{
        33i32
    }} else {{
        99i32
    }}
}}
"#
    );

    let (fcu, ingest) = elaborate_source(&src);

    for (fn_name, expected) in [
        ("test_type_predicates_concrete", 11),
        ("test_type_layout_queries", 22),
        ("test_ptc_requires_lattice", 33),
    ] {
        assert!(
            body_contains_int_lit(&fcu, &ingest, fn_name, expected),
            "`{fn_name}` should have selected branch `{expected}`"
        );
        assert!(
            !body_contains_int_lit(&fcu, &ingest, fn_name, 99),
            "`{fn_name}` dead branch 99 must be pruned"
        );
    }
}

#[test]
fn user_predicate_never_injects_bogus_occurrence_refinement() {
    let src = format!(
        r#"{PRELUDE}
pub struct Checker {{}}
impl Checker {{
    pub pure comptime fn is_struct(T: Type) -> bool {{
        true
    }}
}}

pub fn test_no_bogus_ptc_assumption() -> i32 {{
    inline if Checker.is_struct(i32) {{
        -- If Checker.is_struct(i32) had polluted elab.ptc with HasKind(i32, Struct),
        -- the inner canonical Type.predicates.is_struct(i32) would see a corrupted context.
        inline if Type.predicates.is_struct(i32) {{
            99i32
        }} else {{
            55i32
        }}
    }} else {{
        88i32
    }}
}}
"#
    );

    let (fcu, ingest) = elaborate_source(&src);
    assert!(body_contains_int_lit(
        &fcu,
        &ingest,
        "test_no_bogus_ptc_assumption",
        55
    ));
    assert!(!body_contains_int_lit(
        &fcu,
        &ingest,
        "test_no_bogus_ptc_assumption",
        99
    ));
    assert!(!body_contains_int_lit(
        &fcu,
        &ingest,
        "test_no_bogus_ptc_assumption",
        88
    ));
}

#[test]
fn shadowed_user_struct_type_never_spoofs_builtin_type() {
    let src = r#"
pub typealias RealType = .Type'builtin;
pub typealias bool = .bool'builtin;
pub typealias i32 = .i32'builtin;
pub typealias i64 = .i64'builtin;

pub struct Type {}
impl Type {
    pub pure comptime fn size_of(T: RealType) -> i64 {
        777i64
    }
}

pub fn test_shadowed_type_size_of() -> i32 {
    inline if Type.size_of(i32) == 4i64 {
        99i32
    } else {
        66i32
    }
}
"#;

    let (fcu, ingest) = elaborate_source(src);
    let fn_decl = ingest.name_to_decl[&(PackageId(0), "test_shadowed_type_size_of".to_string())];
    let _ = AnalUnit::fn_body(fn_decl);
    assert!(body_contains_int_lit(
        &fcu,
        &ingest,
        "test_shadowed_type_size_of",
        66
    ));
    assert!(!body_contains_int_lit(
        &fcu,
        &ingest,
        "test_shadowed_type_size_of",
        99
    ));
}
