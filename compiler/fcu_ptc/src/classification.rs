//! Type classification (`TypeKind` lattice), `HasField`, `NotSized`, and `Matches`
//! decision procedures over `SemanticPool` + `PtcQueryWorld` + `EGraph`.

use std::collections::BTreeMap;

use semantic_pool::{
    DeclId, NominalKind, NormalFormRole, Primitive, Sort, SymId, TermData, TermId, TypeRef,
};
use smallvec::SmallVec;

use crate::congruence::{EGraph, ENodeKey, NodeId};
use crate::context::{LocalPtcStack, PtcQueryWorld};
use crate::formula::{Budget, MatchDomain, MatchPattern, QueryOutcome, TypeKind};

/// Active classification / structural / layout constraints from the current CDCL trail.
#[derive(Default)]
pub struct ClassificationConstraints {
    pub kinds: Vec<(NodeId, TypeKind, bool)>,
    pub fields: Vec<(NodeId, SymId, Option<NodeId>, bool)>,
    pub not_sized: Vec<(NodeId, bool)>,
    pub matches: Vec<(MatchDomain, NodeId, MatchPattern, bool)>,
}

/// Outcome of checking classification, field, sizedness, and pattern constraints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClassificationStatus {
    Consistent {
        implied_unions: Vec<(NodeId, NodeId)>,
    },
    Conflict,
    Unknown,
}

/// Check all active `HasKind`, `HasField`, `NotSized`, and `Matches` atoms against `egraph` + `world`.
pub fn check_classification<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    stack: &LocalPtcStack,
    egraph: &mut EGraph,
    constraints: &ClassificationConstraints,
    budget: &mut Budget,
) -> Result<ClassificationStatus, QueryOutcome> {
    let mut implied_unions = Vec::new();

    // ── 1. `HasKind` lattice checks across equivalence classes ───────────────
    if !constraints.kinds.is_empty() {
        let mut by_class: BTreeMap<NodeId, SmallVec<[(TypeKind, bool); 4]>> = BTreeMap::new();
        for &(node, kind, truth) in &constraints.kinds {
            budget.tick()?;
            let root = egraph.find(node);
            // Check against every concrete member in `root`'s equivalence class.
            for member in egraph.class_members(root) {
                if let ENodeKey::Type(tr) = egraph.node(member).key {
                    if let Some(eval) = kind.evaluate_in(world, tr.core) {
                        if eval != truth {
                            return Ok(ClassificationStatus::Conflict);
                        }
                    }
                }
            }
            let list = by_class.entry(root).or_default();
            // Pairwise lattice consistency with all other `HasKind` literals on this class.
            for &(prev_kind, prev_truth) in list.iter() {
                if let Some(expected) = prev_kind.consequence(prev_truth, kind) {
                    if expected != truth {
                        return Ok(ClassificationStatus::Conflict);
                    }
                }
                if let Some(expected_prev) = kind.consequence(truth, prev_kind) {
                    if expected_prev != prev_truth {
                        return Ok(ClassificationStatus::Conflict);
                    }
                }
            }
            list.push((kind, truth));
        }
    }

    // ── 2. `HasField` checks + field-type unification ────────────────────────
    if !constraints.fields.is_empty() {
        // Track positive field claims per `(subject_root, field_sym)` for EUF congruence.
        let mut pos_field_types: BTreeMap<(NodeId, SymId), SmallVec<[NodeId; 2]>> = BTreeMap::new();
        let mut neg_fields: Vec<(NodeId, SymId, Option<NodeId>)> = Vec::new();

        for &(subj, field, field_ty, truth) in &constraints.fields {
            budget.tick()?;
            let root = egraph.find(subj);
            let mut concrete_has: Option<bool> = None;
            let mut resolved_ty_node: Option<NodeId> = None;

            for member in egraph.class_members(root) {
                if let ENodeKey::Type(tr) = egraph.node(member).key {
                    match eval_has_field(world, stack, egraph, tr, field, budget)? {
                        FieldEval::Present(actual_ty_node) => {
                            concrete_has = Some(true);
                            if resolved_ty_node.is_none() {
                                resolved_ty_node = actual_ty_node;
                            }
                        }
                        FieldEval::Absent => {
                            concrete_has = Some(false);
                        }
                        FieldEval::Unknown => {}
                    }
                }
            }

            if truth {
                if concrete_has == Some(false) {
                    return Ok(ClassificationStatus::Conflict);
                }
                if let (Some(actual), Some(expected)) = (resolved_ty_node, field_ty) {
                    if egraph.are_provably_distinct(actual, expected) {
                        return Ok(ClassificationStatus::Conflict);
                    }
                    if !egraph.same_class(actual, expected) {
                        implied_unions.push((actual, expected));
                    }
                }
                let entry = pos_field_types.entry((root, field)).or_default();
                if let Some(expected) = field_ty {
                    for &prev in entry.iter() {
                        if egraph.are_provably_distinct(prev, expected) {
                            return Ok(ClassificationStatus::Conflict);
                        }
                        if !egraph.same_class(prev, expected) {
                            implied_unions.push((prev, expected));
                        }
                    }
                    entry.push(expected);
                }
                if let Some(actual) = resolved_ty_node {
                    for &prev in entry.iter() {
                        if egraph.are_provably_distinct(prev, actual) {
                            return Ok(ClassificationStatus::Conflict);
                        }
                        if !egraph.same_class(prev, actual) {
                            implied_unions.push((prev, actual));
                        }
                    }
                    entry.push(actual);
                }
            } else {
                // `¬HasField { subject, field, field_ty }`:
                if let Some(expected) = field_ty {
                    if concrete_has == Some(true) {
                        if let Some(actual) = resolved_ty_node {
                            if egraph.same_class(actual, expected) {
                                return Ok(ClassificationStatus::Conflict);
                            }
                        }
                    }
                } else if concrete_has == Some(true) {
                    return Ok(ClassificationStatus::Conflict);
                }
                neg_fields.push((root, field, field_ty));
            }
        }

        // Cross-check positive vs negative field atoms on the same `(subject_root, field)`.
        for (root, field, neg_ty) in neg_fields {
            if let Some(pos_tys) = pos_field_types.get(&(root, field)) {
                match neg_ty {
                    None => return Ok(ClassificationStatus::Conflict),
                    Some(nty) => {
                        if pos_tys.iter().any(|&pty| egraph.same_class(pty, nty)) {
                            return Ok(ClassificationStatus::Conflict);
                        }
                    }
                }
            }
        }
    }

    // ── 3. `NotSized` checks (strictly rejects comptime-only types as Unknown) ─
    if !constraints.not_sized.is_empty() {
        let mut by_class: BTreeMap<NodeId, bool> = BTreeMap::new();
        for &(node, truth) in &constraints.not_sized {
            budget.tick()?;
            let root = egraph.find(node);
            if let Some(&prev) = by_class.get(&root) {
                if prev != truth {
                    return Ok(ClassificationStatus::Conflict);
                }
            } else {
                by_class.insert(root, truth);
            }
            for member in egraph.class_members(root) {
                if let ENodeKey::Type(tr) = egraph.node(member).key {
                    match eval_not_sized(world, tr.core, 0) {
                        NotSizedEval::Known(val) => {
                            if val != truth {
                                return Ok(ClassificationStatus::Conflict);
                            }
                        }
                        NotSizedEval::InvalidComptimeOnly => {
                            return Ok(ClassificationStatus::Unknown);
                        }
                        NotSizedEval::Unknown => {}
                    }
                }
            }
        }
    }

    // ── 4. `Matches` structural pattern checks ───────────────────────────────
    if !constraints.matches.is_empty() {
        // Track direct `Head(decl)` claims per exact subject node (no blind propagation across non-structural Eq).
        let mut direct_heads: BTreeMap<NodeId, DeclId> = BTreeMap::new();
        for (domain, subj, pat, truth) in &constraints.matches {
            budget.tick()?;
            if let MatchPattern::Head(decl) = pat {
                if *truth {
                    if let Some(&prev) = direct_heads.get(subj) {
                        if prev != *decl {
                            return Ok(ClassificationStatus::Conflict);
                        }
                    } else {
                        direct_heads.insert(*subj, *decl);
                    }
                }
            }
            match eval_matches(world, stack, egraph, *domain, *subj, pat, budget, 0)? {
                Some(val) if val != *truth => return Ok(ClassificationStatus::Conflict),
                _ => {}
            }
            // If positive `Exact(t)` holds, propagate equality `subj == t` back to EUF!
            if *truth {
                if let MatchPattern::Exact(target_term) = pat {
                    let target_node = egraph.intern_term(world, stack, *target_term, budget)?;
                    if egraph.are_provably_distinct(*subj, target_node) {
                        return Ok(ClassificationStatus::Conflict);
                    }
                    if !egraph.same_class(*subj, target_node) {
                        implied_unions.push((*subj, target_node));
                    }
                }
            }
        }
    }

    Ok(ClassificationStatus::Consistent { implied_unions })
}

// ── Field Evaluation Helper ──────────────────────────────────────────────────

enum FieldEval {
    Present(Option<NodeId>),
    Absent,
    Unknown,
}

fn eval_has_field<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    stack: &LocalPtcStack,
    egraph: &mut EGraph,
    tr: TypeRef,
    field: SymId,
    budget: &mut Budget,
) -> Result<FieldEval, QueryOutcome> {
    let data = world.pool().view(tr.core);
    match data {
        TermData::Record(fields) => {
            if let Some((_, fty)) = fields.into_iter().find(|(name, _)| *name == field) {
                let node = egraph.intern_type_ref(
                    world,
                    stack,
                    TypeRef {
                        core: fty,
                        env: tr.env,
                    },
                    budget,
                )?;
                Ok(FieldEval::Present(Some(node)))
            } else {
                Ok(FieldEval::Absent)
            }
        }
        TermData::Nominal { decl, args } => {
            if let Some(summary) = world.struct_fields(decl) {
                let found = summary
                    .names
                    .iter()
                    .zip(summary.types.iter())
                    .find(|&(n, _)| *n == field)
                    .map(|(_, &ty)| ty);
                if let Some(raw_ty) = found {
                    // Check if raw_ty matches a nominal type parameter and substitute when concrete.
                    let type_params = world.nominal_type_params(decl);
                    let resolved_ty = substitute_nominal_param(raw_ty, &type_params, &args);
                    let node = egraph.intern_type_ref(
                        world,
                        stack,
                        TypeRef {
                            core: resolved_ty,
                            env: tr.env,
                        },
                        budget,
                    )?;
                    Ok(FieldEval::Present(Some(node)))
                } else {
                    Ok(FieldEval::Absent)
                }
            } else if matches!(
                world.nominal_kind(decl),
                Some(NominalKind::Enum | NominalKind::Newtype)
            ) {
                Ok(FieldEval::Absent)
            } else {
                Ok(FieldEval::Unknown)
            }
        }
        TermData::NormalForm {
            head,
            sort: Sort::Type,
            ..
        } if matches!(
            world.normal_form_role(head),
            Some(
                NormalFormRole::Tuple
                    | NormalFormRole::List
                    | NormalFormRole::Array
                    | NormalFormRole::MaybeUninitStorage
                    | NormalFormRole::ManuallyDropStorage
                    | NormalFormRole::SimdVector
            )
        ) =>
        {
            Ok(FieldEval::Absent)
        }
        TermData::Primitive(_)
        | TermData::DomainMarker(_)
        | TermData::Optional(_)
        | TermData::Pointer(_)
        | TermData::Lift(_)
        | TermData::Tuple(_)
        | TermData::Function { .. }
        | TermData::ComptimeFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::PureFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::NormalFormFunction { .. }
        | TermData::TraitObject { .. }
        | TermData::ErrorResult { .. }
        | TermData::Computation { .. }
        | TermData::Closure { .. } => Ok(FieldEval::Absent),
        _ => Ok(FieldEval::Unknown),
    }
}

fn substitute_nominal_param(raw_ty: TermId, params: &[TermId], args: &[TermId]) -> TermId {
    if params.len() == args.len() {
        for (&p, &a) in params.iter().zip(args.iter()) {
            if raw_ty == p {
                return a;
            }
        }
    }
    raw_ty
}

// ── NotSized Evaluation Helper ───────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotSizedEval {
    Known(bool),
    InvalidComptimeOnly,
    Unknown,
}

pub fn eval_not_sized<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    ty: TermId,
    depth: usize,
) -> NotSizedEval {
    if depth >= 64 {
        return NotSizedEval::Unknown;
    }
    let data = world.pool().view(ty);
    match data {
        TermData::Primitive(p) => {
            if p.is_comptime_only() {
                NotSizedEval::InvalidComptimeOnly
            } else {
                NotSizedEval::Known(false)
            }
        }
        TermData::DomainMarker(_)
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::Lift(_) => NotSizedEval::InvalidComptimeOnly,
        TermData::Function { params, .. } => {
            if params.iter().any(|p| p.sort != Sort::Runtime) {
                NotSizedEval::InvalidComptimeOnly
            } else {
                NotSizedEval::Known(false)
            }
        }
        TermData::UnsafeFunction(inner)
        | TermData::PureFunction(inner)
        | TermData::AbiFunction { inner, .. } => eval_not_sized(world, inner, depth + 1),
        TermData::Pointer(_) | TermData::TraitObject { .. } => NotSizedEval::Known(false),
        TermData::Optional(inner) => eval_not_sized(world, inner, depth + 1),
        TermData::ErrorResult { result, .. } | TermData::Computation { result, .. } => {
            eval_not_sized(world, result, depth + 1)
        }
        TermData::Tuple(items) => eval_not_sized_aggregate(world, &items, depth + 1),
        TermData::Record(fields) => {
            let tys: SmallVec<[TermId; 4]> = fields.into_iter().map(|(_, t)| t).collect();
            eval_not_sized_aggregate(world, &tys, depth + 1)
        }
        TermData::Nominal { decl, .. } => {
            if world.is_comptime_only_nominal(decl) == Some(true) {
                return NotSizedEval::InvalidComptimeOnly;
            }
            match world.is_sized_nominal(decl) {
                Some(true) => NotSizedEval::Known(false),
                Some(false) => NotSizedEval::Known(true),
                None => NotSizedEval::Unknown,
            }
        }
        TermData::NormalForm {
            head,
            sort: Sort::Type,
            args,
        } => match world.normal_form_role(head) {
            Some(NormalFormRole::Tuple) => {
                if let [list_val] = args.as_slice() {
                    if let TermData::ValNominal { fields, .. } = world.pool().view(*list_val) {
                        return eval_not_sized_aggregate(world, &fields, depth + 1);
                    }
                }
                NotSizedEval::Unknown
            }
            Some(NormalFormRole::List) => NotSizedEval::InvalidComptimeOnly,
            Some(
                NormalFormRole::Array
                | NormalFormRole::MaybeUninitStorage
                | NormalFormRole::ManuallyDropStorage
                | NormalFormRole::SimdVector,
            ) => {
                if let Some(&elem) = args.first() {
                    eval_not_sized(world, elem, depth + 1)
                } else {
                    NotSizedEval::Unknown
                }
            }
            _ => NotSizedEval::Unknown,
        },
        _ => NotSizedEval::Unknown,
    }
}

fn eval_not_sized_aggregate<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    items: &[TermId],
    depth: usize,
) -> NotSizedEval {
    let mut saw_unknown = false;
    for &item in items {
        match eval_not_sized(world, item, depth) {
            NotSizedEval::InvalidComptimeOnly => return NotSizedEval::InvalidComptimeOnly,
            NotSizedEval::Known(true) => return NotSizedEval::Known(true),
            NotSizedEval::Known(false) => {}
            NotSizedEval::Unknown => saw_unknown = true,
        }
    }
    if saw_unknown {
        NotSizedEval::Unknown
    } else {
        NotSizedEval::Known(false)
    }
}

// ── Matches Evaluation Helper ────────────────────────────────────────────────

fn eval_matches<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    stack: &LocalPtcStack,
    egraph: &mut EGraph,
    domain: MatchDomain,
    subj: NodeId,
    pat: &MatchPattern,
    budget: &mut Budget,
    depth: usize,
) -> Result<Option<bool>, QueryOutcome> {
    budget.tick()?;
    if depth >= 32 {
        return Ok(None);
    }
    match pat {
        MatchPattern::Wild => Ok(Some(true)),
        MatchPattern::Exact(target_term) => {
            let target_node = egraph.intern_term(world, stack, *target_term, budget)?;
            if egraph.same_class(subj, target_node) {
                Ok(Some(true))
            } else if egraph.are_provably_distinct(subj, target_node) {
                Ok(Some(false))
            } else {
                Ok(None)
            }
        }
        MatchPattern::Head(expected_decl) => {
            // Direct structural head check on `subj` itself (never propagates across arbitrary non-structural Eq).
            let ENodeKey::Type(tr) = egraph.node(subj).key else {
                return Ok(None);
            };
            let actual = match world.pool().view(tr.core) {
                TermData::Nominal { decl, .. } => Some(decl),
                TermData::NormalForm { head, .. } => Some(head),
                TermData::TraitObject { interface, .. } => Some(interface),
                TermData::Primitive(_)
                | TermData::Optional(_)
                | TermData::Pointer(_)
                | TermData::Tuple(_)
                | TermData::Record(_)
                | TermData::Function { .. } => return Ok(Some(false)),
                _ => None,
            };
            Ok(actual.map(|d| d == *expected_decl))
        }
        MatchPattern::Tuple(sub_pats) => {
            // Check any tuple member in `subj`'s equivalence class.
            let root = egraph.find(subj);
            for member in egraph.class_members(root) {
                let ENodeKey::Type(tr) = egraph.node(member).key else {
                    continue;
                };
                let elems: Option<SmallVec<[TermId; 4]>> =
                    match (domain, world.pool().view(tr.core)) {
                        (MatchDomain::Type, TermData::Tuple(items)) => Some(items),
                        (
                            MatchDomain::Type,
                            TermData::NormalForm {
                                head,
                                sort: Sort::Type,
                                args,
                            },
                        ) if world.is_tuple_head(head) => {
                            if let [list_val] = args.as_slice() {
                                if let TermData::ValNominal { fields, .. } =
                                    world.pool().view(*list_val)
                                {
                                    Some(fields)
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }
                        (MatchDomain::Value, TermData::ValTuple(items)) => Some(items),
                        (
                            MatchDomain::Type,
                            TermData::Primitive(_)
                            | TermData::Pointer(_)
                            | TermData::Optional(_)
                            | TermData::Record(_)
                            | TermData::Nominal { .. }
                            | TermData::Function { .. },
                        ) => return Ok(Some(false)),
                        _ => None,
                    };
                if let Some(items) = elems {
                    if items.len() != sub_pats.len() {
                        return Ok(Some(false));
                    }
                    let mut all_true = true;
                    for (item, sp) in items.iter().zip(sub_pats.iter()) {
                        let item_node = egraph.intern_type_ref(
                            world,
                            stack,
                            TypeRef {
                                core: *item,
                                env: tr.env,
                            },
                            budget,
                        )?;
                        match eval_matches(
                            world,
                            stack,
                            egraph,
                            domain,
                            item_node,
                            sp,
                            budget,
                            depth + 1,
                        )? {
                            Some(false) => return Ok(Some(false)),
                            Some(true) => {}
                            None => all_true = false,
                        }
                    }
                    return Ok(if all_true { Some(true) } else { None });
                }
            }
            Ok(None)
        }
        MatchPattern::Or(alts) => {
            if alts.is_empty() {
                return Ok(Some(false));
            }
            let mut all_false = true;
            for alt in alts {
                match eval_matches(world, stack, egraph, domain, subj, alt, budget, depth + 1)? {
                    Some(true) => return Ok(Some(true)),
                    Some(false) => {}
                    None => all_false = false,
                }
            }
            Ok(if all_false { Some(false) } else { None })
        }
    }
}

#[allow(dead_code)]
fn _prim_check(_p: Primitive) {}
