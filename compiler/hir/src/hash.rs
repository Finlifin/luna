//! Stage 5 HIR-Level Semantic Hashing (header/body split + opaque/transparent classification).
//!
//! Architecture (see `docs/compilation/incremental-architecture.md` §二.2 Stage 5):
//! - Computes deterministic SHA-256 digests (`header_hash` and `body_hash`) for every
//!   HIR owner in a [`Package`].
//! - Strictly strips all source [`rustc_span::Span`] locations, raw absolute [`HirId`]
//!   numbering noise (alpha-normalizing local binders to deterministic preorder indices),
//!   and local import spelling aliases (hashing resolved [`symbol::DefId`] identities
//!   rather than local spelling/import paths).
//! - Separates [`BodyTransparency::Opaque`] items (ordinary non-generic `pub fn`,
//!   non-generic runtime `impl` methods) from [`BodyTransparency::Transparent`] items
//!   (`comptime fn`, `quote fn`, `inline fn`, generic functions with clause params,
//!   private functions eligible for module-local inference, `const`, `typealias`, etc.).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use flurry_hash::Sha256;
use symbol::{DefId, PathAnchor};

use crate::body::{Body, BodyId, BodyParam};
use crate::clause::{
    ClauseConstraint, ClauseConstraintKind, ClauseParam, ClauseParamKind, OutcomeExpr,
};
use crate::common::{
    Arg, BinOp, BindingMode, FnParam, Lit, LitKind, Path, PathSegment, TyParam, TyParamKind, UnOp,
};
use crate::decl::LetDecl;
use crate::expr::{
    Block, ClosureEnvironmentBinding, ClosureParam, CodeContextBinding, CodeSubstitution,
    CondictionArm, Expr, ExprKind, FieldExpr, FnTypeModifiers, ObjectEntry,
};
use crate::hir_id::{HirId, OwnerId};
use crate::item::{
    AssociatedDecl, Configuration, DefKind, DeriveRequest, DeriverDef, EffectGroupDef,
    EffectModifiers, EnumDef, FieldDef, FnModifiers, FnSig, FunctionTemplateClause,
    FunctionTemplateInput, FunctionTemplateInterface, ImplDef, ImplementationPhase, Item, ItemKind,
    ModDef, StructDef, TestTemplateInterface, TestTemplatePort, TraitDef, UnionDef, UseKind,
    UsePath, Variant, VariantKind,
};
use crate::pattern::{
    BitSegment, BoundType, CodePatternOutput, FieldPat, Pattern, PatternArm, PatternKind,
    TypePatternArg,
};
use crate::{AttributeTarget, DeferredDefinitionAttribute, Package};

const HEADER_DOMAIN: &[u8] = b"flurry:hir:stage5:header:v1\0";

const BODY_DOMAIN: &[u8] = b"flurry:hir:stage5:body:v1\0";

/// Whether changes to an item's body may affect downstream typechecking/evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BodyTransparency {
    /// Ordinary non-generic `pub fn` or non-generic runtime `impl` method:
    /// an unchanged `header_hash` triggers strong Early Cutoff downstream.
    Opaque,
    /// `comptime fn`, `quote fn`, `inline fn`, generic functions with clause
    /// parameters, private functions eligible for module-local inference,
    /// `const`, `typealias`, etc.: `body_hash` changes push `MaybeDirty` to
    /// consumers for secondary result-level Early Cutoff.
    Transparent,
}

impl fmt::Display for BodyTransparency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Opaque => "opaque",
            Self::Transparent => "transparent",
        })
    }
}

/// Deterministic Stage 5 HIR semantic hashes for a single top-level owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirItemHash {
    pub header_hash: [u8; 32],
    pub body_hash: [u8; 32],
    pub transparency: BodyTransparency,
}

fn format_hex(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

impl fmt::Display for HirItemHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(hir-item-hash (transparency {}) (header \"{}\") (body \"{}\"))",
            self.transparency,
            format_hex(&self.header_hash),
            format_hex(&self.body_hash),
        )
    }
}

/// Format a package-wide Stage 5 hash table as a deterministic Lisp S-expression.
pub fn format_package_hashes(hashes: &BTreeMap<OwnerId, HirItemHash>) -> String {
    let mut out = String::from("(hir-package-hashes");
    for (owner, item_hash) in hashes {
        out.push_str(&format!(
            " (entry (owner-id {}) {item_hash})",
            owner.def_id.raw()
        ));
    }
    out.push(')');
    out
}

/// Classify an item's [`BodyTransparency`] in the context of `package`.
pub fn classify_transparency(
    package: &Package<'_>,
    owner: OwnerId,
    item: &Item<'_>,
) -> BodyTransparency {
    let impl_parents = build_impl_parent_map(package);
    classify_transparency_with_parents(package, &impl_parents, owner, item)
}

/// Compute the Stage 5 [`HirItemHash`] for a single `owner` in `package`.
pub fn hash_item(package: &Package<'_>, owner: OwnerId) -> Option<HirItemHash> {
    let impl_parents = build_impl_parent_map(package);
    let mut memo = BTreeMap::new();
    let mut visiting = HashSet::new();
    compute_owner_hash(package, &impl_parents, owner, &mut memo, &mut visiting)
}

/// Compute Stage 5 [`HirItemHash`] entries for every owner in `package`.
pub fn hash_package_items(package: &Package<'_>) -> BTreeMap<OwnerId, HirItemHash> {
    let impl_parents = build_impl_parent_map(package);
    let mut memo = BTreeMap::new();
    let mut visiting = HashSet::new();
    for (owner, _) in package.owners() {
        let _ = compute_owner_hash(package, &impl_parents, owner, &mut memo, &mut visiting);
    }
    memo
}

fn build_impl_parent_map(package: &Package<'_>) -> HashMap<OwnerId, OwnerId> {
    let mut map = HashMap::new();
    for (owner, info) in package.owners() {
        if let ItemKind::Impl(impl_def) = &info.node.expect_item().kind {
            for &child in &impl_def.items {
                map.insert(child, owner);
            }
        }
    }
    map
}

fn expr_contains_placeholder(expr: &Expr<'_>) -> bool {
    match &expr.kind {
        ExprKind::TyPlaceholder => true,
        ExprKind::TyPtr(inner)
        | ExprKind::TyOptional(inner)
        | ExprKind::TyTraitObject(inner)
        | ExprKind::LiftType(inner)
        | ExprKind::TakeOld(inner)
        | ExprKind::TakeCell(inner)
        | ExprKind::TakeReach(inner)
        | ExprKind::TakeCallOutcomes(inner)
        | ExprKind::TakeDropOutcomes(inner)
        | ExprKind::TakeCallView(inner)
        | ExprKind::TakeBitVec(inner)
        | ExprKind::TakeTagName(inner)
        | ExprKind::TakeAttribute(inner)
        | ExprKind::TakeIntrinsic(inner)
        | ExprKind::TakeTupleEnumerate(inner)
        | ExprKind::TakeTupleIndexed(inner)
        | ExprKind::TypeOf(inner)
        | ExprKind::MultiDeref(inner)
        | ExprKind::DstDeref(inner) => expr_contains_placeholder(inner),
        ExprKind::Attributed(attr, target) => {
            expr_contains_placeholder(attr) || expr_contains_placeholder(target)
        }
        ExprKind::TyClosure(a, b)
        | ExprKind::TyFnArrow(a, b)
        | ExprKind::ErrorQualifiedType(a, b)
        | ExprKind::EffectQualifiedType(a, b)
        | ExprKind::TraitBound(a, b) => {
            expr_contains_placeholder(a) || expr_contains_placeholder(b)
        }
        ExprKind::RefinedType { requirement, base } => {
            expr_contains_placeholder(requirement) || expr_contains_placeholder(base)
        }
        ExprKind::ReachabilityQualifiedType { targets, inner } => {
            expr_contains_placeholder(inner) || targets.iter().any(expr_contains_placeholder)
        }
        ExprKind::TakeRefCell { target, range } => {
            expr_contains_placeholder(target) || range.is_some_and(expr_contains_placeholder)
        }
        ExprKind::TyFn(params)
        | ExprKind::TyComptimeFn(params)
        | ExprKind::TyModifiedFn(_, params)
        | ExprKind::TyNFFn(params) => params.iter().any(ty_param_contains_placeholder),
        ExprKind::Tuple(elems) | ExprKind::List(elems) => {
            elems.iter().any(expr_contains_placeholder)
        }
        ExprKind::Path(path) => path.segments.iter().any(|seg| {
            seg.args.iter().any(|arg| match arg {
                Arg::Positional(e)
                | Arg::Named(_, e)
                | Arg::Expand(e)
                | Arg::Implicit(e)
                | Arg::PostLambda(e) => expr_contains_placeholder(e),
            })
        }),
        ExprKind::Application(callee, args)
        | ExprKind::ExtendedApplication(callee, args)
        | ExprKind::NFApplication(callee, args)
        | ExprKind::Index(callee, args) => {
            expr_contains_placeholder(callee)
                || args.iter().any(|arg| match arg {
                    Arg::Positional(e)
                    | Arg::Named(_, e)
                    | Arg::Expand(e)
                    | Arg::Implicit(e)
                    | Arg::PostLambda(e) => expr_contains_placeholder(e),
                })
        }
        _ => false,
    }
}

fn ty_param_contains_placeholder(param: &TyParam<'_>) -> bool {
    match &param.kind {
        TyParamKind::PositionalDependencyCatched(_, ty)
        | TyParamKind::Positional(ty)
        | TyParamKind::Varadic(_, ty) => expr_contains_placeholder(ty),
        TyParamKind::Optional(_, ty, _) => expr_contains_placeholder(ty),
        TyParamKind::Itself { .. } | TyParamKind::Case(_) => false,
    }
}

fn sig_has_inferred_type(sig: &FnSig<'_>) -> bool {
    sig.params
        .iter()
        .any(|p| ty_param_contains_placeholder(&p.ty))
        || sig.return_ty.is_some_and(expr_contains_placeholder)
}

fn fn_sig_is_inherently_transparent(sig: &FnSig<'_>) -> bool {
    sig.modifiers.is_comptime
        || sig.modifiers.is_quote
        || sig.modifiers.is_inline
        || sig.modifiers.is_function_template
        || sig.modifiers.is_test_template
        || sig.modifiers.is_spec
        || !sig.clause_params.is_empty()
        || sig_has_inferred_type(sig)
}

fn classify_transparency_with_parents(
    package: &Package<'_>,
    impl_parents: &HashMap<OwnerId, OwnerId>,
    owner: OwnerId,
    item: &Item<'_>,
) -> BodyTransparency {
    match &item.kind {
        ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) => {
            if fn_sig_is_inherently_transparent(sig) {
                return BodyTransparency::Transparent;
            }
            if let Some(&impl_owner) = impl_parents.get(&owner) {
                if let Some(impl_item) = package.item(impl_owner)
                    && let ItemKind::Impl(impl_def) = &impl_item.kind
                {
                    if impl_def.phase == ImplementationPhase::Comptime
                        || !impl_def.clause_params.is_empty()
                    {
                        return BodyTransparency::Transparent;
                    }
                    // Non-generic runtime impl method.
                    return BodyTransparency::Opaque;
                }
            }
            // Top-level non-generic fn: public -> Opaque; private -> Transparent
            // (eligible for module-local inference).
            if package.is_public(owner) {
                BodyTransparency::Opaque
            } else {
                BodyTransparency::Transparent
            }
        }
        ItemKind::Const(..)
        | ItemKind::TypeAlias(..)
        | ItemKind::Associated(..)
        | ItemKind::Deriver(..)
        | ItemKind::FunctionTemplateInstance { .. }
        | ItemKind::TestTemplateInstance { .. } => BodyTransparency::Transparent,
        ItemKind::FnDeclaration(_)
        | ItemKind::Effect(..)
        | ItemKind::EffectGroup(_)
        | ItemKind::Struct(_)
        | ItemKind::Enum(_)
        | ItemKind::Union(_)
        | ItemKind::Mod(_)
        | ItemKind::Impl(_)
        | ItemKind::Trait(_)
        | ItemKind::Derive(_)
        | ItemKind::Newtype(..)
        | ItemKind::Use(_)
        | ItemKind::ImplUse(_)
        | ItemKind::WhereTemplate(_)
        | ItemKind::Static(..)
        | ItemKind::Invalid => BodyTransparency::Opaque,
    }
}

fn compute_owner_hash(
    package: &Package<'_>,
    impl_parents: &HashMap<OwnerId, OwnerId>,
    owner: OwnerId,
    memo: &mut BTreeMap<OwnerId, HirItemHash>,
    visiting: &mut HashSet<OwnerId>,
) -> Option<HirItemHash> {
    if let Some(&cached) = memo.get(&owner) {
        return Some(cached);
    }
    let item = package.item(owner)?;
    if !visiting.insert(owner) {
        // Cycle back-edge sentinel for cyclic owner containment.
        let mut h = HashCtx::new(HEADER_DOMAIN, package);
        h.tag(b"cycle-owner");
        h.hash_owner_ref(owner);
        let mut b = HashCtx::new(BODY_DOMAIN, package);
        b.tag(b"cycle-owner");
        b.hash_owner_ref(owner);
        return Some(HirItemHash {
            header_hash: h.finish(),
            body_hash: b.finish(),
            transparency: BodyTransparency::Opaque,
        });
    }

    let transparency = classify_transparency_with_parents(package, impl_parents, owner, item);

    let mut header = HashCtx::new(HEADER_DOMAIN, package);
    let mut body = HashCtx::new(BODY_DOMAIN, package);

    // Common header envelope (no spans, no absolute HirId!).
    header.tag(b"item");
    header.u8(def_kind_tag(DefKind::from_item_kind(&item.kind)));
    header.str(&item.ident.name);
    header.bool(package.is_public(owner));
    header.bool(package.is_private(owner));
    if let Some(def_id) = package.owner_definition(owner) {
        header.u8(1);
        header.def_id(def_id);
    } else {
        header.u8(0);
    }
    if let Some(name) = package.impl_name(owner) {
        header.u8(1);
        header.str(&name);
    } else {
        header.u8(0);
    }
    if let Some(name) = package.derive_name(owner) {
        header.u8(1);
        header.str(&name);
    } else {
        header.u8(0);
    }

    // Hash definition-level attributes attached to this owner in deterministic order.
    let mut def_attrs: Vec<&DeferredDefinitionAttribute<'_>> = package
        .definition_attributes
        .iter()
        .filter(|attr| attr.target == AttributeTarget::Definition(owner))
        .collect();
    // Preserve application order as documented on DeferredDefinitionAttribute.
    header.usize(def_attrs.len());
    for attr in def_attrs.drain(..) {
        header.hash_deferred_attr(attr);
    }

    if let Some(wus) = package.owner_where_uses.get(&owner) {
        header.tag(b"where-uses");
        header.u64(wus.len() as u64);
        for wu in *wus {
            header.u64(u64::from(wu.param_index));
            header.u64(u64::from(wu.constraint_index));
            header.opt(wu.target_def, |h, d| h.def_id(d));
            header.opt(wu.explicit_args, |h, args| {
                h.u64(args.len() as u64);
                for a in args {
                    h.hash_arg(a);
                }
            });
            header.u64(wu.renames.len() as u64);
            for r in wu.renames {
                header.str(r.from.name.as_str());
                header.str(r.to.name.as_str());
            }
        }
    }

    match &item.kind {
        ItemKind::Fn(sig, body_id) => {
            header.tag(b"kind:fn");
            header.hash_fn_sig(sig);
            body.tag(b"body:fn");
            body.seed_fn_sig_binders(sig);
            body.hash_body_id(*body_id);
        }
        ItemKind::Case(sig, body_id) => {
            header.tag(b"kind:case");
            header.hash_fn_sig(sig);
            body.tag(b"body:case");
            body.seed_fn_sig_binders(sig);
            body.hash_body_id(*body_id);
        }
        ItemKind::FnDeclaration(sig) => {
            header.tag(b"kind:fn-decl");
            header.hash_fn_sig(sig);
            body.tag(b"body:empty");
        }
        ItemKind::Effect(sig, mods) => {
            header.tag(b"kind:effect");
            header.hash_effect_modifiers(*mods);
            header.hash_fn_sig(sig);
            body.tag(b"body:empty");
        }
        ItemKind::EffectGroup(group) => {
            header.tag(b"kind:effect-group");
            header.hash_effect_group(group, impl_parents, memo, visiting);
            body.tag(b"body:empty");
        }
        ItemKind::FunctionTemplateInstance {
            template,
            signature,
            explicit_parameters,
            parameters,
            clause_bindings,
            body_interface,
            body_ports,
            modifiers,
            body: body_id,
        } => {
            header.tag(b"kind:fn-template-instance");
            header.hash_expr(template);
            header.opt(signature.as_ref(), |h, s| h.hash_fn_sig(s));
            header.opt(*explicit_parameters, |h, ps| {
                h.slice(ps, HashCtx::hash_fn_param)
            });
            header.slice(parameters, HashCtx::hash_fn_template_input);
            header.slice(clause_bindings, HashCtx::hash_fn_template_clause);
            header.opt(body_interface.as_ref(), HashCtx::hash_fn_template_interface);
            header.slice(body_ports, HashCtx::hash_fn_template_input);
            header.hash_fn_modifiers(*modifiers);
            body.tag(b"body:fn-template-instance");
            for p in parameters {
                body.bind_local(p.binding);
            }
            for p in body_ports {
                body.bind_local(p.binding);
            }
            body.hash_body_id(*body_id);
        }
        ItemKind::TestTemplateInstance {
            template,
            interface,
            ports,
            body: body_id,
        } => {
            header.tag(b"kind:test-template-instance");
            header.hash_expr(template);
            header.opt(interface.as_ref(), HashCtx::hash_test_template_interface);
            header.slice(ports, HashCtx::hash_test_template_port);
            body.tag(b"body:test-template-instance");
            for p in ports {
                body.bind_local(p.binding);
            }
            body.hash_body_id(*body_id);
        }
        ItemKind::Associated(decl) => {
            header.tag(b"kind:associated");
            header.hash_associated_header(decl);
            body.tag(b"body:associated");
            body.seed_clause_params(decl.clause_params);
            for p in decl.parameters {
                body.bind_local(p.hir_id);
            }
            body.opt(decl.default, HashCtx::hash_expr);
        }
        ItemKind::Struct(def) => {
            header.tag(b"kind:struct");
            header.hash_struct_header(def);
            hash_child_owner_summaries(
                package,
                impl_parents,
                &def.nested_items,
                &mut header,
                &mut body,
                memo,
                visiting,
            );
        }
        ItemKind::Enum(def) => {
            header.tag(b"kind:enum");
            header.hash_enum_header(def);
            hash_child_owner_summaries(
                package,
                impl_parents,
                &def.nested_items,
                &mut header,
                &mut body,
                memo,
                visiting,
            );
        }
        ItemKind::Union(def) => {
            header.tag(b"kind:union");
            header.hash_union_header(def);
            hash_child_owner_summaries(
                package,
                impl_parents,
                &def.nested_items,
                &mut header,
                &mut body,
                memo,
                visiting,
            );
        }
        ItemKind::Mod(def) => {
            header.tag(b"kind:mod");
            body.tag(b"body:mod");
            hash_mod_children(
                package,
                impl_parents,
                def,
                &mut header,
                &mut body,
                memo,
                visiting,
            );
        }
        ItemKind::Impl(def) => {
            header.tag(b"kind:impl");
            header.hash_impl_header(def);
            body.tag(b"body:impl");
            hash_child_owner_summaries(
                package,
                impl_parents,
                &def.items,
                &mut header,
                &mut body,
                memo,
                visiting,
            );
        }
        ItemKind::Trait(def) => {
            header.tag(b"kind:trait");
            header.hash_trait_header(def);
            body.tag(b"body:trait");
            hash_child_owner_summaries(
                package,
                impl_parents,
                &def.items,
                &mut header,
                &mut body,
                memo,
                visiting,
            );
        }
        ItemKind::Deriver(def) => {
            header.tag(b"kind:deriver");
            header.hash_deriver_header(def);
            body.tag(b"body:deriver");
            body.seed_clause_params(def.clause_params);
            for p in def.parameters {
                body.bind_local(p.hir_id);
            }
            body.hash_body_id(def.body);
        }
        ItemKind::Derive(req) => {
            header.tag(b"kind:derive");
            header.hash_derive_request(req);
            body.tag(b"body:empty");
        }
        ItemKind::TypeAlias(ty, clause_params, constraints) => {
            header.tag(b"kind:type-alias");
            header.hash_clause_params(clause_params);
            header.hash_clause_constraints(constraints);
            body.tag(b"body:type-alias");
            body.seed_clause_params(clause_params);
            body.hash_expr(ty);
        }
        ItemKind::Newtype(ty, clause_params, constraints) => {
            header.tag(b"kind:newtype");
            header.hash_clause_params(clause_params);
            header.hash_clause_constraints(constraints);
            header.hash_expr(ty);
            body.tag(b"body:empty");
        }
        ItemKind::Use(use_path) => {
            header.tag(b"kind:use");
            header.hash_use_path(use_path);
            body.tag(b"body:empty");
        }
        ItemKind::ImplUse(mount) => {
            header.tag(b"kind:impl-use");
            header.hash_use_path(&mount.use_path);
            header.u64(u64::from(mount.package));
            header.opt(mount.enclosing_type, |h, owner| h.hash_owner_ref(owner));
            header.u64(mount.targets.len() as u64);
            for &(def_id, _) in &mount.targets {
                header.def_id(def_id);
            }
            body.tag(b"body:empty");
        }
        ItemKind::WhereTemplate(wt) => {
            header.tag(b"kind:where-template");
            header.hash_clause_params(wt.clause_params);
            header.hash_clause_constraints(wt.clause_constraints);
            header.u64(wt.where_uses.len() as u64);
            for wu in wt.where_uses {
                header.u64(u64::from(wu.param_index));
                header.u64(u64::from(wu.constraint_index));
                header.opt(wu.target_def, |h, d| h.def_id(d));
                header.opt(wu.explicit_args, |h, args| {
                    h.u64(args.len() as u64);
                    for a in args {
                        h.hash_arg(a);
                    }
                });
                header.u64(wu.renames.len() as u64);
                for r in wu.renames {
                    header.str(r.from.name.as_str());
                    header.str(r.to.name.as_str());
                }
            }
            body.tag(b"body:empty");
        }
        ItemKind::Const(ty, val) => {
            header.tag(b"kind:const");
            header.hash_expr(ty);
            body.tag(b"body:const");
            body.hash_expr(val);
        }
        ItemKind::Static(ty, init, is_mut) => {
            header.tag(b"kind:static");
            header.bool(*is_mut);
            header.hash_expr(ty);
            body.tag(b"body:static");
            body.opt(*init, HashCtx::hash_expr);
        }
        ItemKind::Invalid => {
            header.tag(b"kind:invalid");
            body.tag(b"body:invalid");
        }
    }

    visiting.remove(&owner);
    let result = HirItemHash {
        header_hash: header.finish(),
        body_hash: body.finish(),
        transparency,
    };
    memo.insert(owner, result);
    Some(result)
}

/// Hash child items sorted deterministically by `(canonical_name, def_kind, def_id)`
/// so declaration reordering inside `impl` / `trait` / `struct` / `enum` never
/// perturbs the container's `header_hash`, and editing a method's body ONLY
/// changes `body_hash`, NOT `header_hash`!
fn hash_child_owner_summaries(
    package: &Package<'_>,
    impl_parents: &HashMap<OwnerId, OwnerId>,
    children: &[OwnerId],
    header: &mut HashCtx<'_>,
    body: &mut HashCtx<'_>,
    memo: &mut BTreeMap<OwnerId, HirItemHash>,
    visiting: &mut HashSet<OwnerId>,
) {
    let mut entries: Vec<(String, u8, Option<(u32, u32)>, HirItemHash)> =
        Vec::with_capacity(children.len());
    for &child in children {
        let Some(child_hash) = compute_owner_hash(package, impl_parents, child, memo, visiting)
        else {
            continue;
        };
        let (name, kind_tag) = package
            .item(child)
            .map(|it| {
                (
                    it.ident.name.to_string(),
                    def_kind_tag(DefKind::from_item_kind(&it.kind)),
                )
            })
            .unwrap_or_default();
        let def_key = package.owner_definition(child).map(|d| (d.pkg, d.index));
        entries.push((name, kind_tag, def_key, child_hash));
    }
    entries.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.header_hash.cmp(&b.3.header_hash))
    });

    header.usize(entries.len());
    body.usize(entries.len());
    for (name, kind_tag, _, child_hash) in &entries {
        header.str(name);
        header.u8(*kind_tag);
        header.digest32(&child_hash.header_hash);

        body.str(name);
        body.u8(*kind_tag);
        body.digest32(&child_hash.body_hash);
    }
}

/// Hash module items sorted canonically, ignoring `Use` items in the module's
/// semantic header (since `use ... as` alias changes have already been normalized
/// into bound `DefId`s on all item references!).
fn hash_mod_children(
    package: &Package<'_>,
    impl_parents: &HashMap<OwnerId, OwnerId>,
    mod_def: &ModDef,
    header: &mut HashCtx<'_>,
    body: &mut HashCtx<'_>,
    memo: &mut BTreeMap<OwnerId, HirItemHash>,
    visiting: &mut HashSet<OwnerId>,
) {
    let non_use: Vec<OwnerId> = mod_def
        .items
        .iter()
        .copied()
        .filter(|&child| {
            !matches!(
                package.item(child).map(|it| &it.kind),
                Some(ItemKind::Use(_))
            )
        })
        .collect();
    hash_child_owner_summaries(
        package,
        impl_parents,
        &non_use,
        header,
        body,
        memo,
        visiting,
    );
}

fn def_kind_tag(kind: DefKind) -> u8 {
    match kind {
        DefKind::Fn => 1,
        DefKind::Case => 2,
        DefKind::FunctionTemplateInstance => 3,
        DefKind::TestTemplateInstance => 4,
        DefKind::Effect => 5,
        DefKind::EffectGroup => 6,
        DefKind::Struct => 7,
        DefKind::Enum => 8,
        DefKind::Mod => 9,
        DefKind::Impl => 10,
        DefKind::Trait => 11,
        DefKind::Deriver => 12,
        DefKind::Derive => 13,
        DefKind::Associated => 14,
        DefKind::TypeAlias => 15,
        DefKind::Newtype => 16,
        DefKind::Use => 17,
        DefKind::Const => 18,
        DefKind::Static => 19,
        DefKind::Invalid => 20,
        DefKind::ImplUse => 21,
        DefKind::Union => 22,
        DefKind::WhereTemplate => 23,
    }
}

struct HashCtx<'a> {
    sha: Sha256,
    package: &'a Package<'a>,
    local_binders: HashMap<HirId, u32>,
    next_local_binder: u32,
    clause_binders: HashMap<DefId, u32>,
    next_clause_binder: u32,
}

impl<'a> HashCtx<'a> {
    fn new(domain: &[u8], package: &'a Package<'a>) -> Self {
        let mut sha = Sha256::new();
        sha.update(domain);
        Self {
            sha,
            package,
            local_binders: HashMap::new(),
            next_local_binder: 0,
            clause_binders: HashMap::new(),
            next_clause_binder: 0,
        }
    }

    fn finish(self) -> [u8; 32] {
        self.sha.finish()
    }

    fn tag(&mut self, bytes: &[u8]) {
        self.usize(bytes.len());
        self.sha.update(bytes);
    }

    fn u8(&mut self, value: u8) {
        self.sha.update(&[value]);
    }

    fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    fn u32(&mut self, value: u32) {
        self.sha.update(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.sha.update(&value.to_le_bytes());
    }

    fn usize(&mut self, value: usize) {
        self.u64(value as u64);
    }

    fn str(&mut self, text: &str) {
        self.usize(text.len());
        self.sha.update(text.as_bytes());
    }

    fn digest32(&mut self, digest: &[u8; 32]) {
        self.sha.update(digest);
    }

    fn def_id(&mut self, id: DefId) {
        self.u32(id.pkg);
        self.u32(id.index);
    }

    fn bind_local(&mut self, hir_id: HirId) -> u32 {
        if let Some(&idx) = self.local_binders.get(&hir_id) {
            return idx;
        }
        let idx = self.next_local_binder;
        self.next_local_binder += 1;
        self.local_binders.insert(hir_id, idx);
        idx
    }

    fn bind_clause(&mut self, def_id: DefId) -> u32 {
        if let Some(&idx) = self.clause_binders.get(&def_id) {
            return idx;
        }
        let idx = self.next_clause_binder;
        self.next_clause_binder += 1;
        self.clause_binders.insert(def_id, idx);
        idx
    }

    fn hash_local_ref(&mut self, hir_id: HirId) {
        if let Some(&idx) = self.local_binders.get(&hir_id) {
            self.u8(0);
            self.u32(idx);
        } else {
            self.u8(1);
            if let Some(def) = self.package.owner_definition(hir_id.owner) {
                self.u8(0);
                self.def_id(def);
                self.u32(hir_id.local_id.raw());
            } else {
                self.u8(1);
                self.u32(hir_id.owner.def_id.raw());
                self.u32(hir_id.local_id.raw());
            }
        }
    }

    fn hash_clause_ref(&mut self, def_id: DefId) {
        if let Some(&idx) = self.clause_binders.get(&def_id) {
            self.u8(0);
            self.u32(idx);
        } else {
            self.u8(1);
            self.def_id(def_id);
        }
    }

    fn hash_owner_ref(&mut self, owner: OwnerId) {
        if let Some(def_id) = self.package.owner_definition(owner) {
            self.u8(0);
            self.def_id(def_id);
        } else {
            self.u8(1);
            self.u32(owner.def_id.raw());
        }
    }

    fn opt<T>(&mut self, opt: Option<T>, f: impl FnOnce(&mut Self, T)) {
        match opt {
            Some(v) => {
                self.u8(1);
                f(self, v);
            }
            None => self.u8(0),
        }
    }

    fn slice<T>(&mut self, slice: &[T], mut f: impl FnMut(&mut Self, &T)) {
        self.usize(slice.len());
        for item in slice {
            f(self, item);
        }
    }

    fn seed_clause_params(&mut self, params: &[ClauseParam<'_>]) {
        for p in params {
            self.bind_local(p.hir_id);
            if let Some(def_id) = p.definition {
                self.bind_clause(def_id);
            }
        }
    }

    fn seed_fn_sig_binders(&mut self, sig: &FnSig<'_>) {
        self.seed_clause_params(sig.clause_params);
        for p in sig.params {
            self.bind_local(p.hir_id);
        }
        if let Some(ret) = sig.return_binding {
            self.bind_local(ret);
        }
    }

    fn hash_deferred_attr(&mut self, attr: &DeferredDefinitionAttribute<'_>) {
        self.tag(b"attr");
        self.opt(attr.configuration_key.as_deref(), |h, k| h.str(k));
        self.hash_expr(attr.value);
    }

    fn hash_fn_modifiers(&mut self, m: FnModifiers) {
        self.bool(m.is_test);
        self.bool(m.is_test_template);
        self.bool(m.is_function_template);
        self.bool(m.is_inline);
        self.bool(m.is_quote);
        self.bool(m.is_normal_form_head);
        self.bool(m.is_pure);
        self.bool(m.is_comptime);
        self.bool(m.is_unsafe);
        self.bool(m.is_spec);
        self.bool(m.is_verified);
    }

    fn hash_fn_type_modifiers(&mut self, m: FnTypeModifiers) {
        self.bool(m.is_pure);
        self.bool(m.is_comptime);
        self.bool(m.is_inline);
        self.bool(m.is_unsafe);
        self.bool(m.is_spec);
        self.bool(m.is_verified);
    }

    fn hash_effect_modifiers(&mut self, m: EffectModifiers) {
        self.bool(m.is_async);
        self.bool(m.is_inline);
        self.bool(m.is_direct_passing);
    }

    fn hash_impl_phase(&mut self, phase: ImplementationPhase) {
        self.u8(match phase {
            ImplementationPhase::Runtime => 0,
            ImplementationPhase::Comptime => 1,
        });
    }

    fn hash_fn_sig(&mut self, sig: &FnSig<'_>) {
        self.tag(b"fn-sig");
        self.hash_fn_modifiers(sig.modifiers);
        // Bind clause params and fn params before hashing types so dependent
        // parameter references alpha-normalize deterministically.
        self.seed_clause_params(sig.clause_params);
        self.slice(sig.params, HashCtx::hash_fn_param);
        if let Some(ret_bind) = sig.return_binding {
            let idx = self.bind_local(ret_bind);
            self.u8(1);
            self.u32(idx);
        } else {
            self.u8(0);
        }
        self.opt(sig.return_bind, |h, id| h.str(&id.name));
        self.opt(sig.return_ty, HashCtx::hash_expr);
        self.hash_clause_params(sig.clause_params);
        self.hash_clause_constraints(sig.clause_constraints);
    }

    fn hash_fn_param(&mut self, param: &FnParam<'_>) {
        self.tag(b"fn-param");
        let idx = self.bind_local(param.hir_id);
        self.u32(idx);
        // Named arguments are part of Flurry's public callable interface.
        self.str(&param.name.name);
        self.u32(param.index);
        self.hash_ty_param(&param.ty);
        self.opt(param.template_annotation, HashCtx::hash_expr);
    }

    fn hash_ty_param(&mut self, ty_param: &TyParam<'_>) {
        self.tag(b"ty-param");
        self.u32(ty_param.flags);
        match &ty_param.kind {
            TyParamKind::PositionalDependencyCatched(name, ty) => {
                self.u8(0);
                self.str(&name.name);
                self.hash_expr(ty);
            }
            TyParamKind::Positional(ty) => {
                self.u8(1);
                self.hash_expr(ty);
            }
            TyParamKind::Optional(name, ty, default) => {
                self.u8(2);
                self.str(&name.name);
                self.hash_expr(ty);
                self.hash_expr(default);
            }
            TyParamKind::Varadic(name, ty) => {
                self.u8(3);
                self.str(&name.name);
                self.hash_expr(ty);
            }
            TyParamKind::Itself { is_ref } => {
                self.u8(4);
                self.bool(*is_ref);
            }
            TyParamKind::Case(pat) => {
                self.u8(5);
                self.hash_pattern(pat);
            }
        }
    }

    fn hash_clause_params(&mut self, params: &[ClauseParam<'_>]) {
        self.seed_clause_params(params);
        self.slice(params, |h, p| {
            h.tag(b"clause-param");
            let idx = h.bind_local(p.hir_id);
            h.u32(idx);
            h.str(&p.name.name);
            h.hash_clause_param_kind(&p.kind);
        });
    }

    fn hash_clause_param_kind(&mut self, kind: &ClauseParamKind<'_>) {
        match kind {
            ClauseParamKind::Type(name) => {
                self.u8(0);
                self.str(&name.name);
            }
            ClauseParamKind::Positional(name, ty) => {
                self.u8(1);
                self.str(&name.name);
                self.hash_expr(ty);
            }
            ClauseParamKind::Optional(name, ty, default) => {
                self.u8(2);
                self.str(&name.name);
                self.hash_expr(ty);
                self.hash_expr(default);
            }
            ClauseParamKind::Varadic(name, ty) => {
                self.u8(3);
                self.str(&name.name);
                self.hash_expr(ty);
            }
            ClauseParamKind::TraitBound(name, bound) => {
                self.u8(4);
                self.str(&name.name);
                self.hash_expr(bound);
            }
            ClauseParamKind::Quote(inner) => {
                self.u8(5);
                self.hash_clause_param_kind(inner);
            }
        }
    }

    fn hash_clause_constraints(&mut self, constraints: &[ClauseConstraint<'_>]) {
        self.slice(constraints, |h, c| {
            h.tag(b"clause-constraint");
            h.opt(c.label, |h, id| h.str(&id.name));
            match &c.kind {
                ClauseConstraintKind::Requires(e) => {
                    h.u8(0);
                    h.hash_expr(e);
                }
                ClauseConstraintKind::Ensures(e) => {
                    h.u8(1);
                    h.hash_expr(e);
                }
                ClauseConstraintKind::Decreases(e) => {
                    h.u8(2);
                    h.hash_expr(e);
                }
                ClauseConstraintKind::Outcome(outcome) => {
                    h.u8(3);
                    match outcome {
                        OutcomeExpr::Unconditional(e) => {
                            h.u8(0);
                            h.hash_expr(e);
                        }
                        OutcomeExpr::Cases(cases) => {
                            h.u8(1);
                            h.slice(cases, |h, case| {
                                h.tag(b"outcome-case");
                                h.opt(case.label, |h, id| h.str(&id.name));
                                h.opt(case.condition, |h, cond| h.hash_expr(cond));
                                h.hash_expr(case.effect);
                            });
                        }
                    }
                }
            }
        });
    }

    fn hash_struct_header(&mut self, def: &StructDef<'_>) {
        self.hash_clause_params(def.clause_params);
        self.hash_clause_constraints(def.clause_constraints);
        self.slice(def.fields, HashCtx::hash_field_def);
    }

    fn hash_union_header(&mut self, def: &UnionDef<'_>) {
        self.hash_clause_params(def.clause_params);
        self.hash_clause_constraints(def.clause_constraints);
        self.slice(def.fields, HashCtx::hash_field_def);
    }

    fn hash_field_def(&mut self, field: &FieldDef<'_>) {
        self.tag(b"field-def");
        self.str(&field.ident.name);
        self.u8(match self.package.field_visibility(field.hir_id) {
            crate::Visibility::Package => 0,
            crate::Visibility::Public => 1,
            crate::Visibility::Private => 2,
        });
        self.hash_expr(field.ty);
        self.opt(field.default, HashCtx::hash_expr);
    }

    fn hash_enum_header(&mut self, def: &EnumDef<'_>) {
        self.bool(def.is_intrinsic);
        self.hash_clause_params(def.clause_params);
        self.hash_clause_constraints(def.clause_constraints);
        self.slice(def.variants, HashCtx::hash_variant);
        self.slice(&def.configurations, HashCtx::hash_configuration);
    }

    fn hash_configuration(&mut self, config: &Configuration<'_>) {
        self.tag(b"config");
        self.str(&config.ident.name);
        self.hash_expr(config.value);
    }

    fn hash_variant(&mut self, variant: &Variant<'_>) {
        self.tag(b"variant");
        self.str(&variant.ident.name);
        match &variant.kind {
            VariantKind::Unit => self.u8(0),
            VariantKind::Pattern(pat) => {
                self.u8(1);
                self.hash_pattern(pat);
            }
            VariantKind::Const(expr) => {
                self.u8(2);
                self.hash_expr(expr);
            }
            VariantKind::Tuple(exprs) => {
                self.u8(3);
                self.slice(exprs, HashCtx::hash_expr);
            }
            VariantKind::Struct(fields) => {
                self.u8(4);
                self.slice(fields, HashCtx::hash_field_def);
            }
            VariantKind::SubEnum(variants) => {
                self.u8(5);
                self.slice(variants, HashCtx::hash_variant);
            }
        }
    }

    fn hash_impl_header(&mut self, def: &ImplDef<'_>) {
        self.bool(def.is_unsafe);
        self.bool(def.is_negative);
        self.hash_impl_phase(def.phase);
        self.bool(def.is_unsafe);
        self.hash_clause_params(def.clause_params);
        self.hash_clause_constraints(def.clause_constraints);
        self.opt(def.generation_trait, HashCtx::hash_expr);
        self.hash_expr(def.self_ty);
        self.opt(def.trait_ref, HashCtx::hash_expr);
    }

    fn hash_trait_header(&mut self, def: &TraitDef<'_>) {
        self.bool(def.is_unsafe);
        self.bool(def.comptime_only);
        self.bool(def.is_unsafe);
        self.hash_clause_params(def.clause_params);
        self.hash_clause_constraints(def.clause_constraints);
        self.opt(def.super_traits, HashCtx::hash_expr);
    }

    fn hash_associated_header(&mut self, decl: &AssociatedDecl<'_>) {
        self.hash_clause_params(decl.clause_params);
        self.hash_clause_constraints(decl.clause_constraints);
        self.slice(decl.parameters, HashCtx::hash_fn_param);
        self.hash_expr(decl.ty);
    }

    fn hash_deriver_header(&mut self, def: &DeriverDef<'_>) {
        self.hash_clause_params(def.clause_params);
        self.hash_clause_constraints(def.clause_constraints);
        self.slice(def.parameters, HashCtx::hash_fn_param);
        self.hash_expr(def.trait_ref);
    }

    fn hash_derive_request(&mut self, req: &DeriveRequest<'_>) {
        self.hash_impl_phase(req.phase);
        self.bool(req.is_unsafe);
        self.hash_clause_params(req.clause_params);
        self.hash_clause_constraints(req.clause_constraints);
        self.u64(req.targets.len() as u64);
        for target in req.targets {
            self.hash_expr(target.trait_ref);
            self.opt(target.strategy, HashCtx::hash_expr);
        }
        self.hash_expr(req.self_ty);
    }

    fn hash_effect_group(
        &mut self,
        group: &EffectGroupDef<'_>,
        impl_parents: &HashMap<OwnerId, OwnerId>,
        memo: &mut BTreeMap<OwnerId, HirItemHash>,
        visiting: &mut HashSet<OwnerId>,
    ) {
        self.hash_clause_params(group.clause_params);
        self.hash_clause_constraints(group.clause_constraints);
        let mut ops: Vec<(String, [u8; 32])> = Vec::with_capacity(group.operations.len());
        for &op_owner in &group.operations {
            if let Some(op_hash) =
                compute_owner_hash(self.package, impl_parents, op_owner, memo, visiting)
            {
                let name = self
                    .package
                    .item(op_owner)
                    .map(|it| it.ident.name.to_string())
                    .unwrap_or_default();
                ops.push((name, op_hash.header_hash));
            }
        }
        ops.sort();
        self.usize(ops.len());
        for (name, digest) in &ops {
            self.str(name);
            self.digest32(digest);
        }
    }

    fn hash_fn_template_input(&mut self, input: &FunctionTemplateInput) {
        self.tag(b"fn-template-input");
        self.str(&input.name.name);
        let idx = self.bind_local(input.binding);
        self.u32(idx);
        self.opt(input.formal, |h, f| h.hash_local_ref(f));
    }

    fn hash_fn_template_clause(&mut self, clause: &FunctionTemplateClause) {
        self.tag(b"fn-template-clause");
        self.def_id(clause.formal);
        self.def_id(clause.binding);
    }

    fn hash_fn_template_interface(&mut self, iface: &FunctionTemplateInterface<'_>) {
        self.tag(b"fn-template-iface");
        let idx = self.bind_local(iface.parameter);
        self.u32(idx);
        self.hash_expr(iface.ty);
    }

    fn hash_test_template_interface(&mut self, iface: &TestTemplateInterface<'_>) {
        self.tag(b"test-template-iface");
        let idx = self.bind_local(iface.parameter);
        self.u32(idx);
        self.hash_expr(iface.ty);
    }

    fn hash_test_template_port(&mut self, port: &TestTemplatePort) {
        self.tag(b"test-template-port");
        self.str(&port.name.name);
        let idx = self.bind_local(port.binding);
        self.u32(idx);
        self.opt(port.formal, |h, f| h.hash_local_ref(f));
    }

    fn hash_use_path(&mut self, use_path: &UsePath<'_>) {
        self.tag(b"use-path");
        self.hash_path(&use_path.path);
        match &use_path.kind {
            UseKind::Simple => self.u8(0),
            UseKind::Glob => self.u8(1),
            UseKind::Multi(names) => {
                self.u8(2);
                self.slice(names, |h, id| h.str(&id.name));
            }
            UseKind::Group(paths) => {
                self.u8(3);
                self.slice(paths, HashCtx::hash_use_path);
            }
            UseKind::Alias(alias) => {
                self.u8(4);
                self.str(&alias.name);
            }
        }
    }

    fn hash_body_id(&mut self, body_id: BodyId) {
        if let Some(body) = self.package.body(body_id) {
            self.u8(1);
            self.hash_body(body);
        } else {
            self.u8(0);
        }
    }

    fn hash_body(&mut self, body: &Body<'_>) {
        self.tag(b"body");
        self.slice(body.params, HashCtx::hash_body_param);
        self.hash_expr(body.value);
    }

    fn hash_body_param(&mut self, param: &BodyParam<'_>) {
        self.tag(b"body-param");
        let idx = self.bind_local(param.hir_id);
        self.u32(idx);
        self.hash_ty_param(&param.ty);
    }

    /// Hash a [`Path`] stripping local import spelling aliases whenever `path.res`
    /// is resolved to a bound [`DefId`].
    fn hash_path(&mut self, path: &Path<'_>) {
        if let Some(def_id) = path.res {
            // Bound DefId uniquely identifies the target regardless of local
            // `use foo.Bar as Alias` spelling or anchor path length!
            self.tag(b"path:resolved");
            self.def_id(def_id);
            let non_empty_args: Vec<&[Arg<'_>]> = path
                .segments
                .iter()
                .filter(|seg| !seg.args.is_empty())
                .map(|seg| seg.args)
                .collect();
            self.usize(non_empty_args.len());
            for args in non_empty_args {
                self.slice(args, HashCtx::hash_arg);
            }
        } else {
            self.tag(b"path:unresolved");
            match path.anchor {
                PathAnchor::Local => self.u8(0),
                PathAnchor::Super(n) => {
                    self.u8(1);
                    self.u32(n);
                }
            }
            self.slice(path.segments, HashCtx::hash_path_segment);
        }
    }

    fn hash_path_segment(&mut self, seg: &PathSegment<'_>) {
        self.str(&seg.ident.name);
        self.slice(seg.args, HashCtx::hash_arg);
    }

    fn hash_arg(&mut self, arg: &Arg<'_>) {
        match arg {
            Arg::Positional(e) => {
                self.u8(0);
                self.hash_expr(e);
            }
            Arg::Named(name, e) => {
                self.u8(1);
                self.str(&name.name);
                self.hash_expr(e);
            }
            Arg::Expand(e) => {
                self.u8(2);
                self.hash_expr(e);
            }
            Arg::Implicit(e) => {
                self.u8(3);
                self.hash_expr(e);
            }
            Arg::PostLambda(e) => {
                self.u8(4);
                self.hash_expr(e);
            }
        }
    }

    fn hash_lit(&mut self, lit: &Lit) {
        match &lit.kind {
            LitKind::Integer(s) => {
                self.u8(0);
                self.str(s);
            }
            LitKind::Float(s) => {
                self.u8(1);
                self.str(s);
            }
            LitKind::String(s) => {
                self.u8(2);
                self.str(s);
            }
            LitKind::Bool(b) => {
                self.u8(3);
                self.bool(*b);
            }
            LitKind::Char(c) => {
                self.u8(4);
                self.u32(*c as u32);
            }
            LitKind::Symbol(s) => {
                self.u8(5);
                self.str(s);
            }
        }
    }

    fn hash_binop(&mut self, op: BinOp) {
        let (tag, postfix) = match op {
            BinOp::Add(p) => (1u8, Some(p)),
            BinOp::Sub(p) => (2, Some(p)),
            BinOp::Mul(p) => (3, Some(p)),
            BinOp::Div(p) => (4, Some(p)),
            BinOp::Rem(p) => (5, Some(p)),
            BinOp::Eq => (6, None),
            BinOp::Ne => (7, None),
            BinOp::Lt(p) => (8, Some(p)),
            BinOp::Gt(p) => (9, Some(p)),
            BinOp::Le => (10, None),
            BinOp::Ge => (11, None),
            BinOp::And => (12, None),
            BinOp::Or => (13, None),
            BinOp::Implies => (14, None),
        };
        self.u8(tag);
        if let Some(p) = postfix {
            self.u32(p.to_u32());
        }
    }

    fn hash_unop(&mut self, op: UnOp) {
        self.u8(match op {
            UnOp::Neg => 0,
            UnOp::Not => 1,
        });
    }

    fn hash_block(&mut self, block: &Block<'_>) {
        self.tag(b"block");
        self.slice(block.stmts, HashCtx::hash_expr);
        self.opt(block.expr, HashCtx::hash_expr);
    }

    fn hash_let_decl(&mut self, decl: &LetDecl<'_>) {
        self.tag(b"let");
        self.bool(decl.mutable);
        self.bool(decl.comptime);
        self.opt(decl.ty, HashCtx::hash_expr);
        self.opt(decl.init, HashCtx::hash_expr);
        self.hash_pattern(&decl.pattern);
        self.opt(decl.guard, HashCtx::hash_expr);
        self.opt(decl.otherwise, HashCtx::hash_expr);
    }

    fn hash_cond_arm(&mut self, arm: &CondictionArm<'_>) {
        self.tag(b"cond-arm");
        self.opt(arm.cond, HashCtx::hash_expr);
        self.hash_expr(arm.body);
    }

    fn hash_pattern_arm(&mut self, arm: &PatternArm<'_>) {
        self.tag(b"pat-arm");
        self.hash_pattern(&arm.pat);
        self.opt(arm.guard, HashCtx::hash_expr);
        self.hash_expr(arm.body);
        if let Some(imported) = self.package.match_arm_imports.get(&arm.hir_id) {
            self.u8(1);
            self.hash_expr(imported);
        } else {
            self.u8(0);
        }
    }

    fn hash_field_expr(&mut self, field: &FieldExpr<'_>) {
        self.str(&field.ident.name);
        self.hash_expr(field.expr);
    }

    fn hash_code_sub(&mut self, sub: &CodeSubstitution<'_>) {
        self.str(&sub.port.name);
        self.hash_expr(sub.binding);
    }

    fn hash_code_ctx_binding(&mut self, b: &CodeContextBinding<'_>) {
        let idx = self.bind_local(b.hir_id);
        self.u32(idx);
        self.str(&b.name.name);
        self.hash_expr(b.ty);
        self.opt(b.default, HashCtx::hash_expr);
    }

    fn hash_closure_param(&mut self, p: &ClosureParam<'_>) {
        let idx = self.bind_local(p.hir_id);
        self.u32(idx);
        self.hash_pattern(&p.pat);
        self.opt(p.ty, HashCtx::hash_expr);
    }

    fn hash_closure_env_binding(&mut self, b: &ClosureEnvironmentBinding<'_>) {
        self.str(&b.name.name);
        self.hash_expr(b.ty);
        self.opt(b.value, HashCtx::hash_expr);
    }

    fn hash_expr(&mut self, expr: &Expr<'_>) {
        // Note: `expr.span` and raw `expr.hir_id` are intentionally omitted!
        match &expr.kind {
            ExprKind::DeliveredType(term) => {
                self.tag(b"e:delivered-type");
                self.u32(term.0);
            }
            ExprKind::ConstantObjectEntry(base, index) => {
                self.tag(b"e:const-obj-entry");
                self.hash_expr(base);
                self.usize(*index);
            }
            ExprKind::Lit(lit) => {
                self.tag(b"e:lit");
                self.hash_lit(lit);
            }
            ExprKind::CodeQuote(body, subs) => {
                self.tag(b"e:code-quote");
                self.hash_expr(body);
                self.slice(subs, HashCtx::hash_code_sub);
            }
            ExprKind::CodePatternQuote(pat, subs) => {
                self.tag(b"e:code-pat-quote");
                self.hash_pattern(pat);
                self.slice(subs, HashCtx::hash_code_sub);
            }
            ExprKind::CodeSplice(body, subs) => {
                self.tag(b"e:code-splice");
                self.hash_expr(body);
                self.slice(subs, HashCtx::hash_code_sub);
            }
            ExprKind::ContextualExprType(bindings, result) => {
                self.tag(b"e:ctx-expr-ty");
                self.slice(bindings, HashCtx::hash_code_ctx_binding);
                self.hash_expr(result);
            }
            ExprKind::UnsafeContextualExprType(bindings, result) => {
                self.tag(b"e:unsafe-ctx-expr-ty");
                self.slice(bindings, HashCtx::hash_code_ctx_binding);
                self.hash_expr(result);
            }
            ExprKind::ContextualPatternType(subject, bindings) => {
                self.tag(b"e:ctx-pat-ty");
                self.hash_expr(subject);
                self.slice(bindings, HashCtx::hash_code_ctx_binding);
            }
            ExprKind::LiteralConversion { literal, suffix } => {
                self.tag(b"e:lit-conv");
                self.hash_expr(literal);
                self.str(&suffix.name);
            }
            ExprKind::Path(path) => {
                self.tag(b"e:path");
                self.hash_path(path);
            }
            ExprKind::UnresolvedIdent(name) => {
                self.tag(b"e:unresolved");
                self.str(name);
            }
            ExprKind::TacticParameter(idx) => {
                self.tag(b"e:tactic-param");
                self.usize(*idx);
            }
            ExprKind::TacticArgument(e) => {
                self.tag(b"e:tactic-arg");
                self.hash_expr(e);
            }
            ExprKind::PostLambdaBody(body_id) => {
                self.tag(b"e:post-lambda");
                self.hash_body_id(*body_id);
            }
            ExprKind::ResolvedLocal(_name, target) => {
                self.tag(b"e:local");
                self.hash_local_ref(*target);
            }
            ExprKind::ResolvedFnParam(_name, target) => {
                self.tag(b"e:fn-param");
                self.hash_local_ref(*target);
            }
            ExprKind::ResolvedClauseParam(_name, def_id) => {
                self.tag(b"e:clause-param");
                self.hash_clause_ref(*def_id);
            }
            ExprKind::ResolvedDef {
                name: _,
                has_clause_param,
                def_id,
            } => {
                // Local import alias spelling (`name`) is strictly stripped!
                self.tag(b"e:def");
                self.bool(*has_clause_param);
                self.def_id(*def_id);
            }
            ExprKind::ResolvedLoopLabel(_name, target) => {
                self.tag(b"e:loop-label");
                self.hash_local_ref(*target);
            }
            ExprKind::SelfValue => self.tag(b"e:self"),
            ExprKind::Index(base, args) => {
                self.tag(b"e:index");
                self.hash_expr(base);
                self.slice(args, HashCtx::hash_arg);
            }
            ExprKind::Range {
                start,
                end,
                inclusive,
            } => {
                self.tag(b"e:range");
                self.opt(*start, HashCtx::hash_expr);
                self.opt(*end, HashCtx::hash_expr);
                self.bool(*inclusive);
            }
            ExprKind::Application(callee, args) => {
                self.tag(b"e:app");
                self.hash_expr(callee);
                self.slice(args, HashCtx::hash_arg);
            }
            ExprKind::ExtendedApplication(callee, args) => {
                self.tag(b"e:ext-app");
                self.hash_expr(callee);
                self.slice(args, HashCtx::hash_arg);
            }
            ExprKind::CollectedProperties(fields) => {
                self.tag(b"e:collected-props");
                self.slice(fields, HashCtx::hash_field_expr);
            }
            ExprKind::NFApplication(callee, args) => {
                self.tag(b"e:nf-app");
                self.hash_expr(callee);
                self.slice(args, HashCtx::hash_arg);
            }
            ExprKind::Binary(op, lhs, rhs) => {
                self.tag(b"e:bin");
                self.hash_binop(*op);
                self.hash_expr(lhs);
                self.hash_expr(rhs);
            }
            ExprKind::Unary(op, operand) => {
                self.tag(b"e:un");
                self.hash_unop(*op);
                self.hash_expr(operand);
            }
            ExprKind::If(cond, then_block, else_expr) => {
                self.tag(b"e:if");
                self.hash_expr(cond);
                self.hash_block(then_block);
                self.opt(*else_expr, HashCtx::hash_expr);
            }
            ExprKind::When(arms) => {
                self.tag(b"e:when");
                self.slice(arms, HashCtx::hash_cond_arm);
            }
            ExprKind::Block(block) => {
                self.tag(b"e:block");
                self.bind_local(expr.hir_id);
                self.hash_block(block);
            }
            ExprKind::UnsafeBlock(block) => {
                self.tag(b"e:unsafe-block");
                self.bind_local(expr.hir_id);
                self.hash_block(block);
            }
            ExprKind::ComptimeBlock(block) => {
                self.tag(b"e:comptime-block");
                self.bind_local(expr.hir_id);
                self.hash_block(block);
            }
            ExprKind::Loop(block) => {
                self.tag(b"e:loop");
                self.bind_local(expr.hir_id);
                self.hash_block(block);
            }
            ExprKind::Match(scrutinee, arms) => {
                self.tag(b"e:match");
                self.hash_expr(scrutinee);
                self.slice(arms, HashCtx::hash_pattern_arm);
            }
            ExprKind::EffectRequest(e) => {
                self.tag(b"e:effect-req");
                self.hash_expr(e);
            }
            ExprKind::Await(e) => {
                self.tag(b"e:await");
                self.hash_expr(e);
            }
            ExprKind::EffectHandle(e, arms) => {
                self.tag(b"e:effect-handle");
                self.hash_expr(e);
                self.slice(arms, HashCtx::hash_pattern_arm);
            }
            ExprKind::HandlerApplication(operand, handler) => {
                self.tag(b"e:handler-app");
                self.hash_expr(operand);
                self.hash_expr(handler);
            }
            ExprKind::Assign(lhs, rhs) => {
                self.tag(b"e:assign");
                self.hash_expr(lhs);
                self.hash_expr(rhs);
            }
            ExprKind::AssignOp(op, lhs, rhs) => {
                self.tag(b"e:assign-op");
                self.hash_binop(*op);
                self.hash_expr(lhs);
                self.hash_expr(rhs);
            }
            ExprKind::Assumes(e) => {
                self.tag(b"e:assumes");
                self.hash_expr(e);
            }
            ExprKind::Asserts(e) => {
                self.tag(b"e:asserts");
                self.hash_expr(e);
            }
            ExprKind::Invariant(e) => {
                self.tag(b"e:invariant");
                self.hash_expr(e);
            }
            ExprKind::Decreases(e) => {
                self.tag(b"e:decreases");
                self.hash_expr(e);
            }
            ExprKind::Defer(e) => {
                self.tag(b"e:defer");
                self.hash_expr(e);
            }
            ExprKind::InlineControl(e) => {
                self.tag(b"e:inline-ctrl");
                self.hash_expr(e);
            }
            ExprKind::RefinedType { requirement, base } => {
                self.tag(b"e:refined-ty");
                self.hash_expr(requirement);
                self.hash_expr(base);
            }
            ExprKind::RefinementSubject => self.tag(b"e:refinement-subj"),
            ExprKind::RefinementValueSubject => self.tag(b"e:refinement-val-subj"),
            ExprKind::Return(e) => {
                self.tag(b"e:return");
                self.opt(*e, HashCtx::hash_expr);
            }
            ExprKind::OptionPropagate(e) => {
                self.tag(b"e:opt-prop");
                self.hash_expr(e);
            }
            ExprKind::Resume(e) => {
                self.tag(b"e:resume");
                self.opt(*e, HashCtx::hash_expr);
            }
            ExprKind::Break(id) => {
                self.tag(b"e:break");
                self.str(&id.name);
            }
            ExprKind::BreakTo(target) => {
                self.tag(b"e:break-to");
                self.hash_local_ref(*target);
            }
            ExprKind::Continue(id) => {
                self.tag(b"e:continue");
                self.str(&id.name);
            }
            ExprKind::ContinueTo(target) => {
                self.tag(b"e:continue-to");
                self.hash_local_ref(*target);
            }
            ExprKind::Projection(base, field) => {
                self.tag(b"e:proj");
                self.hash_expr(base);
                self.str(&field.name);
                if let Some(&member_def) = self.package.member_projections.get(&expr.hir_id) {
                    self.u8(1);
                    self.def_id(member_def);
                } else {
                    self.u8(0);
                }
            }
            ExprKind::Tuple(elems) => {
                self.tag(b"e:tuple");
                self.slice(elems, HashCtx::hash_expr);
            }
            ExprKind::List(elems) => {
                self.tag(b"e:list");
                self.slice(elems, HashCtx::hash_expr);
            }
            ExprKind::Object(entries) => {
                self.tag(b"e:object");
                self.slice(entries, |h, entry| match entry {
                    ObjectEntry::Value(e) => {
                        h.u8(0);
                        h.hash_expr(e);
                    }
                    ObjectEntry::Property(f) => {
                        h.u8(1);
                        h.hash_field_expr(f);
                    }
                });
            }
            ExprKind::Ref(e) => {
                self.tag(b"e:ref");
                self.hash_expr(e);
            }
            ExprKind::Deref(e) => {
                self.tag(b"e:deref");
                self.hash_expr(e);
            }
            ExprKind::ErrorNew(e) => {
                self.tag(b"e:err-new");
                self.hash_expr(e);
            }
            ExprKind::ErrorPropagate(e) => {
                self.tag(b"e:err-prop");
                self.hash_expr(e);
            }
            ExprKind::ErrorHandle {
                value,
                before,
                arms,
                after,
            } => {
                self.tag(b"e:err-handle");
                self.hash_expr(value);
                self.opt(*before, HashCtx::hash_pattern_arm);
                self.slice(arms, HashCtx::hash_pattern_arm);
                self.opt(*after, HashCtx::hash_pattern_arm);
            }
            ExprKind::Closure(params, ret_ty, body_id) => {
                self.tag(b"e:closure");
                self.slice(params, HashCtx::hash_closure_param);
                self.opt(*ret_ty, HashCtx::hash_expr);
                self.hash_body_id(*body_id);
            }
            ExprKind::Cast(e, ty) => {
                self.tag(b"e:cast");
                self.hash_expr(e);
                self.hash_expr(ty);
            }
            ExprKind::DynCast(e, ty) => {
                self.tag(b"e:dyn-cast");
                self.hash_expr(e);
                self.hash_expr(ty);
            }
            ExprKind::Let(decl) => {
                self.tag(b"e:let");
                self.hash_let_decl(decl);
            }
            ExprKind::Semi(e) => {
                self.tag(b"e:semi");
                self.hash_expr(e);
            }
            ExprKind::Item(owner) => {
                self.tag(b"e:item");
                self.hash_owner_ref(*owner);
            }
            ExprKind::Undefined => self.tag(b"e:undefined"),
            ExprKind::Null => self.tag(b"e:null"),
            ExprKind::Unit => self.tag(b"e:unit"),
            ExprKind::For {
                label,
                pat,
                guard,
                iter,
                body,
            } => {
                self.tag(b"e:for");
                self.bind_local(expr.hir_id);
                self.opt(*label, |h, id| h.str(&id.name));
                self.hash_expr(iter);
                self.hash_pattern(pat);
                self.opt(*guard, HashCtx::hash_expr);
                self.hash_block(body);
            }
            ExprKind::InlineIf {
                cond,
                then_expr,
                else_expr,
            } => {
                self.tag(b"e:inline-if");
                self.hash_expr(cond);
                self.hash_expr(then_expr);
                self.opt(*else_expr, HashCtx::hash_expr);
            }
            ExprKind::InlineMatch(arms) => {
                self.tag(b"e:inline-match");
                self.slice(arms, HashCtx::hash_pattern_arm);
            }
            ExprKind::InlineFor {
                label,
                pat,
                iter,
                body,
            } => {
                self.tag(b"e:inline-for");
                self.bind_local(expr.hir_id);
                self.opt(*label, |h, id| h.str(&id.name));
                self.hash_expr(iter);
                self.hash_pattern(pat);
                self.hash_expr(body);
            }
            ExprKind::TyPtr(e) => {
                self.tag(b"t:ptr");
                self.hash_expr(e);
            }
            ExprKind::TyClosure(env, sig) => {
                self.tag(b"t:closure");
                self.hash_expr(env);
                self.hash_expr(sig);
            }
            ExprKind::TyClosureEnvironment(bindings) => {
                self.tag(b"t:closure-env");
                self.slice(bindings, HashCtx::hash_closure_env_binding);
            }
            ExprKind::TyOptional(e) => {
                self.tag(b"t:opt");
                self.hash_expr(e);
            }
            ExprKind::TyTraitObject(e) => {
                self.tag(b"t:dyn");
                self.hash_expr(e);
            }
            ExprKind::LiftType(e) => {
                self.tag(b"t:lift");
                self.hash_expr(e);
            }
            ExprKind::TyFn(params) => {
                self.tag(b"t:fn");
                self.slice(params, HashCtx::hash_ty_param);
            }
            ExprKind::TyComptimeFn(params) => {
                self.tag(b"t:comptime-fn");
                self.slice(params, HashCtx::hash_ty_param);
            }
            ExprKind::TyModifiedFn(mods, params) => {
                self.tag(b"t:mod-fn");
                self.hash_fn_type_modifiers(*mods);
                self.slice(params, HashCtx::hash_ty_param);
            }
            ExprKind::TyNFFn(params) => {
                self.tag(b"t:nf-fn");
                self.slice(params, HashCtx::hash_ty_param);
            }
            ExprKind::TyFnArrow(a, b) => {
                self.tag(b"t:arrow");
                self.hash_expr(a);
                self.hash_expr(b);
            }
            ExprKind::ReachabilityQualifiedType { targets, inner } => {
                self.tag(b"t:reach-qual");
                self.slice(targets, |h, target| h.hash_expr(target));
                self.hash_expr(inner);
            }
            ExprKind::ErrorQualifiedType(e, t) => {
                self.tag(b"t:err-qual");
                self.hash_expr(e);
                self.hash_expr(t);
            }
            ExprKind::EffectQualifiedType(e, t) => {
                self.tag(b"t:eff-qual");
                self.hash_expr(e);
                self.hash_expr(t);
            }
            ExprKind::TyPlaceholder => self.tag(b"t:placeholder"),
            ExprKind::TyNoReturn => self.tag(b"t:never"),
            ExprKind::TyVoid => self.tag(b"t:void"),
            ExprKind::TyAny => self.tag(b"t:any"),
            ExprKind::TyType => self.tag(b"t:type"),
            ExprKind::TySelf => self.tag(b"t:self"),
            ExprKind::TermTypedWith => self.tag(b"p:typed"),
            ExprKind::TraitBound(a, b) => {
                self.tag(b"p:trait-bound");
                self.hash_expr(a);
                self.hash_expr(b);
            }
            ExprKind::LambdaBound => self.tag(b"p:lambda-bound"),
            ExprKind::TermTraitBound => self.tag(b"p:term-trait-bound"),
            ExprKind::Implication => self.tag(b"p:implication"),
            ExprKind::Subtype => self.tag(b"p:subtype"),
            ExprKind::Forall => self.tag(b"p:forall"),
            ExprKind::Exist => self.tag(b"p:exist"),
            ExprKind::Builtin(sym) => {
                self.tag(b"e:builtin");
                self.str(sym);
            }
            ExprKind::TakeOld(e) => {
                self.tag(b"e:take-old");
                self.hash_expr(e);
            }
            ExprKind::TakeCell(e) => {
                self.tag(b"e:take-cell");
                self.hash_expr(e);
            }
            ExprKind::TakeRefCell { target, range } => {
                self.tag(b"e:take-refcell");
                self.hash_expr(target);
                self.opt(*range, |h, r| h.hash_expr(r));
            }
            ExprKind::TakeReach(e) => {
                self.tag(b"e:take-reach");
                self.hash_expr(e);
            }
            ExprKind::TakeCallOutcomes(e) => {
                self.tag(b"e:take-call-outcomes");
                self.hash_expr(e);
            }
            ExprKind::TakeDropOutcomes(e) => {
                self.tag(b"e:take-drop-outcomes");
                self.hash_expr(e);
            }
            ExprKind::TakeCallView(e) => {
                self.tag(b"e:take-call-view");
                self.hash_expr(e);
            }
            ExprKind::TakeBitVec(e) => {
                self.tag(b"e:take-bitvec");
                self.hash_expr(e);
            }
            ExprKind::TakeTagName(e) => {
                self.tag(b"e:take-tag-name");
                self.hash_expr(e);
            }
            ExprKind::TakeAttribute(e) => {
                self.tag(b"e:take-attr");
                self.hash_expr(e);
            }
            ExprKind::TakeIntrinsic(e) => {
                self.tag(b"e:take-intrinsic");
                self.hash_expr(e);
            }
            ExprKind::TakeTupleEnumerate(e) => {
                self.tag(b"e:take-tuple-enum");
                self.hash_expr(e);
            }
            ExprKind::TakeTupleIndexed(e) => {
                self.tag(b"e:take-tuple-idx");
                self.hash_expr(e);
            }
            ExprKind::TypeOf(e) => {
                self.tag(b"e:typeof");
                self.hash_expr(e);
            }
            ExprKind::MultiDeref(e) => {
                self.tag(b"e:multi-deref");
                self.hash_expr(e);
            }
            ExprKind::DstDeref(e) => {
                self.tag(b"e:dst-deref");
                self.hash_expr(e);
            }
            ExprKind::Attributed(attr, target) => {
                self.tag(b"e:attributed");
                self.hash_expr(attr);
                self.hash_expr(target);
            }
            ExprKind::Invalid => self.tag(b"e:invalid"),
        }
    }

    fn hash_field_pat(&mut self, field: &FieldPat<'_>) {
        self.str(&field.ident.name);
        self.hash_pattern(&field.pat);
    }

    fn hash_code_pat_output(&mut self, out: &CodePatternOutput) {
        self.str(&out.port.name);
        let idx = self.bind_local(out.hir_id);
        self.u32(idx);
    }

    fn hash_type_pat_arg(&mut self, arg: &TypePatternArg<'_>) {
        self.opt(arg.name, |h, id| h.str(&id.name));
        self.hash_pattern(&arg.pattern);
    }

    fn hash_bit_segment(&mut self, seg: &BitSegment<'_>) {
        match seg {
            BitSegment::Literal { spelling, .. } => {
                self.u8(0);
                self.str(spelling);
            }
            BitSegment::Typed { pattern, ty } => {
                self.u8(1);
                self.hash_pattern(pattern);
                self.hash_expr(ty);
            }
            BitSegment::Computed(expr) => {
                self.u8(2);
                self.hash_expr(expr);
            }
        }
    }

    fn hash_pattern(&mut self, pat: &Pattern<'_>) {
        // `pat.span` and raw `pat.hir_id` are intentionally omitted!
        match &pat.kind {
            PatternKind::CodeSplice(expr, outputs) => {
                self.tag(b"pat:code-splice");
                self.hash_expr(expr);
                self.slice(outputs, HashCtx::hash_code_pat_output);
            }
            PatternKind::Then(p1, e, p2) => {
                self.tag(b"pat:then");
                self.hash_pattern(p1);
                self.hash_expr(e);
                self.hash_pattern(p2);
            }
            PatternKind::Guard(p, g) => {
                self.tag(b"pat:guard");
                self.hash_pattern(p);
                self.hash_expr(g);
            }
            PatternKind::Wild => self.tag(b"pat:wild"),
            PatternKind::Projection(base, field) => {
                self.tag(b"pat:proj");
                self.hash_pattern(base);
                self.str(&field.name);
            }
            PatternKind::Binding(mode, _ident, sub) => {
                self.tag(b"pat:binding");
                self.u8(match mode {
                    BindingMode::ByValue => 0,
                    BindingMode::ByRef => 1,
                });
                let idx = self.bind_local(pat.hir_id);
                self.u32(idx);
                self.opt(*sub, HashCtx::hash_pattern);
            }
            PatternKind::Const(expr) => {
                self.tag(b"pat:const");
                self.hash_expr(expr);
            }
            PatternKind::Comptime(expr) => {
                self.tag(b"pat:comptime");
                self.hash_expr(expr);
            }
            PatternKind::Tuple(pats) => {
                self.tag(b"pat:tuple");
                self.slice(pats, HashCtx::hash_pattern);
            }
            PatternKind::NormalForm(head, args) => {
                self.tag(b"pat:nf");
                self.hash_expr(head);
                self.slice(args, HashCtx::hash_type_pat_arg);
            }
            PatternKind::Struct(head, fields, has_rest) => {
                self.tag(b"pat:struct");
                self.hash_pattern(head);
                self.slice(fields, HashCtx::hash_field_pat);
                self.bool(*has_rest);
            }
            PatternKind::List(pats, rest) => {
                self.tag(b"pat:list");
                self.slice(pats, HashCtx::hash_pattern);
                self.opt(*rest, HashCtx::hash_pattern);
            }
            PatternKind::AppTuple(head, args) => {
                self.tag(b"pat:app-tuple");
                self.hash_pattern(head);
                self.slice(args, HashCtx::hash_pattern);
            }
            PatternKind::AppStruct(head, fields) => {
                self.tag(b"pat:app-struct");
                self.hash_pattern(head);
                self.slice(fields, HashCtx::hash_field_pat);
            }
            PatternKind::OptionSome(p) => {
                self.tag(b"pat:some");
                self.hash_pattern(p);
            }
            PatternKind::OptionNull => self.tag(b"pat:null"),
            PatternKind::ErrorOk(p) => {
                self.tag(b"pat:ok");
                self.hash_pattern(p);
            }
            PatternKind::ErrorErr(p) => {
                self.tag(b"pat:err");
                self.hash_pattern(p);
            }
            PatternKind::Or(pats) => {
                self.tag(b"pat:or");
                self.slice(pats, HashCtx::hash_pattern);
            }
            PatternKind::Concat(a, b) => {
                self.tag(b"pat:concat");
                self.hash_pattern(a);
                self.hash_pattern(b);
            }
            PatternKind::Typed(p, ty) => {
                self.tag(b"pat:typed");
                self.hash_pattern(p);
                self.hash_expr(ty);
            }
            PatternKind::HandlerBind(p, cap) => {
                self.tag(b"pat:handler_bind");
                self.hash_pattern(p);
                self.hash_expr(cap);
            }
            PatternKind::Not(p) => {
                self.tag(b"pat:not");
                self.hash_pattern(p);
            }
            PatternKind::Ref(p) => {
                self.tag(b"pat:ref");
                self.hash_pattern(p);
            }
            PatternKind::Range(start, end, bound) => {
                self.tag(b"pat:range");
                self.opt(*start, HashCtx::hash_expr);
                self.opt(*end, HashCtx::hash_expr);
                self.u8(match bound {
                    BoundType::Inclusive => 0,
                    BoundType::Exclusive => 1,
                });
            }
            PatternKind::Async(inner) => {
                self.tag(b"pat:async");
                self.hash_pattern(inner);
            }
            PatternKind::BitVec { radix, segments } => {
                self.tag(b"pat:bitvec");
                self.u32(*radix);
                self.slice(segments, HashCtx::hash_bit_segment);
            }
            PatternKind::Invalid => self.tag(b"pat:invalid"),
        }
    }
}
