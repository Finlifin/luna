//! Semantic declaration lookup bound to one immutable source package view.
use super::*;
use std::{collections::HashSet, sync::Arc};

pub(super) struct SourceDeclarations<'a, 'h> {
    package: &'a hir::Package<'h>,
    owners: Arc<BTreeMap<DeclarationId, OwnerId>>,
    case_names: Arc<HashSet<hir::common::Symbol>>,
    pub(super) nominal_context: crate::ptc::Context,
}

pub(super) fn nominal_kind(item: &ItemKind<'_>) -> Option<nir::NominalKind> {
    Some(match item {
        ItemKind::Struct(_) => nir::NominalKind::Struct,
        ItemKind::Enum(_) => nir::NominalKind::Enum,
        ItemKind::Newtype(..) => nir::NominalKind::Newtype,
        _ => return None,
    })
}

impl<'a, 'h> SourceDeclarations<'a, 'h> {
    pub(super) fn new(
        package: &'a hir::Package<'h>,
        identities: &BTreeMap<u32, u64>,
        fuel: &mut u64,
    ) -> Result<Self, Error> {
        // owners() also walks vacant dense slots. Account for the full source
        // view before iterating or allocating any lookup entries.
        *fuel = fuel.checked_sub(package.num_defs() as u64).ok_or_else(|| {
            error(
                rustc_span::DUMMY_SP,
                "source declaration index budget exhausted",
            )
        })?;
        let mut owners = BTreeMap::new();
        let mut case_names = HashSet::new();
        let mut nominal_context = crate::ptc::Context::default();
        for (owner, info) in package.owners() {
            let item = info.node.expect_item();
            if matches!(item.kind, ItemKind::Case(..)) {
                case_names.insert(item.ident.name);
            }
            // Imports and `impl use` mounts have syntax owners, not a new
            // declaration identity. Their dense indices can coincide with
            // resolver declaration indices.
            if matches!(item.kind, ItemKind::Use(_) | ItemKind::ImplUse(_)) {
                continue;
            }
            let identity = declaration(package, identities, owner);
            if let Some(kind) = nominal_kind(&item.kind) {
                nominal_context.admit_nominal_kind(identity, kind);
            }
            if owners.insert(identity, owner).is_some() {
                return Err(error(
                    item.span,
                    format!("duplicate source declaration identity {identity}"),
                ));
            }
        }
        Ok(Self {
            package,
            owners: Arc::new(owners),
            case_names: Arc::new(case_names),
            nominal_context,
        })
    }

    pub(super) fn rebind_package<'b>(&self, package: &'b hir::Package<'h>) -> SourceDeclarations<'b, 'h> {
        SourceDeclarations {
            package,
            owners: Arc::clone(&self.owners),
            case_names: Arc::clone(&self.case_names),
            nominal_context: self.nominal_context.clone(),
        }
    }

    pub(super) fn has_case_name(&self, name: hir::common::Symbol) -> bool {
        self.case_names.contains(&name)
    }

    pub(super) fn owner(&self, identity: DeclarationId) -> Option<OwnerId> {
        self.owners.get(&identity).copied()
    }

    pub(super) fn item(&self, identity: DeclarationId) -> Option<&'h hir::Item<'h>> {
        self.package.item(self.owner(identity)?)
    }
}

impl std::fmt::Display for SourceDeclarations<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("(source-declarations")?;
        for (identity, owner) in self.owners.iter() {
            write!(
                f,
                " (declaration {identity} (owner {}))",
                owner.def_id.raw()
            )?;
        }
        f.write_str(")")
    }
}

#[cfg(test)]
mod tests;
