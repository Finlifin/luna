//! Fresh declarations for copied template code, including their lexical world.
//! The enclosing expansion owns an unpublished package fork until checking.
use super::*;
use hir::common::DefId;

#[derive(Default)]
pub(super) struct Locals<'h> {
    owners: BTreeMap<OwnerId, OwnerId>,
    parents: BTreeMap<OwnerId, OwnerId>,
    completed: BTreeSet<OwnerId>,
    items: Vec<(OwnerId, DefId, hir::OwnerInfo<'h>)>,
    attributes: Vec<hir::DeferredDefinitionAttribute<'h>>,
    staged: Vec<(HirId, DefId)>,
}

impl<'h> Rebind<'_, 'h> {
    pub(super) fn prepare_local_definitions(
        &mut self,
        package: &mut Package<'h>,
        template: &Expr<'h>,
        instance: OwnerId,
    ) -> Result<(), Error> {
        let head = if let E::NFApplication(head, _) = template.kind {
            head
        } else {
            template
        };
        let E::ResolvedDef { def_id, .. } = head.kind else {
            return Ok(());
        };
        let Some(root) = self.source.definition_owner(def_id) else {
            return Ok(());
        };
        let mut children: std::collections::BTreeMap<OwnerId, Vec<OwnerId>> = Default::default();
        for (&child, &parent) in &self.source.lexical_parents {
            self.charge(template.span, 0)?;
            children.entry(parent).or_default().push(child);
        }
        for entries in children.values_mut() {
            entries.sort();
        }
        let mut staged: BTreeMap<OwnerId, Vec<DefId>> = BTreeMap::new();
        for (&parameter, &identity) in &self.source.staged_parameter_definitions {
            self.charge(template.span, 0)?;
            staged.entry(parameter.owner).or_default().push(identity);
        }
        let mut pending = vec![(root, instance)];
        let mut next = package.next_definition_index();
        while let Some((old_parent, new_parent)) = pending.pop() {
            for &old in children.get(&old_parent).into_iter().flatten() {
                self.charge(template.span, 0)?;
                if self.locals.owners.contains_key(&old) {
                    return Err(error(template.span, "cyclic template lexical definitions"));
                }
                let new = package.alloc_owner_id();
                self.locals.owners.insert(old, new);
                self.locals.parents.insert(new, new_parent);
                let item = self
                    .source
                    .item(old)
                    .ok_or_else(|| error(template.span, "missing template local definition"))?;
                let definition = self
                    .source
                    .owner_definition(old)
                    .ok_or_else(|| error(item.span, "template local definition has no identity"))?;
                let mut identities = vec![definition];
                identities.extend(
                    hir::definitions::declared_clause_parameters(item)
                        .iter()
                        .filter_map(|p| p.definition),
                );
                identities.extend(staged.get(&old).into_iter().flatten().copied());
                identities.sort_by_key(|id| (id.pkg, id.index));
                identities.dedup();
                for identity in identities {
                    self.charge(item.span, 0)?;
                    let fresh = DefId {
                        pkg: identity.pkg,
                        index: next,
                    };
                    next = next
                        .checked_add(1)
                        .ok_or_else(|| error(item.span, "template local identity exhausted"))?;
                    self.definitions.insert(identity, fresh);
                }
                pending.push((old, new));
            }
        }
        package.reserve_definition_prefix(next);
        Ok(())
    }

    pub(super) fn local_definition(
        &mut self,
        old: OwnerId,
        span: rustc_span::Span,
        depth: usize,
    ) -> Result<OwnerId, Error> {
        let item = self
            .source
            .item(old)
            .ok_or_else(|| error(span, "missing template local definition"))?;
        self.charge(item.span, depth)?;
        let new = self.locals.owners.get(&old).copied().ok_or_else(|| {
            error(
                item.span,
                "local definition cloning requires a template lexical scope",
            )
        })?;
        if !self.locals.completed.insert(old) {
            return Ok(new);
        }
        let previous = std::mem::replace(&mut self.namespace, new);
        let result = self.clone_local_item(item, new, depth + 1);
        self.namespace = previous;
        result?;
        Ok(new)
    }

    fn clone_local_item(
        &mut self,
        item: &hir::Item<'h>,
        owner: OwnerId,
        depth: usize,
    ) -> Result<(), Error> {
        let old = item.owner_id;
        let mut cloned = item.clone();
        cloned.owner_id = owner;
        let mut nodes = hir::OwnerNodes::new();
        cloned.kind = match &item.kind {
            ItemKind::Fn(sig, _) | ItemKind::FnDeclaration(sig)
                if !sig.modifiers.is_function_template =>
            {
                let mut sig = sig.clone();
                sig.clause_params = self.clauses(sig.clause_params)?;
                let mut params = Vec::new();
                for param in sig.params {
                    self.charge(param.span, depth)?;
                    let cloned = self.parameter(param, depth)?;
                    if let Some(id) = self.source.staged_parameter_definitions.get(&param.hir_id) {
                        let identity = self.definitions.get(id).copied().ok_or_else(|| {
                            error(param.span, "missing cloned staged parameter identity")
                        })?;
                        self.locals.staged.push((cloned.hir_id, identity));
                    }
                    let node = self
                        .arena
                        .alloc_param(hir::body::BodyParam::from_fn_param(&cloned));
                    nodes.insert(
                        cloned.hir_id.local_id,
                        hir::ItemLocalId::new(0),
                        hir::Node::Param(node),
                    );
                    params.push(cloned);
                }
                sig.params = self.arena.alloc_fn_param_slice(params);
                sig.return_ty = sig
                    .return_ty
                    .map(|value| self.expr(value, depth))
                    .transpose()?;
                sig.return_binding = sig.return_binding.map(|id| self.id(id));
                sig.clause_constraints = self.constraints(sig.clause_constraints)?;
                for parameter in sig.clause_params {
                    nodes.insert(
                        parameter.hir_id.local_id,
                        hir::ItemLocalId::new(0),
                        hir::Node::ClauseParam(parameter),
                    );
                }
                match item.kind {
                    ItemKind::Fn(_, body) => ItemKind::Fn(sig, self.body(body, item.span, depth)?),
                    _ => ItemKind::FnDeclaration(sig),
                }
            }
            ItemKind::Const(ty, value) => {
                ItemKind::Const(self.expr(ty, depth)?, self.expr(value, depth)?)
            }
            ItemKind::TypeAlias(value, parameters, constraints)
            | ItemKind::Newtype(value, parameters, constraints) => {
                let parameters = self.clauses(parameters)?;
                let constraints = self.constraints(constraints)?;
                let value = self.expr(value, depth)?;
                for parameter in parameters {
                    nodes.insert(
                        parameter.hir_id.local_id,
                        hir::ItemLocalId::new(0),
                        hir::Node::ClauseParam(parameter),
                    );
                }
                if matches!(item.kind, ItemKind::TypeAlias(..)) {
                    ItemKind::TypeAlias(value, parameters, constraints)
                } else {
                    ItemKind::Newtype(value, parameters, constraints)
                }
            }
            ItemKind::Struct(def) => {
                let clause_params = self.clauses(def.clause_params)?;
                let clause_constraints = self.constraints(def.clause_constraints)?;
                for parameter in clause_params {
                    nodes.insert(
                        parameter.hir_id.local_id,
                        hir::ItemLocalId::new(0),
                        hir::Node::ClauseParam(parameter),
                    );
                }
                let mut fields = Vec::with_capacity(def.fields.len());
                for field in def.fields {
                    self.charge(field.span, depth)?;
                    fields.push(hir::item::FieldDef {
                        hir_id: self.id(field.hir_id),
                        ident: field.ident,
                        ty: self.expr(field.ty, depth)?,
                        default: field
                            .default
                            .map(|value| self.expr(value, depth))
                            .transpose()?,
                        span: field.span,
                    });
                }
                let mut nested_items = Vec::with_capacity(def.nested_items.len());
                for &nested in &def.nested_items {
                    nested_items.push(self.local_definition(nested, item.span, depth)?);
                }
                ItemKind::Struct(hir::item::StructDef {
                    fields: self.arena.alloc_field_def_slice(fields),
                    clause_params,
                    clause_constraints,
                    nested_items,
                })
            }
            ItemKind::Enum(def) => {
                let clause_params = self.clauses(def.clause_params)?;
                let clause_constraints = self.constraints(def.clause_constraints)?;
                for parameter in clause_params {
                    nodes.insert(
                        parameter.hir_id.local_id,
                        hir::ItemLocalId::new(0),
                        hir::Node::ClauseParam(parameter),
                    );
                }
                let mut configurations = Vec::with_capacity(def.configurations.len());
                for cfg in &def.configurations {
                    self.charge(cfg.span, depth)?;
                    configurations.push(hir::item::Configuration {
                        ident: cfg.ident,
                        value: self.expr(cfg.value, depth)?,
                        span: cfg.span,
                    });
                }
                let variants = self.clone_variants(def.variants, depth)?;
                let mut nested_items = Vec::with_capacity(def.nested_items.len());
                for &nested in &def.nested_items {
                    nested_items.push(self.local_definition(nested, item.span, depth)?);
                }
                ItemKind::Enum(hir::item::EnumDef {
                    is_intrinsic: def.is_intrinsic,
                    variants,
                    configurations,
                    clause_params,
                    clause_constraints,
                    nested_items,
                })
            }
            ItemKind::Impl(def) => {
                let clause_params = self.clauses(def.clause_params)?;
                let clause_constraints = self.constraints(def.clause_constraints)?;
                for parameter in clause_params {
                    nodes.insert(
                        parameter.hir_id.local_id,
                        hir::ItemLocalId::new(0),
                        hir::Node::ClauseParam(parameter),
                    );
                }
                let self_ty = self.expr(def.self_ty, depth)?;
                let trait_ref = def
                    .trait_ref
                    .map(|value| self.expr(value, depth))
                    .transpose()?;
                let generation_trait = def
                    .generation_trait
                    .map(|value| self.expr(value, depth))
                    .transpose()?;
                let mut items = Vec::with_capacity(def.items.len());
                for &member in &def.items {
                    items.push(self.local_definition(member, item.span, depth)?);
                }
                ItemKind::Impl(hir::item::ImplDef {
                    generation_trait,
                    phase: def.phase,
                    self_ty,
                    trait_ref,
                    clause_params,
                    clause_constraints,
                    items,
                })
            }
            _ => {
                return Err(error(
                    item.span,
                    "this local declaration kind in copied template code is not yet implemented",
                ));
            }
        };
        // Configurations and prefixes inside copied lexical scopes must follow
        // the same bindings; outer package prefixes retain their source scope.
        for attribute in &self.source.definition_attributes {
            self.charge(attribute.span, depth)?;
            let target = match attribute.target {
                hir::AttributeTarget::Definition(id) if id == old => {
                    hir::AttributeTarget::Definition(owner)
                }
                hir::AttributeTarget::Member(id) if id.owner == old => {
                    hir::AttributeTarget::Member(self.bindings.get(&id).copied().ok_or_else(
                        || {
                            error(
                                attribute.span,
                                "template local attribute target was not cloned",
                            )
                        },
                    )?)
                }
                _ => continue,
            };
            let lexical_owner = self
                .locals
                .owners
                .get(&attribute.lexical_owner)
                .copied()
                .or_else(|| {
                    self.source
                        .lexical_parents
                        .get(&old)
                        .filter(|parent| **parent == attribute.lexical_owner)
                        .and_then(|_| self.locals.parents.get(&owner).copied())
                });
            let bytes = attribute
                .expression
                .len()
                .checked_add(attribute.configuration_key.as_ref().map_or(0, String::len))
                .ok_or_else(|| error(attribute.span, "template local attribute size overflow"))?;
            self.budget = self.budget.checked_sub(bytes).ok_or_else(|| {
                error(attribute.span, "template local attribute budget exhausted")
            })?;
            let mut cloned = attribute.clone();
            cloned.target = target;
            if let Some(lexical_owner) = lexical_owner {
                cloned.lexical_owner = lexical_owner;
                cloned.value = self.expr(attribute.value, depth)?;
            }
            self.locals.attributes.push(cloned);
        }
        let identity = self
            .source
            .owner_definition(old)
            .and_then(|id| self.definitions.get(&id).copied())
            .ok_or_else(|| error(item.span, "missing cloned local definition identity"))?;
        let item = self.arena.alloc_item(cloned);
        nodes.insert(
            hir::ItemLocalId::new(0),
            hir::ItemLocalId::new(0),
            hir::Node::Item(item),
        );
        self.locals.items.push((
            owner,
            identity,
            hir::OwnerInfo {
                node: hir::OwnerNode::Item(item),
                nodes,
            },
        ));
        Ok(())
    }

    fn clone_variants(
        &mut self,
        variants: &[hir::item::Variant<'h>],
        depth: usize,
    ) -> Result<&'h [hir::item::Variant<'h>], Error> {
        let mut cloned = Vec::with_capacity(variants.len());
        for variant in variants {
            self.charge(variant.span, depth)?;
            let kind = match &variant.kind {
                hir::item::VariantKind::Unit => hir::item::VariantKind::Unit,
                hir::item::VariantKind::Pattern(pat) => {
                    let cloned_pat = self.pattern(pat, depth)?;
                    hir::item::VariantKind::Pattern(cloned_pat)
                }
                hir::item::VariantKind::Const(expr) => {
                    hir::item::VariantKind::Const(self.expr(expr, depth)?)
                }
                hir::item::VariantKind::Tuple(types) => {
                    let mut out = Vec::with_capacity(types.len());
                    for ty in *types {
                        out.push(self.expr(ty, depth)?.clone());
                    }
                    hir::item::VariantKind::Tuple(self.arena.alloc_expr_slice(out))
                }
                hir::item::VariantKind::Struct(fields) => {
                    let mut out = Vec::with_capacity(fields.len());
                    for field in *fields {
                        self.charge(field.span, depth)?;
                        out.push(hir::item::FieldDef {
                            hir_id: self.id(field.hir_id),
                            ident: field.ident,
                            ty: self.expr(field.ty, depth)?,
                            default: field
                                .default
                                .map(|value| self.expr(value, depth))
                                .transpose()?,
                            span: field.span,
                        });
                    }
                    hir::item::VariantKind::Struct(self.arena.alloc_field_def_slice(out))
                }
                hir::item::VariantKind::SubEnum(sub) => {
                    hir::item::VariantKind::SubEnum(self.clone_variants(sub, depth + 1)?)
                }
            };
            cloned.push(hir::item::Variant {
                hir_id: self.id(variant.hir_id),
                ident: variant.ident,
                kind,
                span: variant.span,
            });
        }
        Ok(self.arena.alloc_variant_slice(cloned))
    }

    pub(super) fn publish_local_definitions(&mut self, package: &mut Package<'h>) {
        for (owner, identity, info) in self.locals.items.drain(..) {
            package.bind_definition(identity, owner);
            package
                .lexical_parents
                .insert(owner, self.locals.parents[&owner]);
            package.insert_owner(owner, info);
        }
        package
            .definition_attributes
            .append(&mut self.locals.attributes);
        package
            .staged_parameter_definitions
            .extend(self.locals.staged.drain(..));
    }
}
