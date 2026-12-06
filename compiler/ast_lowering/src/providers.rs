//! Provider registration for the `ast_lowering` pass.
//!
//! Call [`set_providers`] once at startup to register this crate's
//! implementations into the compiler's [`Providers`] dispatch table:
//!
//! ```ignore
//! ast_lowering::set_providers(&mut instance.db.providers);
//! ```
//!
//! This is step 4 of adding a new query (see `query::howto`). The
//! `hir_package` provider below is the live reference implementation.

use std::sync::Arc;

use hir::Package;
use middle::HirPackageBox;
use middle::queries::{Db, Providers};
use resolve::Resolver;

/// Synthesize directory-only modules for `scopes` and link child modules into
/// their parent `ModDef.items`.
fn synthesize_and_link_modules<'hir>(
    package: &mut Package<'hir>,
    arena: &'hir hir::HirArena,
    module_tree: &resolve::ModuleTree,
    scopes: &[&resolve::Scope],
) {
    let mut pending_identities = std::collections::BTreeSet::new();
    let missing: Vec<_> = scopes
        .iter()
        .copied()
        .filter(|scope| {
            package.definition_owner(scope.owner_def).is_none()
                && pending_identities.insert(scope.owner_def)
        })
        .collect();
    if !missing.is_empty() {
        // Publication also checks that generated module identities do not collide
        // with the resolver identities of already-lowered comptime parameters.
        let mut publication_fuel = missing
            .len()
            .saturating_mul(4)
            .saturating_add(package.staged_parameter_definitions.len())
            .saturating_add(1);
        let mut generated = hir::definitions::DefinitionBatch::new(package);
        for scope in missing {
            let owner = generated
                .reserve()
                .expect("generated module owner identity exhausted");
            let item = arena.alloc_item(hir::Item {
                owner_id: owner,
                ident: hir::common::Ident::new(scope.name.unwrap(), rustc_span::DUMMY_SP),
                kind: hir::ItemKind::Mod(hir::item::ModDef { items: Vec::new() }),
                span: rustc_span::DUMMY_SP,
            });
            generated
                .define(
                    hir::owner::OwnerInfo {
                        node: hir::owner::OwnerNode::Item(item),
                        nodes: hir::owner::OwnerNodes::new(),
                    },
                    Some(scope.owner_def),
                    None,
                )
                .expect("generated module owner must belong to its publication batch");
        }
        generated
            .publish(&mut publication_fuel)
            .expect("resolved generated modules must have complete unique identities");
    }
    for scope in scopes {
        let Some(owner) = package.definition_owner(scope.owner_def) else {
            continue;
        };
        let mut item = package.owner(owner).unwrap().node.expect_item().clone();
        let mut changed = false;
        if let hir::ItemKind::Mod(module) = &mut item.kind {
            for child in &scope.children {
                let child = module_tree.scope_tree.get(*child).unwrap();
                if matches!(child.kind, resolve::scope::ScopeKind::Module) {
                    if let Some(child_owner) = package.definition_owner(child.owner_def)
                        && !module.items.contains(&child_owner)
                    {
                        module.items.push(child_owner);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            package.insert_owner(
                owner,
                hir::owner::OwnerInfo {
                    node: hir::owner::OwnerNode::Item(arena.alloc_item(item)),
                    nodes: hir::owner::OwnerNodes::new(),
                },
            );
        }
    }
}

/// Lower downstream files, synthesize downstream directory modules, and link
/// templates for downstream owners (or all owners when not loaded from base).
#[allow(clippy::too_many_arguments)]
fn finish_downstream<'hir>(
    input: &middle::HirQueryInput,
    upstream_pkgs: &std::collections::HashSet<u32>,
    all_mod_scopes: &[&resolve::Scope],
    package: &mut Package<'hir>,
    arena: &'hir hir::HirArena,
    loaded_from_base: bool,
) {
    let source_map = input.source_map();
    let diag_ctx = input.diag_ctx();
    let mut resolver = Resolver::new(&input.module_tree);
    let upstream_end = if !upstream_pkgs.is_empty() {
        let end = package.num_defs() as u32;
        package.upstream_owner_end = Some(end);
        end
    } else {
        0
    };

    package.reserve_definition_prefix(resolver.next_definition_index());
    crate::populate_module_provenance_filtered(
        package,
        resolver.scope_tree(),
        loaded_from_base.then_some(upstream_pkgs),
    );
    crate::lower_file_only_to_hir(
        input.ast(),
        input.file_id(),
        arena,
        source_map,
        diag_ctx,
        package,
        &mut resolver,
        input.file_scope(),
    );

    let root = package.root_mod;
    for (file_id, ast, scope) in &input.additional_files {
        crate::lower_file_only_to_hir(
            ast,
            *file_id,
            arena,
            source_map,
            diag_ctx,
            package,
            &mut resolver,
            *scope,
        );
    }
    package.root_mod = root;
    if upstream_pkgs.is_empty() {
        synthesize_and_link_modules(package, arena, &input.module_tree, all_mod_scopes);
    } else {
        let downstream_scopes: Vec<_> = all_mod_scopes
            .iter()
            .copied()
            .filter(|s| !upstream_pkgs.contains(&s.owner_def.pkg))
            .collect();
        synthesize_and_link_modules(package, arena, &input.module_tree, &downstream_scopes);
    }

    let min_link_owner = if loaded_from_base { upstream_end } else { 0 };
    crate::test_templates::link_from_owner(package, arena, diag_ctx, min_link_owner);
    crate::function_templates::link_from_owner(package, arena, diag_ctx, min_link_owner);
}

/// Provider for the `hir_package` query.
///
/// Reads all inputs from `db.hir_input()`, runs `lower_to_hir`, and returns
/// the resulting HIR package wrapped in `HirPackageBox`.
fn lower_package_ast(db: &Db) -> Arc<HirPackageBox> {
    let input = db
        .hir_input()
        .expect("hir_package: hir_input not set — call db.set_hir_input(...) first");

    let source_map = input.source_map();
    let diag_ctx = input.diag_ctx();

    let upstream_pkgs: std::collections::HashSet<u32> =
        input.upstream_package_ids.iter().copied().collect();

    let all_mod_scopes: Vec<_> = input
        .module_tree
        .scope_tree
        .iter()
        .filter(|scope| {
            matches!(
                scope.kind,
                resolve::scope::ScopeKind::Package | resolve::scope::ScopeKind::Module
            )
        })
        .collect();

    if let Some(mut predecoded) = input
        .predecoded_hir_base
        .lock()
        .expect("predecoded_hir_base lock")
        .take()
    {
        predecoded.with_mut(|package, arena| {
            finish_downstream(
                &input,
                &upstream_pkgs,
                &all_mod_scopes,
                package,
                arena,
                true,
            );
        });
        return Arc::new(predecoded);
    }

    Arc::new(HirPackageBox::new(|arena| {
        let mut resolver = Resolver::new(&input.module_tree);
        let mut loaded_from_base = false;
        let mut package = if let Some(base_bytes) = &input.upstream_hir_base {
            match hir::codec::decode_hir_base(
                Arc::clone(base_bytes),
                arena,
                Some(input.upstream_source_end_pos),
                input.materialize_hir_base_bodies,
            ) {
                Ok(pkg) => {
                    loaded_from_base = true;
                    pkg
                }
                Err(_) => Package::new(),
            }
        } else {
            Package::new()
        };

        if !loaded_from_base {
            if !upstream_pkgs.is_empty() {
                // Keep the closed-upstream prefix strictly independent of any
                // downstream package's scopes or resolver DefId count so that
                // upstream derivation expansion and cached `FLHB` artifacts are
                // bit-for-bit deterministic across all downstream consumers.
                package.reserve_definition_prefix(
                    input
                        .upstream_def_count
                        .unwrap_or_else(|| resolver.next_definition_index()),
                );
                crate::populate_module_provenance_for_pkgs(
                    &mut package,
                    resolver.scope_tree(),
                    &upstream_pkgs,
                );
                for (file_id, ast, scope) in &input.prefix_files {
                    crate::lower_file_only_to_hir(
                        ast,
                        *file_id,
                        arena,
                        source_map,
                        diag_ctx,
                        &mut package,
                        &mut resolver,
                        *scope,
                    );
                }
            } else {
                for (file_id, ast, scope) in &input.prefix_files {
                    crate::lower_to_hir(
                        ast,
                        *file_id,
                        arena,
                        source_map,
                        diag_ctx,
                        &mut package,
                        &mut resolver,
                        *scope,
                    );
                }
            }
            if !upstream_pkgs.is_empty() {
                let upstream_scopes: Vec<_> = all_mod_scopes
                    .iter()
                    .copied()
                    .filter(|s| upstream_pkgs.contains(&s.owner_def.pkg))
                    .collect();
                synthesize_and_link_modules(
                    &mut package,
                    arena,
                    &input.module_tree,
                    &upstream_scopes,
                );
                if !diag_ctx.has_errors() {
                    crate::test_templates::link(&mut package, arena, diag_ctx);
                    crate::function_templates::link(&mut package, arena, diag_ctx);
                }
                let mut derive_failed = false;
                if !diag_ctx.has_errors()
                    && let Some(expander) = &input.upstream_derive_expander
                {
                    match expander(&package, arena) {
                        Ok(Some(expanded)) => {
                            package = expanded;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            *input
                                .upstream_derive_error
                                .lock()
                                .expect("upstream_derive_error lock") = Some(err);
                            derive_failed = true;
                        }
                    }
                }
                if !derive_failed
                    && let Some(slot) = &input.captured_hir_base
                    && !diag_ctx.has_errors()
                    && let Ok(encoded) =
                        hir::codec::encode_hir_base(&package, input.upstream_source_end_pos)
                {
                    *slot.lock().expect("hir_base capture lock") = Some(encoded);
                }
            }
        }
        let upstream_templates_linked = loaded_from_base || !upstream_pkgs.is_empty();
        finish_downstream(
            &input,
            &upstream_pkgs,
            &all_mod_scopes,
            &mut package,
            arena,
            upstream_templates_linked,
        );
        package
    }))
}

/// Register `ast_lowering` providers into the compiler's dispatch table.
///
/// Must be called **before** issuing any HIR queries.
pub fn set_providers(providers: &mut Providers) {
    providers.hir_package = lower_package_ast;
}
