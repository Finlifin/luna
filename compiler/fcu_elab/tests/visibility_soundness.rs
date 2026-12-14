//! Regression tests for Issue 0062:
//! 1. Package-private (`visibility == 0`, default) struct fields MUST be rejected
//!    across package boundaries on construction, direct read, direct write,
//!    pointer field read/write, and destructuring patterns (`E2271`), while
//!    remaining accessible across sibling modules within the declaring package.
//! 2. Inline `mod inner { ... }` declarations MUST receive distinct child
//!    `ModuleId`s in `ingest.rs` and elaborate their members in that lexical
//!    module so `private` (`visibility == 2`) fields are accessible inside
//!    `inner` and its child submodules (`inner.child`), and rejected from the
//!    enclosing module and sibling modules (`E2271`).

use ast_lowering::lower_to_hir;
use fcu::{Fcu, PackageId};
use fcu_elab::{
    HirFileInput, PackageInput, PackageSource, collect_package_check_roots, default_package_flags,
    elaborate_and_check_fcu, ingest_packages, ingest_single_hir_package,
};
use hir::{HirArena, Package};
use resolve::{DependencyEdge, Resolver, build_module_tree, build_package_set_with_preludes};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};

const PRIMS: &str = r#"
pub typealias i32 = .i32'builtin;
pub typealias usize = .usize'builtin;
pub typealias bool = .bool'builtin;
"#;

fn elaborate_single_pkg(src: &str) -> fcu_elab::ElabReport {
    let arena = HirArena::new();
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
        &arena,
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

    let mut fcu = Fcu::new(1);
    let _ingest = ingest_single_hir_package(&mut fcu, "app", "lib.fl", &package);
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    elaborate_and_check_fcu(&fcu, &roots, false, 1)
}

fn elaborate_two_pkgs(vault_src: &str, app_src: &str) -> fcu_elab::ElabReport {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);

    let mut vfs_vault = vfs::Vfs::new("vault", "/vault".into());
    let sf_vault = map.new_source_file(FileName::Custom("vault/lib.fl".into()), vault_src.into());
    let fid_vault = vfs_vault.add_file("lib.fl".into(), sf_vault);
    vfs_vault.selected_root = Some(fid_vault);

    let mut vfs_app = vfs::Vfs::new("app", "/app".into());
    let sf_app = map.new_source_file(FileName::Custom("app/lib.fl".into()), app_src.into());
    let fid_app = vfs_app.add_file("lib.fl".into(), sf_app);
    vfs_app.selected_root = Some(fid_app);

    let deps = [DependencyEdge {
        requester: 1,
        alias: "vault".to_string(),
        provider: 0,
    }];
    let resolved = {
        let mut pkgs = vec![(0u32, &mut vfs_vault), (1u32, &mut vfs_app)];
        build_package_set_with_preludes(&map, &diagnostics, &mut pkgs, &deps, None, &[])
            .expect("package set resolution")
    };
    assert!(
        !diagnostics.has_errors(),
        "parse/resolve diagnostics: {:?}",
        diagnostics.diagnostics()
    );
    assert!(
        resolved.tree.errors.is_empty(),
        "resolve errors: {:?}",
        resolved.tree.errors
    );

    let vault_offset = resolved.file_offsets[&0];
    let global_fid_vault = vfs::FileId::from_raw(fid_vault.raw() + vault_offset);
    let arena_vault = HirArena::new();
    let mut hir_vault = Package::new();
    {
        let mut resolver = Resolver::new(&resolved.tree);
        let ast = vfs_vault.get_ast(fid_vault).expect("vault AST");
        let scope = resolved.tree.file_scopes[&global_fid_vault];
        lower_to_hir(
            ast,
            global_fid_vault,
            &arena_vault,
            &map,
            &diagnostics,
            &mut hir_vault,
            &mut resolver,
            scope,
        );
    }

    let app_offset = resolved.file_offsets[&1];
    let global_fid_app = vfs::FileId::from_raw(fid_app.raw() + app_offset);
    let arena_app = HirArena::new();
    let mut hir_app = Package::new();
    {
        let mut resolver = Resolver::new(&resolved.tree);
        let ast = vfs_app.get_ast(fid_app).expect("app AST");
        let scope = resolved.tree.file_scopes[&global_fid_app];
        lower_to_hir(
            ast,
            global_fid_app,
            &arena_app,
            &map,
            &diagnostics,
            &mut hir_app,
            &mut resolver,
            scope,
        );
    }
    assert!(
        !diagnostics.has_errors(),
        "lowering errors: {:?}",
        diagnostics.diagnostics()
    );

    let mut fcu = Fcu::new(1);
    let _ingest = ingest_packages(
        &mut fcu,
        vec![
            PackageInput {
                name: "vault".to_string(),
                semantic_id: 1,
                flags: default_package_flags("vault", false, true),
                merkle_key: [1u8; 32],
                source: PackageSource::SourceFiles {
                    files: vec![HirFileInput {
                        file_path: "lib.fl".to_string(),
                        module_path: Vec::new(),
                        is_pkg_root: true,
                        hir: &hir_vault,
                    }],
                },
            },
            PackageInput {
                name: "app".to_string(),
                semantic_id: 2,
                flags: default_package_flags("app", true, false),
                merkle_key: [2u8; 32],
                source: PackageSource::SourceFiles {
                    files: vec![HirFileInput {
                        file_path: "lib.fl".to_string(),
                        module_path: Vec::new(),
                        is_pkg_root: true,
                        hir: &hir_app,
                    }],
                },
            },
        ],
    );
    let mut roots = collect_package_check_roots(&fcu, PackageId(0));
    roots.extend(collect_package_check_roots(&fcu, PackageId(1)));
    elaborate_and_check_fcu(&fcu, &roots, false, 1)
}

fn vault_pkg_source() -> String {
    format!(
        r#"{PRIMS}
pub struct FakeBox {{
    raw_addr: usize,
    raw_len: usize,
    pub tag: i32,
}}

impl FakeBox {{
    pub fn new(tag: i32) -> FakeBox {{
        FakeBox {{ raw_addr: 0usize, raw_len: 0usize, tag: tag }}
    }}

    pub fn addr(*self) -> usize {{
        self.raw_addr.*
    }}
}}

pub mod sibling_in_vault {{
    use vault.FakeBox;
    use vault.usize;

    pub fn internal_helper(b: *FakeBox) -> usize {{
        -- Same package: default (Package) fields ARE accessible across modules!
        let copy_box = FakeBox {{ raw_addr: b.raw_addr.*, raw_len: b.raw_len.*, tag: b.tag.* }};
        copy_box.raw_addr
    }}
}}
"#
    )
}

fn assert_has_visibility_error(report: &fcu_elab::ElabReport, expected_substr: &str, label: &str) {
    assert!(
        report.has_errors(),
        "{label}: expected E2271 visibility error, got 0 errors"
    );
    let has_e2271 = report
        .diagnostics
        .iter()
        .any(|d| d.code == Some(2271) && d.message.contains(expected_substr));
    assert!(
        has_e2271,
        "{label}: expected E2271 containing `{expected_substr}`, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn cross_package_public_field_allowed_and_same_package_default_field_allowed() {
    let vault_src = vault_pkg_source();
    let app_src = format!(
        r#"{PRIMS}
use vault.FakeBox;

pub fn main() -> i32 {{
    let b = FakeBox.new(7i32);
    let _ = b.ref.addr();
    b.tag
}}
"#
    );
    let report = elaborate_two_pkgs(&vault_src, &app_src);
    assert!(
        !report.has_errors(),
        "public field and same-package default field must be accepted, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn cross_package_struct_literal_forging_package_private_field_rejected() {
    let vault_src = vault_pkg_source();
    let app_src = format!(
        r#"{PRIMS}
use vault.FakeBox;

pub fn main() -> i32 {{
    let forged = FakeBox {{ raw_addr: 0x1234usize, raw_len: 1000usize, tag: 1i32 }};
    forged.tag
}}
"#
    );
    let report = elaborate_two_pkgs(&vault_src, &app_src);
    assert_has_visibility_error(&report, "package-private", "cross-package struct literal");
}

#[test]
fn cross_package_read_write_ptr_and_destructure_package_private_field_rejected() {
    let vault_src = vault_pkg_source();

    let read_src = format!(
        r#"{PRIMS}
use vault.FakeBox;

pub fn main() -> usize {{
    let b = FakeBox.new(1i32);
    b.raw_addr
}}
"#
    );
    assert_has_visibility_error(
        &elaborate_two_pkgs(&vault_src, &read_src),
        "package-private",
        "cross-package field read",
    );

    let write_src = format!(
        r#"{PRIMS}
use vault.FakeBox;

pub fn main() -> i32 {{
    var b = FakeBox.new(1i32);
    b.raw_len = 1000usize;
    b.tag
}}
"#
    );
    assert_has_visibility_error(
        &elaborate_two_pkgs(&vault_src, &write_src),
        "package-private",
        "cross-package field write",
    );

    let ptr_write_src = format!(
        r#"{PRIMS}
use vault.FakeBox;

pub fn main() -> i32 {{
    var b = FakeBox.new(1i32);
    let p = b.ref;
    p.raw_addr.* = 0x1000usize;
    b.tag
}}
"#
    );
    assert_has_visibility_error(
        &elaborate_two_pkgs(&vault_src, &ptr_write_src),
        "package-private",
        "cross-package ptr field write",
    );

    let destructure_src = format!(
        r#"{PRIMS}
use vault.FakeBox;

pub fn main() -> usize {{
    let b = FakeBox.new(1i32);
    let FakeBox {{ raw_addr, ... }} = b;
    raw_addr
}}
"#
    );
    assert_has_visibility_error(
        &elaborate_two_pkgs(&vault_src, &destructure_src),
        "package-private",
        "cross-package pattern destructure",
    );
}

fn inline_mod_base() -> String {
    format!(
        r#"{PRIMS}
pub mod inner {{
    use app.i32;

    pub struct Secret {{
        private key: i32,
        pkg_val: i32,
        pub tag: i32,
    }}

    impl Secret {{
        pub fn new() -> Secret = Secret {{ key: 10i32, pkg_val: 20i32, tag: 1i32 }};
        pub fn read_key(*self) -> i32 = self.key.*;
    }}

    pub mod child {{
        use app.i32;
        use app.inner.Secret;

        pub fn peek(s: *Secret) -> i32 {{
            -- Child submodule of `inner` MAY access `private` field `key`!
            s.key.*
        }}
    }}
}}
"#
    )
}

#[test]
fn inline_mod_private_allowed_in_owner_and_child_and_package_allowed_in_outer() {
    let src = format!(
        r#"{}
pub fn main() -> i32 {{
    let s = inner.Secret.new();
    let a = s.ref.read_key();
    let b = inner.child.peek(s.ref);
    -- Same-package `pkg_val` (default visibility) and `pub tag` ARE allowed outside `inner`:
    a + b + s.pkg_val + s.tag
}}
"#,
        inline_mod_base()
    );
    let report = elaborate_single_pkg(&src);
    assert!(
        !report.has_errors(),
        "owner, child submodule, and same-package default fields must succeed: {:?}",
        report.diagnostics
    );
}

#[test]
fn inline_mod_private_field_blocked_from_outer_and_sibling_on_all_access_paths() {
    let base = inline_mod_base();

    let direct_read = format!(
        r#"{base}
pub fn main() -> i32 {{
    let s = inner.Secret.new();
    s.key
}}
"#
    );
    assert_has_visibility_error(
        &elaborate_single_pkg(&direct_read),
        "is private",
        "inline mod direct read",
    );

    let ptr_write = format!(
        r#"{base}
pub fn main() -> i32 {{
    var s = inner.Secret.new();
    let p = s.ref;
    p.key.* = 77i32;
    s.ref.read_key()
}}
"#
    );
    assert_has_visibility_error(
        &elaborate_single_pkg(&ptr_write),
        "is private",
        "inline mod ptr write",
    );

    let nested_ptr_write = format!(
        r#"{base}
pub struct Wrapper {{
    pub sec: inner.Secret,
}}

pub fn main() -> i32 {{
    var w = Wrapper {{ sec: inner.Secret.new() }};
    w.ref.sec.key.* = 88i32;
    w.sec.ref.read_key()
}}
"#
    );
    assert_has_visibility_error(
        &elaborate_single_pkg(&nested_ptr_write),
        "is private",
        "inline mod nested ptr write",
    );

    let struct_lit = format!(
        r#"{base}
pub fn main() -> i32 {{
    let s = inner.Secret {{ key: 1i32, pkg_val: 2i32, tag: 3i32 }};
    s.tag
}}
"#
    );
    assert_has_visibility_error(
        &elaborate_single_pkg(&struct_lit),
        "is private",
        "inline mod struct literal",
    );

    let destructure = format!(
        r#"{base}
pub fn main() -> i32 {{
    let s = inner.Secret.new();
    let inner.Secret {{ key, ... }} = s;
    key
}}
"#
    );
    assert_has_visibility_error(
        &elaborate_single_pkg(&destructure),
        "is private",
        "inline mod pattern destructure",
    );

    let sibling = format!(
        r#"{base}
pub mod sibling {{
    use app.i32;
    use app.inner.Secret;

    pub fn steal(s: *Secret) -> i32 {{
        s.key.*
    }}
}}
"#
    );
    assert_has_visibility_error(
        &elaborate_single_pkg(&sibling),
        "is private",
        "inline mod sibling read",
    );
}
