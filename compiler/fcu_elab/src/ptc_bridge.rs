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

use fcu::{DeclId, OptTermId, Sort, SymId, TermId, TypeRef};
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
    current_type_scope, eval_type_in_elab, is_closed_concrete_term_rec,
    resolve_intrinsic_canonical_name, split_numeric_suffix,
};
use crate::hir_repr::{
    OwnedArg, OwnedBinOp, OwnedExprId, OwnedExprKind, OwnedFileHir, OwnedLit, OwnedPatId,
    OwnedPatternKind, OwnedUnOp,
};
use crate::sigs::{eval_trait_application, eval_type_expr, resolve_expr_to_decl};
use crate::unit_elab::UnitElab;

const MAX_PTC_LOWER_DEPTH: u32 = 16;

/// Single authoritative mapping from `Type.predicates.*` names to `fcu_ptc::TypeKind`.
pub(crate) fn predicate_name_to_type_kind(name: &str) -> Option<TypeKind> {
    match name {
        "is_bool" | "is_boolean" => Some(TypeKind::Boolean),
        "is_char" => Some(TypeKind::Char),
        "is_symbol" => Some(TypeKind::Symbol),
        "is_int" | "is_integer" => Some(TypeKind::Integer),
        "is_signed" | "is_signed_int" | "is_signed_integer" => Some(TypeKind::SignedInteger),
        "is_unsigned" | "is_unsigned_int" | "is_unsigned_integer" => {
            Some(TypeKind::UnsignedInteger)
        }
        "is_float" | "is_floating_point" => Some(TypeKind::FloatingPoint),
        "is_struct" => Some(TypeKind::Nominal(NominalKind::Struct)),
        "is_enum" => Some(TypeKind::Nominal(NominalKind::Enum)),
        "is_newtype" => Some(TypeKind::Nominal(NominalKind::Newtype)),
        "is_record" | "is_anonymous_record" => Some(TypeKind::Record),
        "is_union" => Some(TypeKind::Union),
        "is_module" => Some(TypeKind::Module),
        "is_tuple" => Some(TypeKind::Tuple),
        "is_pointer" => Some(TypeKind::Pointer),
        "is_fn" | "is_function" => Some(TypeKind::Function),
        _ => None,
    }
}

fn extract_arg_expr(arg: &OwnedArg) -> OwnedExprId {
    match arg {
        OwnedArg::Positional(e)
        | OwnedArg::Named(_, e)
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
        OwnedExprKind::Application(callee, args) => {
            let canon = resolve_intrinsic_canonical_name(file, *callee)?;
            let is_size = canon.ends_with("size_of");
            let is_align = canon.ends_with("align_of");
            let is_stride = canon.ends_with("stride_of");
            let is_bit_width = canon.ends_with("bit_width_of");
            if !(is_size || is_align || is_stride || is_bit_width) {
                return None;
            }
            let arg0 = args.first().map(extract_arg_expr)?;
            let scope = current_type_scope(elab);
            let ty = eval_type_in_elab(exec, elab, file, arg0, &scope)?;
            if is_bit_width {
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
            let val: i128 = if is_size {
                i128::from(layout.size)
            } else if is_align {
                i128::from(layout.align)
            } else if is_stride {
                i128::from(
                    semantic_pool::TypeLayoutQuery::StrideOf
                        .select(layout)
                        .ok()?,
                )
            } else {
                i128::from(layout.size).checked_mul(8)?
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
    let canon = resolve_intrinsic_canonical_name(file, *callee)?;
    if !canon.ends_with("bit_width_of") {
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
            let (trait_decl, trait_args) =
                eval_trait_application(exec, elab.pt, file, *trait_expr, &scope)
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
        OwnedExprKind::Application(callee, args) => {
            let pred_name = match &file.expr(*callee).kind {
                OwnedExprKind::Projection(_, name) => Some(name.as_str()),
                OwnedExprKind::Path { segments, .. } => segments.last().map(|s| s.name.as_str()),
                _ => None,
            }?;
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
