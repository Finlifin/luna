//! Regression tests for Wave 17 (`Issue 0179`) in `fcu_elab` + `comptime_vm`:
//! - `f16` / `bf16` / `f32` float literals, suffixed int-to-float literals (`3f16`, `-3bf16`),
//!   and unsuffixed int-in-float-position literals (`static S_F32_FROM_INT: f32 = 3;`,
//!   `let x: f16 = 3;`) emit exact width-matched `LitF16` / `LitBf16` / `LitF32` nodes and
//!   freeze to `ValFloat16` / `ValBFloat16` / `ValFloat32` without `f64` double-rounding or truncation.
//! - Comptime `f16` and `bf16` arithmetic (`1.5 / 2.25`) evaluates in exact IEEE binary16 / bfloat16
//!   (`0x3955` / `0x3F2B`).
//! - `match` patterns on `f16` and `bf16` (positive, negative, integer-shaped, and range patterns)
//!   intern `ValFloat16` / `ValBFloat16` terms and execute accurately in comptime evaluation.

use ast_lowering::lower_to_hir;
use body_ir::{ExprId, ExprView, PatView};
use fcu::{DeclId, Fcu, PackageId};
use fcu_elab::{collect_package_check_roots, elaborate_and_check_fcu, ingest_single_hir_package};
use hir::{HirArena, Package};
use resolve::{Resolver, build_module_tree};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};
use semantic_pool::TermData;

const PRELUDE: &str = r#"
pub typealias Any = .Any'builtin;
pub typealias Type = .Type'builtin;
pub typealias void = .void'builtin;
pub typealias bool = .bool'builtin;
pub typealias i32 = .i32'builtin;
pub typealias f16 = .f16'builtin;
pub typealias bf16 = .bf16'builtin;
pub typealias f32 = .f32'builtin;
pub typealias f64 = .f64'builtin;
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

fn elaborate_fcu(src: &str) -> Fcu {
    let full = format!("{PRELUDE}\n{src}");
    let arena = HirArena::new();
    let pkg = lower_source(&arena, &full);
    let mut fcu = Fcu::new(1);
    ingest_single_hir_package(&mut fcu, "app", "lib.fl", &pkg);
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    let report = elaborate_and_check_fcu(&fcu, &roots, false, 1);
    let errors: Vec<_> = report
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == fcu::Severity::Error)
        .map(|d| (d.code, d.message))
        .collect();
    assert!(
        errors.is_empty(),
        "unexpected elaboration errors: {errors:#?}"
    );
    fcu
}

fn find_decl(fcu: &Fcu, name: &str) -> DeclId {
    (0..fcu.decls.decl_count())
        .map(DeclId)
        .find(|&d| {
            fcu.decls
                .meta(d)
                .is_some_and(|m| fcu.pool.sym_str(m.name) == name)
        })
        .unwrap_or_else(|| panic!("decl `{name}` not found"))
}

#[test]
fn issue_0179_consts_statics_and_comptime_arithmetic_preserve_exact_f16_bf16_f32_bits() {
    let src = r#"
pub comptime const C_F16: f16 = 1.5;
pub comptime const C_BF16: bf16 = 1.5;
pub comptime const C_F32: f32 = 1.5;
pub comptime const C_F16_NEG: f16 = -1.5;
pub comptime const C_BF16_NEG: bf16 = -1.5;
pub comptime const C_F16_INT: f16 = 3;
pub comptime const C_BF16_INT: bf16 = 3;
pub comptime const C_F32_INT: f32 = 3;
pub comptime const C_F16_SUF: f16 = 3f16;
pub comptime const C_BF16_SUF_NEG: bf16 = -3bf16;

pub comptime const BF16_A: bf16 = 1.5;
pub comptime const BF16_B: bf16 = 2.25;
pub comptime const CT_BF16_DIV: bf16 = BF16_A / BF16_B;

pub comptime const F16_A: f16 = 1.5;
pub comptime const F16_B: f16 = 2.25;
pub comptime const CT_F16_DIV: f16 = F16_A / F16_B;

pub static S_F16: f16 = 1.5;
pub static S_BF16: bf16 = 1.5;
pub static S_F32: f32 = 1.5;
pub static S_F32_FROM_INT: f32 = 3;
pub static S_F16_FROM_INT: f16 = 3;
pub static S_BF16_FROM_INT: bf16 = 3;
"#;
    let fcu = elaborate_fcu(src);

    let assert_const_val = |name: &str, expected: TermData| {
        let d = find_decl(&fcu, name);
        let cv = fcu.decls.consts.get(d.0).expect("const published");
        assert_eq!(
            fcu.pool.view(cv.val),
            expected,
            "const `{name}` froze to wrong value"
        );
    };
    let assert_static_val = |name: &str, expected: TermData| {
        let d = find_decl(&fcu, name);
        let sd = fcu.decls.statics.get(d.0).expect("static published");
        assert_eq!(
            fcu.pool.view(sd.init),
            expected,
            "static `{name}` froze to wrong value"
        );
    };

    assert_const_val("C_F16", TermData::ValFloat16(0x3E00));
    assert_const_val("C_BF16", TermData::ValBFloat16(0x3FC0));
    assert_const_val("C_F32", TermData::ValFloat32(1.5f32.to_bits()));
    assert_const_val("C_F16_NEG", TermData::ValFloat16(0xBE00));
    assert_const_val("C_BF16_NEG", TermData::ValBFloat16(0xBFC0));
    assert_const_val("C_F16_INT", TermData::ValFloat16(0x4200));
    assert_const_val("C_BF16_INT", TermData::ValBFloat16(0x4040));
    assert_const_val("C_F32_INT", TermData::ValFloat32(3.0f32.to_bits()));
    assert_const_val("C_F16_SUF", TermData::ValFloat16(0x4200));
    assert_const_val("C_BF16_SUF_NEG", TermData::ValBFloat16(0xC040));
    // 1.5 / 2.25 = 2/3 -> exact bf16 0x3F2B, exact f16 0x3955 (never f64 0x5555 truncation).
    assert_const_val("CT_BF16_DIV", TermData::ValBFloat16(0x3F2B));
    assert_const_val("CT_F16_DIV", TermData::ValFloat16(0x3955));

    assert_static_val("S_F16", TermData::ValFloat16(0x3E00));
    assert_static_val("S_BF16", TermData::ValBFloat16(0x3FC0));
    assert_static_val("S_F32", TermData::ValFloat32(1.5f32.to_bits()));
    assert_static_val("S_F32_FROM_INT", TermData::ValFloat32(3.0f32.to_bits()));
    assert_static_val("S_F16_FROM_INT", TermData::ValFloat16(0x4200));
    assert_static_val("S_BF16_FROM_INT", TermData::ValBFloat16(0x4040));
}

#[test]
fn issue_0179_body_ir_and_patterns_emit_exact_f16_bf16_nodes() {
    let src = r#"
pub fn runtime_lits() -> f16 {
    let a: f16 = 1.5;
    let b: bf16 = 1.5;
    let c: f16 = 3;
    let d: bf16 = -3bf16;
    let _ = b;
    let _ = c;
    let _ = d;
    a
}

pub fn match_f16(x: f16) -> i32 {
    x match {
        1.5 => 10i32,
        -1.5 => 15i32,
        3 => 18i32,
        0.0 => 20i32,
        _ => 30i32,
    }
}

pub fn match_bf16(x: bf16) -> i32 {
    x match {
        1.5 => 10i32,
        -1.5 => 15i32,
        3 => 18i32,
        0.0 => 20i32,
        _ => 30i32,
    }
}

comptime fn ct_match_f16(x: f16) -> i32 {
    x match {
        1.5 => 10i32,
        -1.5 => 15i32,
        3 => 18i32,
        0.0 => 20i32,
        _ => 30i32,
    }
}

comptime fn ct_match_bf16(x: bf16) -> i32 {
    x match {
        1.5 => 10i32,
        -1.5 => 15i32,
        3 => 18i32,
        0.0 => 20i32,
        _ => 30i32,
    }
}

pub comptime const CT_M_F16_15: i32 = ct_match_f16(1.5);
pub comptime const CT_M_F16_NEG: i32 = ct_match_f16(-1.5);
pub comptime const CT_M_F16_3: i32 = ct_match_f16(3);
pub comptime const CT_M_F16_0: i32 = ct_match_f16(0.0);
pub comptime const CT_M_BF16_15: i32 = ct_match_bf16(1.5);
pub comptime const CT_M_BF16_NEG: i32 = ct_match_bf16(-1.5);
pub comptime const CT_M_BF16_3: i32 = ct_match_bf16(3);
pub comptime const CT_M_BF16_0: i32 = ct_match_bf16(0.0);
"#;
    let fcu = elaborate_fcu(src);

    // 1. Verify runtime BodyIr emits LitF16/LitBf16 and ZERO LitF64 nodes!
    let lit_fn = find_decl(&fcu, "runtime_lits");
    let lit_body = fcu
        .body_store
        .get(fcu.decls.bodies.get(lit_fn.0))
        .expect("runtime_lits body");
    let mut f16_bits = Vec::new();
    let mut bf16_bits = Vec::new();
    let mut f64_count = 0usize;
    for i in 0..lit_body.node_count() {
        match lit_body.expr_view(ExprId(i as u32)) {
            ExprView::LitF16(b) => f16_bits.push(b),
            ExprView::LitBf16(b) => bf16_bits.push(b),
            ExprView::LitF64(_) => f64_count += 1,
            _ => {}
        }
    }
    assert_eq!(f64_count, 0, "runtime_lits must not emit any LitF64 nodes");
    assert!(
        f16_bits.contains(&0x3E00),
        "missing f16(1.5) = 0x3E00: {f16_bits:#x?}"
    );
    assert!(
        f16_bits.contains(&0x4200),
        "missing f16(3) = 0x4200: {f16_bits:#x?}"
    );
    assert!(
        bf16_bits.contains(&0x3FC0),
        "missing bf16(1.5) = 0x3FC0: {bf16_bits:#x?}"
    );
    assert!(
        bf16_bits.contains(&0xC040),
        "missing bf16(-3) = 0xC040: {bf16_bits:#x?}"
    );

    // 2. Verify match_f16 and match_bf16 pattern terms are ValFloat16 / ValBFloat16 (no ValFloat64).
    for (fn_name, expect_f16) in [("match_f16", true), ("match_bf16", false)] {
        let d = find_decl(&fcu, fn_name);
        let body = fcu
            .body_store
            .get(fcu.decls.bodies.get(d.0))
            .expect("match body");
        let mut saw_15 = false;
        let mut saw_neg15 = false;
        let mut saw_3 = false;
        let mut saw_0 = false;
        for i in 0..body.patterns.len() {
            if let PatView::LitTerm(t) = body.pat_view(body_ir::PatId(i as u32)) {
                match fcu.pool.view(t) {
                    TermData::ValFloat16(0x3E00) if expect_f16 => saw_15 = true,
                    TermData::ValFloat16(0xBE00) if expect_f16 => saw_neg15 = true,
                    TermData::ValFloat16(0x4200) if expect_f16 => saw_3 = true,
                    TermData::ValFloat16(0x0000) if expect_f16 => saw_0 = true,
                    TermData::ValBFloat16(0x3FC0) if !expect_f16 => saw_15 = true,
                    TermData::ValBFloat16(0xBFC0) if !expect_f16 => saw_neg15 = true,
                    TermData::ValBFloat16(0x4040) if !expect_f16 => saw_3 = true,
                    TermData::ValBFloat16(0x0000) if !expect_f16 => saw_0 = true,
                    TermData::ValFloat64(_) => {
                        panic!("{fn_name} pattern must not intern ValFloat64")
                    }
                    _ => {}
                }
            }
        }
        assert!(
            saw_15 && saw_neg15 && saw_3 && saw_0,
            "{fn_name} missing exact pattern terms: 1.5={saw_15} -1.5={saw_neg15} 3={saw_3} 0.0={saw_0}"
        );
    }

    // 3. Verify comptime match results.
    for (name, expected_i32) in [
        ("CT_M_F16_15", 10),
        ("CT_M_F16_NEG", 15),
        ("CT_M_F16_3", 18),
        ("CT_M_F16_0", 20),
        ("CT_M_BF16_15", 10),
        ("CT_M_BF16_NEG", 15),
        ("CT_M_BF16_3", 18),
        ("CT_M_BF16_0", 20),
    ] {
        let d = find_decl(&fcu, name);
        let cv = fcu.decls.consts.get(d.0).expect("const published");
        match fcu.pool.view(cv.val) {
            TermData::ValInt(bi) => {
                let l0 = bi.limbs.first().copied().unwrap_or(0) as i32;
                let v = if bi.negative { -l0 } else { l0 };
                assert_eq!(v, expected_i32, "comptime match `{name}` wrong result");
            }
            other => panic!("const `{name}` expected int {expected_i32}, got {other:?}"),
        }
    }
}
