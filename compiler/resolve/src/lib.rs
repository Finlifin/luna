//! # Early Name Resolution
//!
//! This crate implements **early name resolution** for the Flurry compiler.
//! It runs after parsing (AST construction) and before HIR lowering.
//!
//! ## Two-phase design
//!
//! 1. **Build phase** ([`build_module_tree`]) – scans the VFS, parses `.fl`
//!    files, constructs the scope tree, and resolves `use` imports in a
//!    fixpoint loop.  Produces a [`ModuleTree`].
//!
//! 2. **Query phase** ([`Resolver`]) – borrows the immutable `ModuleTree`
//!    and answers name/path resolution queries from the AST lowering pass.
//!    Unresolvable names are reported as errors immediately.
//!
//! ## Architecture
//!
//! ```text
//!   resolve crate
//!   ├── ids            – DefId, ScopeId and related identifiers
//!   ├── binding        – Binding / Resolution descriptors
//!   ├── scope          – Scope tree nodes
//!   ├── rib            – Rib & RibStack for lexical resolution
//!   ├── import         – ImportDirective / ResolvedImport types
//!   ├── impl_directive – ImplDirective collected during scan
//!   ├── item_scope     – Per-scope item/import collection
//!   ├── scanner        – VFS scanner + AST scanner
//!   ├── module_builder – Build phase: scope tree construction + import resolution
//!   ├── resolver       – Query phase: name resolution for AST lowering
//!   └── error          – ResolveError diagnostics
//! ```
//!
//! The public entry point is [`build_module_tree`] followed by
//! [`Resolver::new`].

pub mod base_codec;
pub mod binding;
pub mod deferred;
pub mod error;
pub mod export_slot;
pub mod ids;
pub mod impl_directive;
pub mod import;
pub mod item_scope;
pub mod module_builder;
pub mod resolver;
pub mod rib;
pub mod scanner;
pub mod scope;

pub use base_codec::{
    BaseCodecError, decode_package_set_base, encode_package_set_base,
    encode_package_set_base_for_downstream,
};
pub use binding::{Binding, BindingKind, Resolution};
pub use error::{ResolveError, ResolveResult};
pub use export_slot::{
    ExportSlot, ExportSlotKey, ExportSlotTable, NegativeExportDep, format_negative_export_deps,
    is_invalidated_by_export_change,
};
pub use ids::{DefId, ScopeId};
pub use impl_directive::{ImplDirective, ImplKind};
pub use import::{ImportDirective, ImportKind};
pub use item_scope::ItemScope;
pub use module_builder::{
    DependencyEdge, ModuleTree, PackageSetBase, PackageSetTree, build_module_tree,
    build_package_set, build_package_set_base, build_package_set_with_builtin,
    build_package_set_with_preludes, extend_package_set_with_downstream,
    validate_package_dependencies,
};
pub use resolver::Resolver;
pub use rib::{Rib, RibKind, RibStack};
pub use scope::Scope;

/// Unspellable source name: test labels do not enter the ordinary value namespace.
pub fn test_definition_name(
    file: vfs::FileId,
    node: ast::NodeIndex,
    label: Option<symbol::Symbol>,
) -> symbol::Symbol {
    symbol::Symbol::intern(&format!(
        "$test${}${}${}",
        file.raw(),
        node,
        label.map(|s| s.as_str().to_owned()).unwrap_or_default()
    ))
}
