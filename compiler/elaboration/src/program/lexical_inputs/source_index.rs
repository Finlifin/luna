//! Immutable source topology, shared only within one checked HIR view.
use super::*;
use std::sync::{Arc, OnceLock};

/// This is a source index, not a selected implementation or dependency result.
/// Retaining the package borrow makes the indexed view explicit; expansion or
/// another package must construct its own index even when owner IDs coincide.
pub(in crate::program) struct SourceProtocolIndex<'a, 'h> {
    package: &'a hir::Package<'h>,
    parents: Arc<OnceLock<BTreeMap<OwnerId, BTreeSet<OwnerId>>>>,
    trait_members: Arc<OnceLock<BTreeMap<OwnerId, OwnerId>>>,
}

impl<'a, 'h> SourceProtocolIndex<'a, 'h> {
    pub(in crate::program) fn new(package: &'a hir::Package<'h>) -> Self {
        Self {
            package,
            parents: Arc::new(OnceLock::new()),
            trait_members: Arc::new(OnceLock::new()),
        }
    }

    pub(in crate::program) fn rebind_package<'b>(
        &self,
        package: &'b hir::Package<'h>,
    ) -> SourceProtocolIndex<'b, 'h> {
        SourceProtocolIndex {
            package,
            parents: Arc::clone(&self.parents),
            trait_members: Arc::clone(&self.trait_members),
        }
    }

    /// A trait member inherits the declaration telescope independently of
    /// selected impl ownership and the current substitution for Self.
    pub(in crate::program) fn trait_parent(
        &self,
        member: OwnerId,
        mut charge: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<OwnerId>, Error> {
        if self.trait_members.get().is_none() {
            let mut members = BTreeMap::new();
            for (owner, info) in self.package.owners() {
                charge()?;
                if let ItemKind::Trait(definition) = &info.node.expect_item().kind {
                    for member in &definition.items {
                        charge()?;
                        members.insert(*member, owner);
                    }
                }
            }
            // A failed scan never publishes an incomplete scope relation.
            let _ = self.trait_members.set(members);
        }
        charge()?;
        Ok(self.trait_members.get().unwrap().get(&member).copied())
    }

    pub(in crate::program) fn for_parent(
        &self,
        parent: OwnerId,
        fuel: &mut usize,
        span: Span,
    ) -> Result<Option<&BTreeSet<OwnerId>>, Error> {
        fn charge(fuel: &mut usize, span: Span) -> Result<(), Error> {
            *fuel = fuel
                .checked_sub(1)
                .ok_or_else(|| error(span, "lexical protocol index budget exhausted"))?;
            Ok(())
        }

        if self.parents.get().is_none() {
            let mut parents = BTreeMap::<_, BTreeSet<_>>::new();
            for (&child, &owner) in &self.package.lexical_parents {
                charge(fuel, span)?;
                let item = self.package.item(child).ok_or_else(|| {
                    error(span, "lexical protocol index awaits a source declaration")
                })?;
                if matches!(item.kind, ItemKind::Impl(_) | ItemKind::Derive(_)) {
                    parents.entry(owner).or_default().insert(child);
                }
            }
            // Only a complete topology is reusable. An exhausted scan leaves
            // no partial index, and its consumed work is not rolled back.
            let _ = self.parents.set(parents);
        }
        charge(fuel, span)?;
        Ok(self.parents.get().unwrap().get(&parent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hir::{HirArena, HirId, Ident, Item, OwnerInfo, OwnerNode, OwnerNodes, Symbol};
    use rustc_span::DUMMY_SP;

    fn add<'h>(package: &mut hir::Package<'h>, arena: &'h HirArena, kind: ItemKind<'h>) -> OwnerId {
        let owner = package.alloc_owner_id();
        let item = arena.alloc_item(Item {
            owner_id: owner,
            ident: Ident::new(Symbol::intern("item"), DUMMY_SP),
            span: DUMMY_SP,
            kind,
        });
        package.insert_owner(
            owner,
            OwnerInfo {
                node: OwnerNode::Item(item),
                nodes: OwnerNodes::new(),
            },
        );
        owner
    }

    fn fixture(
        arena: &HirArena,
        unrelated: usize,
    ) -> (hir::Package<'_>, OwnerId, OwnerId, BTreeSet<OwnerId>) {
        let mut package = hir::Package::new();
        let declaration = || {
            ItemKind::FnDeclaration(hir::FnSig {
                params: &[],
                return_ty: None,
                return_bind: None,
                return_binding: None,
                modifiers: Default::default(),
                clause_params: &[],
                clause_constraints: &[],
                span: DUMMY_SP,
            })
        };
        let parent = add(&mut package, arena, declaration());
        let other = add(&mut package, arena, declaration());
        let ty = arena.alloc_expr(Expr {
            hir_id: HirId::make_owner(parent),
            kind: H::TyType,
            span: DUMMY_SP,
        });
        let implementation = || {
            ItemKind::Impl(hir::item::ImplDef {
                generation_trait: None,
                phase: hir::item::ImplementationPhase::Runtime,
                self_ty: ty,
                trait_ref: None,
                clause_params: &[],
                clause_constraints: &[],
                items: vec![],
            })
        };
        let first = add(&mut package, arena, implementation());
        let second = add(
            &mut package,
            arena,
            ItemKind::Derive(hir::item::DeriveRequest {
                phase: hir::item::ImplementationPhase::Runtime,
                targets: arena.alloc_derive_target_slice([hir::item::DeriveTarget {
                    trait_ref: ty,
                    strategy: None,
                }]),
                self_ty: ty,
                clause_params: &[],
                clause_constraints: &[],
            }),
        );
        package.lexical_parents.insert(first, parent);
        package.lexical_parents.insert(second, parent);
        let elsewhere = add(&mut package, arena, implementation());
        package.lexical_parents.insert(elsewhere, other);
        // A global impl is not a contribution to either local scope.
        add(&mut package, arena, implementation());
        for _ in 0..unrelated {
            let child = add(&mut package, arena, declaration());
            package.lexical_parents.insert(child, other);
        }
        (package, parent, other, BTreeSet::from([first, second]))
    }

    #[test]
    fn trait_scope_index_is_bounded_and_owned_by_its_source_view() {
        let arena = HirArena::new();
        let (mut package, member, other, _) = fixture(&arena, 64);
        let trait_kind = |items| {
            ItemKind::Trait(hir::item::TraitDef {
                comptime_only: false,
                super_traits: None,
                clause_params: &[],
                clause_constraints: &[],
                items,
            })
        };
        let parent = add(&mut package, &arena, trait_kind(vec![member]));
        let index = SourceProtocolIndex::new(&package);
        let lookup = |index: &SourceProtocolIndex<'_, '_>, member, fuel: &mut usize| {
            index.trait_parent(member, || {
                *fuel = fuel
                    .checked_sub(1)
                    .ok_or_else(|| error(DUMMY_SP, "budget exhausted"))?;
                Ok(())
            })
        };
        assert!(lookup(&index, member, &mut 10).is_err());
        assert!(index.trait_members.get().is_none());
        assert_eq!(lookup(&index, member, &mut 1000).unwrap(), Some(parent));
        assert!(lookup(&index, member, &mut 0).is_err());
        assert_eq!(lookup(&index, member, &mut 1).unwrap(), Some(parent));
        assert_eq!(lookup(&index, other, &mut 1).unwrap(), None);

        let mut successor = package.clone();
        let replacement = arena.alloc_item(Item {
            owner_id: parent,
            ident: Ident::new(Symbol::intern("item"), DUMMY_SP),
            span: DUMMY_SP,
            kind: trait_kind(vec![other]),
        });
        successor.insert_owner(
            parent,
            OwnerInfo {
                node: OwnerNode::Item(replacement),
                nodes: OwnerNodes::new(),
            },
        );
        let fresh = SourceProtocolIndex::new(&successor);
        assert_eq!(lookup(&fresh, member, &mut 1000).unwrap(), None);
        assert_eq!(lookup(&fresh, other, &mut 1).unwrap(), Some(parent));
        assert_eq!(lookup(&index, member, &mut 1).unwrap(), Some(parent));
    }

    #[test]
    fn warm_lookup_does_not_rescan_unrelated_declarations() {
        for unrelated in [0, 4096] {
            let arena = HirArena::new();
            let (package, parent, other, expected) = fixture(&arena, unrelated);
            let index = SourceProtocolIndex::new(&package);
            assert_eq!(
                index.for_parent(parent, &mut 10_000, DUMMY_SP).unwrap(),
                Some(&expected)
            );
            // The warm operation has a fixed budget regardless of package size.
            let mut fuel = 1;
            assert_eq!(
                index.for_parent(parent, &mut fuel, DUMMY_SP).unwrap(),
                Some(&expected)
            );
            assert_eq!(fuel, 0);
            assert_eq!(
                index
                    .for_parent(other, &mut 1, DUMMY_SP)
                    .unwrap()
                    .unwrap()
                    .len(),
                1
            );
            assert!(
                index
                    .for_parent(OwnerId::INVALID, &mut 1, DUMMY_SP)
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn exhausted_construction_publishes_no_partial_topology_and_can_retry() {
        let arena = HirArena::new();
        let (package, parent, _, expected) = fixture(&arena, 64);
        let index = SourceProtocolIndex::new(&package);
        let mut fuel = 10;
        assert!(
            index
                .for_parent(parent, &mut fuel, DUMMY_SP)
                .unwrap_err()
                .message
                .contains("lexical protocol index budget exhausted")
        );
        assert_eq!(fuel, 0);
        assert!(index.parents.get().is_none());
        assert!(index.for_parent(parent, &mut 1, DUMMY_SP).is_err());
        assert!(index.parents.get().is_none());
        assert_eq!(
            index.for_parent(parent, &mut 1000, DUMMY_SP).unwrap(),
            Some(&expected)
        );
        assert!(index.for_parent(parent, &mut 0, DUMMY_SP).is_err());
        assert_eq!(
            index.for_parent(parent, &mut 1, DUMMY_SP).unwrap(),
            Some(&expected)
        );
    }

    #[test]
    fn identical_owner_numbers_in_a_new_view_have_independent_indices() {
        let arena = HirArena::new();
        let (package, parent, _, expected) = fixture(&arena, 0);
        let original = SourceProtocolIndex::new(&package);
        assert_eq!(
            original.for_parent(parent, &mut 100, DUMMY_SP).unwrap(),
            Some(&expected)
        );
        let mut changed = package.clone();
        for child in &expected {
            changed.lexical_parents.remove(child);
        }
        let successor = SourceProtocolIndex::new(&changed);
        assert!(
            successor
                .for_parent(parent, &mut 100, DUMMY_SP)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            original.for_parent(parent, &mut 1, DUMMY_SP).unwrap(),
            Some(&expected)
        );
    }

    #[test]
    fn missing_source_declarations_do_not_become_absence_evidence() {
        let arena = HirArena::new();
        let (mut package, parent, _, expected) = fixture(&arena, 0);
        let pending = package.alloc_owner_id();
        package.lexical_parents.insert(pending, parent);
        let index = SourceProtocolIndex::new(&package);
        assert!(
            index
                .for_parent(parent, &mut 100, DUMMY_SP)
                .unwrap_err()
                .message
                .contains("awaits a source declaration")
        );
        assert!(index.parents.get().is_none());
        let mut repaired = package.clone();
        let item = arena.alloc_item(Item {
            owner_id: pending,
            ident: Ident::new(Symbol::intern("pending"), DUMMY_SP),
            span: DUMMY_SP,
            kind: package
                .item(*expected.first().unwrap())
                .unwrap()
                .kind
                .clone(),
        });
        repaired.insert_owner(
            pending,
            OwnerInfo {
                node: OwnerNode::Item(item),
                nodes: OwnerNodes::new(),
            },
        );
        let repaired_index = SourceProtocolIndex::new(&repaired);
        let mut completed = expected;
        completed.insert(pending);
        assert_eq!(
            repaired_index
                .for_parent(parent, &mut 100, DUMMY_SP)
                .unwrap(),
            Some(&completed)
        );
        assert!(index.for_parent(parent, &mut 100, DUMMY_SP).is_err());
    }
}
