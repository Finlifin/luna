//! Bridge between HIR proposition/predicate expressions in `fcu_elab` and all 20
//! `fcu_ptc::Atom` theories (`CMP-02-02`).
//!
//! Responsibilities:
//! - Unified `Type.predicates.*` -> `TypeKind` / `Atom` mapping (shared between static/PTC
//!   expression evaluation, `inline if`/`inline when` folding, and `apply_occurrence_refinement`).
//! - Lowering HIR boolean propositions (`==`, `!=`, `<`, `<=`, `>`, `>=`, `% m == r`, `==>`,
//!   `and`, `or`, `not`, `T :- Trait<Args>`, `matches`, and all `Type.predicates.*`) into
//!   `fcu_ptc::Formula` covering all 20 implemented `fcu_ptc::Atom` variants.
//! - Priming referenced nominal headers before `FcuPtcWorld` queries so `HasKind`, `HasField`,
//!   and `NotSized` always observe complete `NominalHeaderData`.

use fcu::{AnalUnit, DeclId, DeclKind, OptTermId, PerThread, Sort, SymId, TermId, TypeRef};
use fcu_ptc::{
    Atom, Budget as PtcBudget, CmpOp, CompatibilityDomain, FcuPtcWorld, Formula, MatchDomain,
    MatchPattern, QueryOutcome, TypeKind,
};
use semantic_pool::{
    BigIntData, ExtraSlice, NominalKind, Primitive, SemanticPool, TermData, TermKey,
};
use smallvec::SmallVec;

use crate::executor::FcuElabExecutor;
use crate::exprs::{
    current_type_scope, eval_type_in_elab, is_closed_concrete_term_rec, split_numeric_suffix,
};
use crate::hir_repr::{
    OwnedArg, OwnedBinOp, OwnedExprId, OwnedExprKind, OwnedFileHir, OwnedLit, OwnedPatId,
    OwnedPathSegment, OwnedPatternKind, OwnedUnOp,
};
use crate::sigs::{
    TypeEvalScope, eval_trait_application_for_subject, eval_type_expr,
    lookup_module_or_prelude_export, resolve_expr_to_decl,
};
use crate::unit_elab::UnitElab;

const MAX_PTC_LOWER_DEPTH: u32 = 16;

/// Canonical compiler-builtin layout query kind recognized for PTC / comptime folding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PtcLayoutQuery {
    SizeOf,
    AlignOf,
    StrideOf,
    BitWidthOf,
}

/// Returns `true` iff `decl` is declared inside the canonical `builtin` package.
pub(crate) fn is_builtin_package_decl(fcu: &fcu::Fcu, decl: DeclId) -> bool {
    let Some(meta) = fcu.decls.meta(decl) else {
        return false;
    };
    let Some(pkg_sym) = fcu.packages.package_name(meta.pkg) else {
        return false;
    };
    fcu.pool.try_sym_str(pkg_sym) == Some("builtin")
}

/// Returns `true` iff `decl` is declared inside the canonical `verification` or `builtin` package.
pub(crate) fn is_verification_or_builtin_package_decl(fcu: &fcu::Fcu, decl: DeclId) -> bool {
    let Some(meta) = fcu.decls.meta(decl) else {
        return false;
    };
    let Some(pkg_sym) = fcu.packages.package_name(meta.pkg) else {
        return false;
    };
    matches!(
        fcu.pool.try_sym_str(pkg_sym),
        Some("verification" | "builtin")
    )
}

/// Strictly resolve a dotted module/package path (`a.b.c`) to its `DeclId` WITHOUT
/// falling back to a bare tail-name lookup in prelude/current module.
fn resolve_module_path_strict(
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    segments: &[&str],
) -> Option<DeclId> {
    if segments.is_empty() {
        return None;
    }
    if segments.len() == 1 {
        let sym = pt.fcu.pool.intern_sym(pt.tid, segments[0]);
        return lookup_module_or_prelude_export(pt, file.module, file.pkg, sym);
    }
    let root_sym = pt.fcu.pool.intern_sym(pt.tid, segments[0]);
    let mut cur_mod = pt
        .fcu
        .packages
        .find_by_name(root_sym)
        .map(|(_, root_mod)| root_mod)
        .or_else(|| {
            let mut cur = Some(file.module);
            while let Some(m) = cur {
                if let Some(child) = pt.fcu.modules.find_child(m, root_sym) {
                    return Some(child);
                }
                cur = pt.fcu.modules.parent(m);
            }
            None
        })?;
    for mid in &segments[1..segments.len() - 1] {
        let mid_sym = pt.fcu.pool.intern_sym(pt.tid, mid);
        cur_mod = pt.fcu.modules.find_child(cur_mod, mid_sym)?;
    }
    let leaf_sym = pt.fcu.pool.intern_sym(pt.tid, segments[segments.len() - 1]);
    pt.fcu.modules.lookup_export(cur_mod, leaf_sym)
}

/// Collect a pure dotted module/package path chain (`a.b.c`, length >= 2).
/// Rejects chains anchored at non-module declarations (e.g. `Checker.size_of` where
/// `Checker` is a user struct/enum/typealias/fn/const).
fn collect_dotted_ident_chain<'a>(
    fcu: &fcu::Fcu,
    file: &'a OwnedFileHir,
    mut expr_id: OwnedExprId,
) -> Option<SmallVec<[&'a str; 4]>> {
    let mut segs: SmallVec<[&'a str; 4]> = SmallVec::new();
    loop {
        match &file.expr(expr_id).kind {
            OwnedExprKind::Projection(base, field) => {
                segs.push(field.as_str());
                expr_id = *base;
            }
            OwnedExprKind::UnresolvedIdent(root) => {
                segs.push(root.as_str());
                break;
            }
            OwnedExprKind::ResolvedDef { def_id, name, .. } => {
                if let Some(decl) = file.resolve_def(def_id.0, def_id.1) {
                    if !fcu
                        .decls
                        .meta(decl)
                        .is_some_and(|m| m.kind == DeclKind::Module)
                    {
                        return None;
                    }
                }
                segs.push(name.as_str());
                break;
            }
            OwnedExprKind::Path { segments, res } => {
                if let Some((p, i)) = res {
                    if let Some(decl) = file.resolve_def(*p, *i) {
                        if !fcu
                            .decls
                            .meta(decl)
                            .is_some_and(|m| m.kind == DeclKind::Module)
                        {
                            return None;
                        }
                    }
                }
                if segments.is_empty() || segments.iter().any(|s| !s.args.is_empty()) {
                    return None;
                }
                for s in segments.iter().rev() {
                    segs.push(s.name.as_str());
                }
                break;
            }
            _ => return None,
        }
    }
    segs.reverse();
    (segs.len() >= 2).then_some(segs)
}

fn decl_evaluates_to_builtin_type(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> bool {
    let Some(meta) = pt.fcu.decls.meta(decl) else {
        return false;
    };
    match meta.kind {
        DeclKind::TypeAlias => {
            if pt.active_unit == AnalUnit::alias_def(decl) {
                return false;
            }
            pt.ensure_alias_def(decl, exec)
                .is_ok_and(|alias| alias.target_ty == TermId::TYPE)
        }
        DeclKind::Const => {
            if pt.active_unit == AnalUnit::const_val(decl) {
                return false;
            }
            pt.ensure_const_val(decl, exec)
                .is_ok_and(|cv| cv.val == TermId::TYPE)
        }
        _ => false,
    }
}

fn path_prefix_is_builtin_type_in_scope(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    scope: &TypeEvalScope,
    prefix: &[OwnedPathSegment],
) -> bool {
    if prefix.is_empty() || prefix.iter().any(|s| !s.args.is_empty()) {
        return false;
    }
    if prefix.len() == 1 {
        let name = prefix[0].name.as_str();
        if let Some(t) = scope.lookup_clause_param(name, None) {
            return t == TermId::TYPE;
        }
        let sym = pt.fcu.pool.intern_sym(pt.tid, name);
        if let Some(decl) = lookup_module_or_prelude_export(pt, file.module, file.pkg, sym) {
            return decl_evaluates_to_builtin_type(exec, pt, decl);
        }
        return name == "Type";
    }
    let seg_strs: SmallVec<[&str; 4]> = prefix.iter().map(|s| s.name.as_str()).collect();
    if let Some(decl) = resolve_module_path_strict(pt, file, &seg_strs) {
        return decl_evaluates_to_builtin_type(exec, pt, decl);
    }
    if seg_strs.as_slice() == ["builtin", "Type"] {
        let builtin_sym = pt.fcu.pool.intern_sym(pt.tid, "builtin");
        return pt.fcu.packages.find_by_name(builtin_sym).is_none();
    }
    false
}

fn path_prefix_is_builtin_type_in_elab(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    prefix: &[OwnedPathSegment],
) -> bool {
    if prefix.is_empty() || prefix.iter().any(|s| !s.args.is_empty()) {
        return false;
    }
    if prefix.len() == 1 {
        let sym = elab.intern_sym(&prefix[0].name);
        if let Some(loc) = elab.locals.lookup_name(sym) {
            return elab.locals.extra(loc).and_then(|ex| ex.comptime_const_val)
                == Some(TermId::TYPE);
        }
    }
    let scope = current_type_scope(elab);
    path_prefix_is_builtin_type_in_scope(exec, elab.pt, file, &scope, prefix)
}

fn expr_is_builtin_type_in_scope(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    scope: &TypeEvalScope,
    expr_id: OwnedExprId,
) -> bool {
    if expr_id.is_none() {
        return false;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::TyType => true,
        OwnedExprKind::Builtin(b) => b == "Type",
        OwnedExprKind::ResolvedDef { def_id, .. } => file
            .resolve_def(def_id.0, def_id.1)
            .is_some_and(|d| decl_evaluates_to_builtin_type(exec, pt, d)),
        OwnedExprKind::ResolvedClauseParam(name, did) => {
            scope.lookup_clause_param(name, Some(*did)) == Some(TermId::TYPE)
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            if let Some(t) = scope.lookup_clause_param(name, None) {
                return t == TermId::TYPE;
            }
            let sym = pt.fcu.pool.intern_sym(pt.tid, name);
            if let Some(decl) = lookup_module_or_prelude_export(pt, file.module, file.pkg, sym) {
                return decl_evaluates_to_builtin_type(exec, pt, decl);
            }
            name == "Type"
        }
        OwnedExprKind::Path { segments, res } => {
            if let Some((p, i)) = res {
                return file
                    .resolve_def(*p, *i)
                    .is_some_and(|d| decl_evaluates_to_builtin_type(exec, pt, d));
            }
            path_prefix_is_builtin_type_in_scope(exec, pt, file, scope, segments)
        }
        OwnedExprKind::Projection(..) => {
            let Some(segs) = collect_dotted_ident_chain(pt.fcu, file, expr_id) else {
                return false;
            };
            if let Some(decl) = resolve_module_path_strict(pt, file, &segs) {
                return decl_evaluates_to_builtin_type(exec, pt, decl);
            }
            if segs.as_slice() == ["builtin", "Type"] {
                let builtin_sym = pt.fcu.pool.intern_sym(pt.tid, "builtin");
                return pt.fcu.packages.find_by_name(builtin_sym).is_none();
            }
            false
        }
        _ => false,
    }
}

fn expr_is_builtin_type_in_elab(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> bool {
    if expr_id.is_none() {
        return false;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            let sym = elab.intern_sym(name);
            let Some(loc) = elab
                .locals
                .lookup_hir(*hid)
                .filter(|&l| {
                    elab.locals
                        .get(l)
                        .and_then(|s| s.name.get())
                        .is_none_or(|n| n == sym)
                })
                .or_else(|| elab.locals.lookup_name(sym))
            else {
                return false;
            };
            elab.locals.extra(loc).and_then(|ex| ex.comptime_const_val) == Some(TermId::TYPE)
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            let sym = elab.intern_sym(name);
            if let Some(loc) = elab.locals.lookup_name(sym) {
                return elab.locals.extra(loc).and_then(|ex| ex.comptime_const_val)
                    == Some(TermId::TYPE);
            }
            let scope = current_type_scope(elab);
            expr_is_builtin_type_in_scope(exec, elab.pt, file, &scope, expr_id)
        }
        _ => {
            let scope = current_type_scope(elab);
            expr_is_builtin_type_in_scope(exec, elab.pt, file, &scope, expr_id)
        }
    }
}

/// If `callee` refers to a canonical `Type.predicates.<pred>` compiler predicate
/// (with the base receiver resolving to `TermId::TYPE`), returns `Some(pred_name)`.
///
/// User-defined types/modules/methods such as `Checker.is_struct`, `Foo.eq`,
/// `MyMod.predicates.is_int`, or a shadowed `struct Type {}` return `None`.
pub(crate) fn resolve_type_predicate_callee<'a>(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &'a OwnedFileHir,
    callee: OwnedExprId,
) -> Option<&'a str> {
    if callee.is_none() {
        return None;
    }
    match &file.expr(callee).kind {
        OwnedExprKind::Projection(pred_recv, pred_name) => match &file.expr(*pred_recv).kind {
            OwnedExprKind::Projection(type_base, ns)
                if ns == "predicates"
                    && expr_is_builtin_type_in_elab(exec, elab, file, *type_base) =>
            {
                Some(pred_name.as_str())
            }
            OwnedExprKind::Path { segments, res }
                if res.is_none()
                    && segments.len() >= 2
                    && segments
                        .last()
                        .is_some_and(|s| s.name == "predicates" && s.args.is_empty())
                    && path_prefix_is_builtin_type_in_elab(
                        exec,
                        elab,
                        file,
                        &segments[..segments.len() - 1],
                    ) =>
            {
                Some(pred_name.as_str())
            }
            _ => None,
        },
        OwnedExprKind::Path { segments, res }
            if res.is_none()
                && segments.len() >= 3
                && segments[segments.len() - 2].name == "predicates"
                && segments[segments.len() - 2].args.is_empty()
                && segments[segments.len() - 1].args.is_empty()
                && path_prefix_is_builtin_type_in_elab(
                    exec,
                    elab,
                    file,
                    &segments[..segments.len() - 2],
                ) =>
        {
            Some(segments[segments.len() - 1].name.as_str())
        }
        _ => None,
    }
}

/// Signature-elaboration counterpart to [`resolve_type_predicate_callee`] using
/// `PerThread` + `TypeEvalScope` (without a `UnitElab`).
pub(crate) fn resolve_type_predicate_callee_in_scope<'a>(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &'a OwnedFileHir,
    scope: &TypeEvalScope,
    callee: OwnedExprId,
) -> Option<&'a str> {
    if callee.is_none() {
        return None;
    }
    match &file.expr(callee).kind {
        OwnedExprKind::Projection(pred_recv, pred_name) => match &file.expr(*pred_recv).kind {
            OwnedExprKind::Projection(type_base, ns)
                if ns == "predicates"
                    && expr_is_builtin_type_in_scope(exec, pt, file, scope, *type_base) =>
            {
                Some(pred_name.as_str())
            }
            OwnedExprKind::Path { segments, res }
                if res.is_none()
                    && segments.len() >= 2
                    && segments
                        .last()
                        .is_some_and(|s| s.name == "predicates" && s.args.is_empty())
                    && path_prefix_is_builtin_type_in_scope(
                        exec,
                        pt,
                        file,
                        scope,
                        &segments[..segments.len() - 1],
                    ) =>
            {
                Some(pred_name.as_str())
            }
            _ => None,
        },
        OwnedExprKind::Path { segments, res }
            if res.is_none()
                && segments.len() >= 3
                && segments[segments.len() - 2].name == "predicates"
                && segments[segments.len() - 2].args.is_empty()
                && segments[segments.len() - 1].args.is_empty()
                && path_prefix_is_builtin_type_in_scope(
                    exec,
                    pt,
                    file,
                    scope,
                    &segments[..segments.len() - 2],
                ) =>
        {
            Some(segments[segments.len() - 1].name.as_str())
        }
        _ => None,
    }
}

fn layout_query_from_type_method(name: &str) -> Option<PtcLayoutQuery> {
    match name {
        "size_of" => Some(PtcLayoutQuery::SizeOf),
        "align_of" => Some(PtcLayoutQuery::AlignOf),
        "stride_of" => Some(PtcLayoutQuery::StrideOf),
        "bit_width_of" => Some(PtcLayoutQuery::BitWidthOf),
        _ => None,
    }
}

fn layout_query_from_builtin_decl(fcu: &fcu::Fcu, decl: DeclId) -> Option<PtcLayoutQuery> {
    if !is_builtin_package_decl(fcu, decl) {
        return None;
    }
    match fcu.cold_meta.decl_path(decl)?.as_str() {
        "builtin.mem.raw.size_of" | "builtin.mem.size_of" => Some(PtcLayoutQuery::SizeOf),
        "builtin.mem.raw.align_of" | "builtin.mem.align_of" => Some(PtcLayoutQuery::AlignOf),
        "builtin.mem.raw.stride_of" | "builtin.mem.stride_of" => Some(PtcLayoutQuery::StrideOf),
        _ => None,
    }
}

/// If `callee` refers to a canonical builtin layout query (`Type.{size_of,align_of,
/// stride_of,bit_width_of}` or `builtin.mem.raw.{size_of,align_of,stride_of}`),
/// returns its [`PtcLayoutQuery`].
///
/// User-defined functions/methods such as `my_size_of`, `fn size_of`, `Foo.size_of`,
/// or `my_mod.align_of` always return `None`.
pub(crate) fn resolve_layout_query_callee(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    callee: OwnedExprId,
) -> Option<PtcLayoutQuery> {
    if callee.is_none() {
        return None;
    }
    match &file.expr(callee).kind {
        OwnedExprKind::Projection(base, name) => {
            if let Some(q) = layout_query_from_type_method(name)
                && expr_is_builtin_type_in_elab(exec, elab, file, *base)
            {
                return Some(q);
            }
            let segs = collect_dotted_ident_chain(elab.pt.fcu, file, callee)?;
            let decl = resolve_module_path_strict(elab.pt, file, &segs)?;
            layout_query_from_builtin_decl(elab.pt.fcu, decl)
        }
        OwnedExprKind::ResolvedDef { def_id, .. } => {
            let decl = file.resolve_def(def_id.0, def_id.1)?;
            layout_query_from_builtin_decl(elab.pt.fcu, decl)
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            let sym = elab.intern_sym(name);
            if elab.locals.lookup_name(sym).is_some()
                || elab.clause_scope.iter().any(|c| c.0 == sym)
            {
                return None;
            }
            let decl = lookup_module_or_prelude_export(elab.pt, file.module, file.pkg, sym)?;
            layout_query_from_builtin_decl(elab.pt.fcu, decl)
        }
        OwnedExprKind::Path { segments, res } => {
            if let Some((p, i)) = res {
                let decl = file.resolve_def(*p, *i)?;
                return layout_query_from_builtin_decl(elab.pt.fcu, decl);
            }
            if segments.is_empty() || segments.iter().any(|s| !s.args.is_empty()) {
                return None;
            }
            if segments.len() == 1 {
                let sym = elab.intern_sym(&segments[0].name);
                if elab.locals.lookup_name(sym).is_some()
                    || elab.clause_scope.iter().any(|c| c.0 == sym)
                {
                    return None;
                }
                let decl = lookup_module_or_prelude_export(elab.pt, file.module, file.pkg, sym)?;
                return layout_query_from_builtin_decl(elab.pt.fcu, decl);
            }
            if let Some(q) = layout_query_from_type_method(&segments[segments.len() - 1].name)
                && path_prefix_is_builtin_type_in_elab(
                    exec,
                    elab,
                    file,
                    &segments[..segments.len() - 1],
                )
            {
                return Some(q);
            }
            let seg_strs: SmallVec<[&str; 4]> = segments.iter().map(|s| s.name.as_str()).collect();
            let decl = resolve_module_path_strict(elab.pt, file, &seg_strs)?;
            layout_query_from_builtin_decl(elab.pt.fcu, decl)
        }
        _ => None,
    }
}

pub(crate) fn predicate_name_to_type_kind(name: &str) -> Option<TypeKind> {
    use body_ir::TypeKindQuery as Query;
    Some(match fcu::decl_table::type_kind_query(name)? {
        Query::Boolean => TypeKind::Boolean,
        Query::Char => TypeKind::Char,
        Query::Symbol => TypeKind::Symbol,
        Query::Integer => TypeKind::Integer,
        Query::SignedInteger => TypeKind::SignedInteger,
        Query::UnsignedInteger => TypeKind::UnsignedInteger,
        Query::FloatingPoint => TypeKind::FloatingPoint,
        Query::Record => TypeKind::Record,
        Query::Module => TypeKind::Module,
        Query::Tuple => TypeKind::Tuple,
        Query::Pointer => TypeKind::Pointer,
        Query::Function => TypeKind::Function,
        Query::Union => TypeKind::Union,
        Query::NominalStruct => TypeKind::Nominal(NominalKind::Struct),
        Query::NominalEnum => TypeKind::Nominal(NominalKind::Enum),
        Query::NominalNewtype => TypeKind::Nominal(NominalKind::Newtype),
    })
}

fn extract_arg_expr(arg: &OwnedArg) -> OwnedExprId {
    match arg {
        OwnedArg::Positional(e)
        | OwnedArg::Named(_, e)
        | OwnedArg::Property(_, e)
        | OwnedArg::Implicit(e)
        | OwnedArg::Expand(e)
        | OwnedArg::PostLambda(e) => *e,
    }
}

fn parse_int_literal_i128(raw: &str) -> Option<i128> {
    let (digits, _) = split_numeric_suffix(raw);
    let clean = digits.replace('_', "");
    if let Some(h) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        i128::from_str_radix(h, 16).ok()
    } else if let Some(b) = clean
        .strip_prefix("0b")
        .or_else(|| clean.strip_prefix("0B"))
    {
        i128::from_str_radix(b, 2).ok()
    } else if let Some(o) = clean
        .strip_prefix("0o")
        .or_else(|| clean.strip_prefix("0O"))
    {
        i128::from_str_radix(o, 8).ok()
    } else {
        clean.parse::<i128>().ok()
    }
}

fn intern_i128(elab: &UnitElab<'_, '_, '_>, value: i128) -> TermId {
    if let Ok(v32) = i32::try_from(value) {
        elab.pool()
            .intern_term(elab.tid(), &TermKey::ValIntI32(v32))
    } else {
        let big = BigIntData::from_i128(value);
        elab.pool().intern_term(
            elab.tid(),
            &TermKey::ValIntBig {
                negative: big.negative,
                limbs: &big.limbs,
            },
        )
    }
}

fn extract_const_i128(pool: &SemanticPool, term: TermId) -> Option<i128> {
    match pool.view(term) {
        TermData::ValInt(big) => fcu_ptc::bigint_to_i128(&big),
        _ => None,
    }
}

/// Evaluate a comptime integer / value / layout expression into a `TermId` for PTC atoms
/// (`IntCmp`, `IntCongruent`, `BvUnsignedLe`, `BvSignedLe`, `Matches`).
pub(crate) fn eval_ptc_value_term(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    depth: u32,
) -> Option<TermId> {
    if expr_id.is_none() || depth > MAX_PTC_LOWER_DEPTH {
        return None;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::Lit(OwnedLit::Integer(raw)) => {
            let v = parse_int_literal_i128(raw)?;
            Some(intern_i128(elab, v))
        }
        OwnedExprKind::Lit(OwnedLit::Bool(b)) => {
            Some(elab.pool().intern_term(elab.tid(), &TermKey::ValBool(*b)))
        }
        OwnedExprKind::Lit(OwnedLit::Symbol(s)) => {
            let sym = elab.intern_sym(s);
            Some(
                elab.pool()
                    .intern_term(elab.tid(), &TermKey::ValSymbol(sym)),
            )
        }
        OwnedExprKind::Unary(OwnedUnOp::Neg, inner) => {
            let inner_t = eval_ptc_value_term(exec, elab, file, *inner, depth + 1)?;
            let v = extract_const_i128(elab.pool(), inner_t)?;
            v.checked_neg().map(|nv| intern_i128(elab, nv))
        }
        OwnedExprKind::ResolvedClauseParam(name, did) => {
            let sym = elab.intern_sym(name);
            let term = elab
                .clause_scope
                .iter()
                .rev()
                .find(|c| c.1 == Some(*did) || c.0 == sym)
                .map(|c| c.2)?;
            (term != TermId::ANY_TYPE).then_some(term)
        }
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            let sym = elab.intern_sym(name);
            if let Some(loc) = elab
                .locals
                .lookup_hir(*hid)
                .or_else(|| elab.locals.lookup_name(sym))
            {
                if let Some(ct) = elab.locals.extra(loc).and_then(|ex| ex.comptime_const_val) {
                    if ct != TermId::ANY_TYPE {
                        return Some(ct);
                    }
                }
            }
            if let Some(term) = elab
                .clause_scope
                .iter()
                .rev()
                .find(|c| c.0 == sym)
                .map(|c| c.2)
            {
                if term != TermId::ANY_TYPE {
                    return Some(term);
                }
            }
            None
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            let sym = elab.intern_sym(name);
            if let Some(term) = elab
                .clause_scope
                .iter()
                .rev()
                .find(|c| c.0 == sym)
                .map(|c| c.2)
            {
                if term != TermId::ANY_TYPE {
                    return Some(term);
                }
            }
            if let Some(loc) = elab.locals.lookup_name(sym) {
                if let Some(ct) = elab.locals.extra(loc).and_then(|ex| ex.comptime_const_val) {
                    if ct != TermId::ANY_TYPE {
                        return Some(ct);
                    }
                }
            }
            let decl = resolve_expr_to_decl(elab.pt, file, expr_id)?;
            let cv = elab.pt.ensure_const_val(decl, exec).ok()?;
            (cv.val != TermId::ANY_TYPE).then_some(cv.val)
        }
        OwnedExprKind::ResolvedDef { def_id, .. } => {
            let decl = file.resolve_def(def_id.0, def_id.1)?;
            let cv = elab.pt.ensure_const_val(decl, exec).ok()?;
            (cv.val != TermId::ANY_TYPE).then_some(cv.val)
        }
        OwnedExprKind::Application(callee, args)
        | OwnedExprKind::ExtendedApplication(callee, args) => {
            if args.len() != 1 {
                return None;
            }
            let query = resolve_layout_query_callee(exec, elab, file, *callee)?;
            let arg0 = args.first().map(extract_arg_expr)?;
            let scope = current_type_scope(elab);
            let ty = eval_type_in_elab(exec, elab, file, arg0, &scope)?;
            if query == PtcLayoutQuery::BitWidthOf {
                if let TermData::Primitive(Primitive::BitVec(w)) = elab.pool().view(ty) {
                    return Some(intern_i128(elab, i128::from(w)));
                }
            }
            if !is_closed_concrete_term_rec(elab.pool(), ty, 0, true)
                && !matches!(
                    elab.pool().view(ty),
                    TermData::Pointer(_) | TermData::Tuple(_)
                )
            {
                return None;
            }
            let mut world = crate::nominals::FcuLayoutWorld { pt: elab.pt, exec };
            let mut fuel = 128usize;
            let layout = semantic_pool::compute_layout(&mut world, ty, &mut fuel).ok()?;
            let val: i128 = match query {
                PtcLayoutQuery::SizeOf => i128::from(layout.size),
                PtcLayoutQuery::AlignOf => i128::from(layout.align),
                PtcLayoutQuery::StrideOf => i128::from(
                    semantic_pool::TypeLayoutQuery::StrideOf
                        .select(layout)
                        .ok()?,
                ),
                PtcLayoutQuery::BitWidthOf => i128::from(layout.size).checked_mul(8)?,
            };
            Some(intern_i128(elab, val))
        }
        _ => None,
    }
}

/// Extract `(a_ty, b_ty)` when an expression is `Type.bit_width_of(A)` compared with
/// `Type.bit_width_of(B)`.
fn extract_bit_width_of_arg(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> Option<TermId> {
    let OwnedExprKind::Application(callee, args) = &file.expr(expr_id).kind else {
        return None;
    };
    if args.len() != 1
        || resolve_layout_query_callee(exec, elab, file, *callee)
            != Some(PtcLayoutQuery::BitWidthOf)
    {
        return None;
    }
    let arg0 = args.first().map(extract_arg_expr)?;
    let scope = current_type_scope(elab);
    let ty = eval_type_in_elab(exec, elab, file, arg0, &scope)?;
    (ty != TermId::ANY_TYPE).then_some(ty)
}

/// Detect bit-vector width if an operand expression has known `BitVec<W>` type.
fn expr_bitvec_width(
    elab: &UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> Option<u32> {
    let check_ty = |t: TermId| -> Option<u32> {
        match elab.pool().view(t) {
            TermData::Primitive(Primitive::BitVec(w)) if w > 0 => Some(w),
            TermData::ValBitVec(bv) if bv.width > 0 => Some(bv.width),
            _ => None,
        }
    };
    match &file.expr(expr_id).kind {
        OwnedExprKind::ResolvedClauseParam(name, did) => {
            let sym = elab.intern_sym(name);
            let dom = elab
                .clause_scope
                .iter()
                .rev()
                .find(|c| c.1 == Some(*did) || c.0 == sym)
                .map(|c| c.3)?;
            check_ty(dom)
        }
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            let sym = elab.intern_sym(name);
            let loc = elab
                .locals
                .lookup_hir(*hid)
                .or_else(|| elab.locals.lookup_name(sym))?;
            check_ty(elab.current_local_ty(loc).core)
        }
        _ => None,
    }
}

/// Extract `(term, modulus)` if `expr_id` is `(x % m)` with a positive integer constant `m`.
fn extract_rem_const_modulus(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    depth: u32,
) -> Option<(TermId, i128)> {
    let OwnedExprKind::Binary(OwnedBinOp::Rem(p), lhs, rhs) = &file.expr(expr_id).kind else {
        return None;
    };
    if !p.is_empty() {
        return None;
    }
    let lhs_t = eval_ptc_value_term(exec, elab, file, *lhs, depth + 1)?;
    let rhs_t = eval_ptc_value_term(exec, elab, file, *rhs, depth + 1)?;
    let modulus = extract_const_i128(elab.pool(), rhs_t)?;
    (modulus > 0).then_some((lhs_t, modulus))
}

fn lower_match_pattern(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    domain: MatchDomain,
    depth: u32,
) -> Option<MatchPattern> {
    if pat_id.is_none() || depth > MAX_PTC_LOWER_DEPTH {
        return None;
    }
    match &file.pat(pat_id).kind {
        OwnedPatternKind::Wild => Some(MatchPattern::Wild),
        OwnedPatternKind::Or(alts) => {
            let mut out = Vec::with_capacity(alts.len());
            for &a in alts {
                out.push(lower_match_pattern(exec, elab, file, a, domain, depth + 1)?);
            }
            Some(MatchPattern::Or(out))
        }
        OwnedPatternKind::Tuple(elems) => {
            let mut out = Vec::with_capacity(elems.len());
            for &e in elems {
                out.push(lower_match_pattern(exec, elab, file, e, domain, depth + 1)?);
            }
            Some(MatchPattern::Tuple(out))
        }
        OwnedPatternKind::Const(e) | OwnedPatternKind::Comptime(e) => {
            if domain == MatchDomain::Type {
                let scope = current_type_scope(elab);
                if let Some(t) = eval_type_in_elab(exec, elab, file, *e, &scope) {
                    if t != TermId::ANY_TYPE && elab.pool().sort(t) == Sort::Type {
                        return Some(MatchPattern::Exact(t));
                    }
                }
            }
            let v = eval_ptc_value_term(exec, elab, file, *e, depth + 1)?;
            Some(MatchPattern::Exact(v))
        }
        OwnedPatternKind::NormalForm { head, .. } => {
            let decl = resolve_expr_to_decl(elab.pt, file, *head)?;
            Some(MatchPattern::Head(decl))
        }
        OwnedPatternKind::Struct { head, fields, .. } if fields.is_empty() => {
            match &file.pat(*head).kind {
                OwnedPatternKind::Const(e) | OwnedPatternKind::Comptime(e) => {
                    let decl = resolve_expr_to_decl(elab.pt, file, *e)?;
                    Some(MatchPattern::Head(decl))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn eval_symbol_arg(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    arg_expr: OwnedExprId,
) -> Option<SymId> {
    if let OwnedExprKind::Lit(OwnedLit::Symbol(s)) = &file.expr(arg_expr).kind {
        return Some(elab.intern_sym(s));
    }
    let scope = current_type_scope(elab);
    let t = eval_type_expr(exec, elab.pt, file, arg_expr, &scope).ok()?;
    match elab.pool().view(t) {
        TermData::ValSymbol(s) => Some(s),
        _ => None,
    }
}

/// Lower a `Type.predicates.<method_name>(args...)` call into a `fcu_ptc::Formula`
/// covering all 20 `fcu_ptc::Atom` variants.
pub(crate) fn lower_type_predicate_call_to_ptc(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pred: &str,
    args: &[OwnedArg],
    depth: u32,
) -> Option<Formula> {
    if depth > MAX_PTC_LOWER_DEPTH {
        return None;
    }
    let arg_expr = |idx: usize| args.get(idx).map(extract_arg_expr);
    let scope = current_type_scope(elab);
    let eval_ty = |elab: &mut UnitElab<'_, '_, '_>, idx: usize| -> Option<TermId> {
        let ae = arg_expr(idx)?;
        let t = eval_type_in_elab(exec, elab, file, ae, &scope)?;
        (t != TermId::ANY_TYPE && elab.pool().sort(t) == Sort::Type).then_some(t)
    };

    if let Some(tk) = predicate_name_to_type_kind(pred) {
        let subj = eval_ty(elab, 0)?;
        return Some(Formula::has_kind(subj, tk));
    }

    match pred {
        "eq" | "type_eq" => {
            let l = eval_ty(elab, 0)?;
            let r = eval_ty(elab, 1)?;
            Some(Formula::term_eq(l, r))
        }
        "neq" | "type_neq" => {
            let l = eval_ty(elab, 0)?;
            let r = eval_ty(elab, 1)?;
            Some(Formula::term_neq(l, r))
        }
        "is_subtype" | "subtype" => {
            let sub = eval_ty(elab, 0)?;
            let sup = eval_ty(elab, 1)?;
            Some(Formula::term_subtype(sub, sup))
        }
        "is_compatible" | "compatible" => {
            let l = eval_ty(elab, 0)?;
            let r = eval_ty(elab, 1)?;
            Some(Formula::compatible(
                CompatibilityDomain::Type,
                TypeRef::from_closed(l),
                TypeRef::from_closed(r),
            ))
        }
        "is_not_sized" => {
            let subj = eval_ty(elab, 0)?;
            Some(Formula::not_sized(subj))
        }
        "has_field" => {
            let subj = eval_ty(elab, 0)?;
            let sym = eval_symbol_arg(exec, elab, file, arg_expr(1)?)?;
            let field_ty = if args.len() >= 3 {
                eval_ty(elab, 2).map_or(OptTermId::NONE, OptTermId::some)
            } else {
                OptTermId::NONE
            };
            Some(Formula::has_field(subj, sym, field_ty))
        }
        "bitvec_width_eq" => {
            let l = eval_ty(elab, 0)?;
            let r = eval_ty(elab, 1)?;
            Some(Formula::bv_width_eq(l, r))
        }
        "bv_ule" => {
            let l = eval_ptc_value_term(exec, elab, file, arg_expr(0)?, depth + 1)?;
            let r = eval_ptc_value_term(exec, elab, file, arg_expr(1)?, depth + 1)?;
            let w_term = eval_ptc_value_term(exec, elab, file, arg_expr(2)?, depth + 1)?;
            let w = u32::try_from(extract_const_i128(elab.pool(), w_term)?).ok()?;
            (w > 0).then(|| Formula::bv_unsigned_le(l, r, w))
        }
        "bv_sle" => {
            let l = eval_ptc_value_term(exec, elab, file, arg_expr(0)?, depth + 1)?;
            let r = eval_ptc_value_term(exec, elab, file, arg_expr(1)?, depth + 1)?;
            let w_term = eval_ptc_value_term(exec, elab, file, arg_expr(2)?, depth + 1)?;
            let w = u32::try_from(extract_const_i128(elab.pool(), w_term)?).ok()?;
            (w > 0).then(|| Formula::bv_signed_le(l, r, w))
        }
        "error_row_subset" => {
            let l = eval_ty(elab, 0)?;
            let r = eval_ty(elab, 1)?;
            Some(Formula::error_row_subset(l, r))
        }
        "error_row_disjoint" => {
            let l = eval_ty(elab, 0)?;
            let r = eval_ty(elab, 1)?;
            Some(Formula::error_row_disjoint(l, r))
        }
        "error_row_contains" => {
            let row = eval_ty(elab, 0)?;
            let label = eval_ty(elab, 1)?;
            Some(Formula::error_row_contains(row, label))
        }
        "effect_row_subset" => {
            let l = eval_ty(elab, 0)?;
            let r = eval_ty(elab, 1)?;
            Some(Formula::effect_row_subset(l, r))
        }
        "effect_row_disjoint" => {
            let l = eval_ty(elab, 0)?;
            let r = eval_ty(elab, 1)?;
            Some(Formula::effect_row_disjoint(l, r))
        }
        "effect_row_contains" => {
            let row = eval_ty(elab, 0)?;
            let op_expr = arg_expr(1)?;
            let op_decl = resolve_expr_to_decl(elab.pt, file, op_expr)?;
            let mut op_args: SmallVec<[u32; 4]> = SmallVec::new();
            for idx in 2..args.len() {
                if let Some(a) = eval_ty(elab, idx) {
                    op_args.push(a.0);
                }
            }
            let args_slice = if op_args.is_empty() {
                ExtraSlice::EMPTY
            } else {
                elab.pool().alloc_extra(elab.tid(), &op_args)
            };
            Some(Formula::effect_row_contains(row, op_decl, args_slice))
        }
        _ => None,
    }
}

/// Lower a general HIR boolean / proposition expression into a `fcu_ptc::Formula`.
pub(crate) fn lower_hir_expr_to_ptc_formula(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    depth: u32,
) -> Option<Formula> {
    if expr_id.is_none() || depth > MAX_PTC_LOWER_DEPTH {
        return None;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::Lit(OwnedLit::Bool(b)) => {
            Some(if *b { Formula::True } else { Formula::False })
        }
        OwnedExprKind::Unary(OwnedUnOp::Not, inner) => {
            let f = lower_hir_expr_to_ptc_formula(exec, elab, file, *inner, depth + 1)?;
            Some(Formula::negate(f))
        }
        OwnedExprKind::Binary(OwnedBinOp::And, l, r) => {
            let lf = lower_hir_expr_to_ptc_formula(exec, elab, file, *l, depth + 1)?;
            let rf = lower_hir_expr_to_ptc_formula(exec, elab, file, *r, depth + 1)?;
            Some(Formula::and([lf, rf]))
        }
        OwnedExprKind::Binary(OwnedBinOp::Or, l, r) => {
            let lf = lower_hir_expr_to_ptc_formula(exec, elab, file, *l, depth + 1)?;
            let rf = lower_hir_expr_to_ptc_formula(exec, elab, file, *r, depth + 1)?;
            Some(Formula::or([lf, rf]))
        }
        OwnedExprKind::Binary(OwnedBinOp::Implies, l, r) => {
            let lf = lower_hir_expr_to_ptc_formula(exec, elab, file, *l, depth + 1)?;
            let rf = lower_hir_expr_to_ptc_formula(exec, elab, file, *r, depth + 1)?;
            Some(Formula::implies(lf, rf))
        }
        OwnedExprKind::TraitBound(subj_expr, trait_expr) => {
            let scope = current_type_scope(elab);
            let subj_ty = eval_type_in_elab(exec, elab, file, *subj_expr, &scope)?;
            if subj_ty == TermId::ANY_TYPE || elab.pool().sort(subj_ty) != Sort::Type {
                return None;
            }
            let (trait_decl, trait_args) = eval_trait_application_for_subject(
                exec,
                elab.pt,
                file,
                *trait_expr,
                &scope,
                Some(subj_ty),
            )
            .ok()
            .flatten()?;
            let args_slice = if trait_args.is_empty() {
                ExtraSlice::EMPTY
            } else {
                let raw: SmallVec<[u32; 4]> = trait_args.iter().map(|t| t.0).collect();
                elab.pool().alloc_extra(elab.tid(), &raw)
            };
            Some(Formula::has_trait(subj_ty, trait_decl, args_slice))
        }
        OwnedExprKind::Binary(OwnedBinOp::Eq | OwnedBinOp::Ne, l, r) => {
            let is_eq = matches!(
                file.expr(expr_id).kind,
                OwnedExprKind::Binary(OwnedBinOp::Eq, _, _)
            );
            // 1. Modular congruence `(x % m) == rem` / `rem == (x % m)` -> `Atom::IntCongruent`.
            if let Some((x_term, modulus)) = extract_rem_const_modulus(exec, elab, file, *l, depth)
                && let Some(rem_term) = eval_ptc_value_term(exec, elab, file, *r, depth + 1)
                && let Some(rem) = extract_const_i128(elab.pool(), rem_term)
            {
                let f = Formula::int_congruent(x_term, rem, modulus);
                return Some(if is_eq { f } else { Formula::negate(f) });
            }
            if let Some((x_term, modulus)) = extract_rem_const_modulus(exec, elab, file, *r, depth)
                && let Some(rem_term) = eval_ptc_value_term(exec, elab, file, *l, depth + 1)
                && let Some(rem) = extract_const_i128(elab.pool(), rem_term)
            {
                let f = Formula::int_congruent(x_term, rem, modulus);
                return Some(if is_eq { f } else { Formula::negate(f) });
            }
            // 2. BitVec width equality `Type.bit_width_of(A) == Type.bit_width_of(B)` -> `Atom::BitVecWidthEq`.
            if let (Some(la), Some(ra)) = (
                extract_bit_width_of_arg(exec, elab, file, *l),
                extract_bit_width_of_arg(exec, elab, file, *r),
            ) {
                let f = Formula::bv_width_eq(la, ra);
                return Some(if is_eq { f } else { Formula::negate(f) });
            }
            // 3. Type equality `T == U` / `T != U` -> `Atom::TypeEq` / `Atom::TypeNeq`.
            let scope = current_type_scope(elab);
            if let (Some(lt), Some(rt)) = (
                eval_type_in_elab(exec, elab, file, *l, &scope),
                eval_type_in_elab(exec, elab, file, *r, &scope),
            ) {
                if lt != TermId::ANY_TYPE
                    && rt != TermId::ANY_TYPE
                    && elab.pool().sort(lt) == Sort::Type
                    && elab.pool().sort(rt) == Sort::Type
                {
                    return Some(if is_eq {
                        Formula::term_eq(lt, rt)
                    } else {
                        Formula::term_neq(lt, rt)
                    });
                }
            }
            // 4. Integer/comptime value equality -> `Atom::IntCmp(Eq/Ne, lt, rt)`.
            let lt = eval_ptc_value_term(exec, elab, file, *l, depth + 1)?;
            let rt = eval_ptc_value_term(exec, elab, file, *r, depth + 1)?;
            Some(Formula::int_cmp(
                if is_eq { CmpOp::Eq } else { CmpOp::Ne },
                lt,
                rt,
            ))
        }
        OwnedExprKind::Binary(op, l, r)
            if matches!(op, OwnedBinOp::Le | OwnedBinOp::Ge)
                || matches!(op, OwnedBinOp::Lt(p) | OwnedBinOp::Gt(p) if p.is_empty()) =>
        {
            let lt = eval_ptc_value_term(exec, elab, file, *l, depth + 1)?;
            let rt = eval_ptc_value_term(exec, elab, file, *r, depth + 1)?;
            if let Some(width) =
                expr_bitvec_width(elab, file, *l).or_else(|| expr_bitvec_width(elab, file, *r))
            {
                return Some(match op {
                    OwnedBinOp::Le => Formula::bv_unsigned_le(lt, rt, width),
                    OwnedBinOp::Ge => Formula::bv_unsigned_le(rt, lt, width),
                    OwnedBinOp::Lt(_) => Formula::and([
                        Formula::bv_unsigned_le(lt, rt, width),
                        Formula::negate(Formula::bv_unsigned_le(rt, lt, width)),
                    ]),
                    OwnedBinOp::Gt(_) => Formula::and([
                        Formula::bv_unsigned_le(rt, lt, width),
                        Formula::negate(Formula::bv_unsigned_le(lt, rt, width)),
                    ]),
                    _ => return None,
                });
            }
            let cmp = match op {
                OwnedBinOp::Lt(_) => CmpOp::Lt,
                OwnedBinOp::Le => CmpOp::Le,
                OwnedBinOp::Gt(_) => CmpOp::Gt,
                OwnedBinOp::Ge => CmpOp::Ge,
                _ => return None,
            };
            Some(Formula::int_cmp(cmp, lt, rt))
        }
        OwnedExprKind::Match(scrut, arms) if arms.len() == 2 => {
            // Desugared `scrut matches pat` -> `match scrut { pat => true, _ => false }`.
            let arm0 = &arms[0];
            let arm1 = &arms[1];
            let is_bool_matches = arm0.guard.is_none()
                && arm1.guard.is_none()
                && matches!(
                    file.expr(arm0.body).kind,
                    OwnedExprKind::Lit(OwnedLit::Bool(true))
                )
                && matches!(
                    file.expr(arm1.body).kind,
                    OwnedExprKind::Lit(OwnedLit::Bool(false))
                )
                && matches!(file.pat(arm1.pat).kind, OwnedPatternKind::Wild);
            if !is_bool_matches {
                return None;
            }
            let scope = current_type_scope(elab);
            if let Some(ty_subj) = eval_type_in_elab(exec, elab, file, *scrut, &scope)
                && ty_subj != TermId::ANY_TYPE
                && elab.pool().sort(ty_subj) == Sort::Type
            {
                let mp =
                    lower_match_pattern(exec, elab, file, arm0.pat, MatchDomain::Type, depth + 1)?;
                return Some(Formula::matches(MatchDomain::Type, ty_subj, mp));
            }
            let val_subj = eval_ptc_value_term(exec, elab, file, *scrut, depth + 1)?;
            let mp =
                lower_match_pattern(exec, elab, file, arm0.pat, MatchDomain::Value, depth + 1)?;
            Some(Formula::matches(MatchDomain::Value, val_subj, mp))
        }
        OwnedExprKind::Application(callee, args)
        | OwnedExprKind::ExtendedApplication(callee, args) => {
            let pred_name = resolve_type_predicate_callee(exec, elab, file, *callee)?;
            lower_type_predicate_call_to_ptc(exec, elab, file, pred_name, args, depth + 1)
        }
        _ => None,
    }
}

/// Ensure nominal headers for all `TermData::Nominal` referenced inside `formula` are published
/// in `Fcu::decls.nominals` before running `FcuPtcWorld`.
fn prime_formula_nominals(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    formula: &Formula,
) {
    fn collect_term_decls(
        pool: &SemanticPool,
        term: TermId,
        out: &mut SmallVec<[DeclId; 8]>,
        depth: u32,
    ) {
        if depth > 8 {
            return;
        }
        match pool.view(term) {
            TermData::Nominal { decl, args } => {
                if !out.contains(&decl) {
                    out.push(decl);
                }
                for a in args {
                    collect_term_decls(pool, a, out, depth + 1);
                }
            }
            TermData::Optional(inner)
            | TermData::Pointer(inner)
            | TermData::Lift(inner)
            | TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner) => {
                collect_term_decls(pool, inner, out, depth + 1);
            }
            TermData::Tuple(es) | TermData::ValTuple(es) => {
                for e in es {
                    collect_term_decls(pool, e, out, depth + 1);
                }
            }
            TermData::Record(fields) => {
                for (_, ft) in fields {
                    collect_term_decls(pool, ft, out, depth + 1);
                }
            }
            TermData::ErrorResult { errors, result } => {
                for e in errors {
                    collect_term_decls(pool, e, out, depth + 1);
                }
                collect_term_decls(pool, result, out, depth + 1);
            }
            TermData::NormalForm { args, .. } => {
                for a in args {
                    collect_term_decls(pool, a, out, depth + 1);
                }
            }
            _ => {}
        }
    }

    let mut decls: SmallVec<[DeclId; 8]> = SmallVec::new();
    let mut stack = vec![formula];
    while let Some(f) = stack.pop() {
        match f {
            Formula::True | Formula::False => {}
            Formula::Not(inner) => stack.push(inner),
            Formula::And(items) | Formula::Or(items) => stack.extend(items.iter()),
            Formula::Implies(l, r) => {
                stack.push(l);
                stack.push(r);
            }
            Formula::Atom(atom) => match atom {
                Atom::TypeEq(a, b) | Atom::TypeNeq(a, b) | Atom::Subtype(a, b) => {
                    collect_term_decls(elab.pool(), a.core, &mut decls, 0);
                    collect_term_decls(elab.pool(), b.core, &mut decls, 0);
                }
                Atom::Compatible { left, right, .. } => {
                    collect_term_decls(elab.pool(), left.core, &mut decls, 0);
                    collect_term_decls(elab.pool(), right.core, &mut decls, 0);
                }
                Atom::HasTrait { subject, .. }
                | Atom::HasKind(subject, _)
                | Atom::NotSized(subject) => {
                    collect_term_decls(elab.pool(), *subject, &mut decls, 0);
                }
                Atom::HasField {
                    subject, field_ty, ..
                } => {
                    collect_term_decls(elab.pool(), *subject, &mut decls, 0);
                    if let Some(ft) = field_ty.get() {
                        collect_term_decls(elab.pool(), ft, &mut decls, 0);
                    }
                }
                Atom::ErrorRowSubset(a, b)
                | Atom::ErrorRowDisjoint(a, b)
                | Atom::EffectRowSubset(a, b)
                | Atom::EffectRowDisjoint(a, b) => {
                    collect_term_decls(elab.pool(), *a, &mut decls, 0);
                    collect_term_decls(elab.pool(), *b, &mut decls, 0);
                }
                Atom::ErrorRowContains { row, label } => {
                    collect_term_decls(elab.pool(), *row, &mut decls, 0);
                    collect_term_decls(elab.pool(), *label, &mut decls, 0);
                }
                Atom::EffectRowContains { row, .. } => {
                    collect_term_decls(elab.pool(), *row, &mut decls, 0);
                }
                Atom::Matches { subject, .. } => {
                    collect_term_decls(elab.pool(), *subject, &mut decls, 0);
                }
                Atom::IntCmp(_, _, _)
                | Atom::IntCongruent { .. }
                | Atom::BitVecWidthEq(_, _)
                | Atom::BvUnsignedLe { .. }
                | Atom::BvSignedLe { .. } => {}
            },
        }
    }
    for decl in decls {
        let _ = elab.pt.ensure_nominal_header(decl, exec);
    }
}

/// Query `elab.ptc` entailment for `formula` after priming any referenced nominal headers.
pub(crate) fn query_ptc_formula(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    formula: &Formula,
) -> QueryOutcome {
    prime_formula_nominals(exec, elab, formula);
    let mut world = FcuPtcWorld::new(elab.pt.fcu);
    elab.ptc.entails(&mut world, formula, PtcBudget::default())
}

/// Assume `formula` (negated when `truth == false`) into `elab.ptc` after priming nominals.
pub(crate) fn assume_ptc_formula(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    formula: Formula,
    truth: bool,
) {
    prime_formula_nominals(exec, elab, &formula);
    elab.ptc.assume(if truth {
        formula
    } else {
        Formula::negate(formula)
    });
}
