//! Pattern elaboration (`OwnedPattern` -> `BodyIr::patterns`) and Maranget decision-DAG
//! compilation (`pattern_automata::compile_arms` -> `body_ir::CompactMatchPlan`).
//!
//! All match plans are unit-local inside `UnitElab::body` (ZERO global `UndoMatchPlans`!).

use std::collections::BTreeMap;

use body_ir::{CompactMatchPlan, MatchPlanFlags, MatchPlanIdx, PatId, PatInlineLit, SourceRange};
use comptime_vm::decode_nominal_variants;
use fcu::{DeclId, DeclKind, ElabResult, OptSymId, OptTermId, SourceSpan, TermId, TypeRef};
use pattern_automata::{
    CompileBudget, EnumType, ErrorRowType, ErrorTag, IntType, MatchArm as PaMatchArm,
    Pattern as PaPattern, TypeDesc, VariantPayloadPattern, VariantPayloadType, VariantSchema,
    VariantTag, compile_arms,
};
use semantic_pool::{Primitive, TermData, VariantShape};
use smallvec::SmallVec;

use crate::executor::FcuElabExecutor;
use crate::exprs::elaborate_expr;
use crate::hir_repr::{
    OwnedExprKind, OwnedFileHir, OwnedLit, OwnedPatId, OwnedPatternArm, OwnedPatternKind,
};
use crate::locals::LocalSlotFlags;
use crate::unit_elab::UnitElab;

/// Elaborated pattern output: both the `BodyIr` `PatId` and its lowered `pattern_automata::Pattern`.
pub struct ElabPattern {
    pub pat_id: PatId,
    pub pa_pat: PaPattern,
}

/// Elaborate a single pattern against `scrutinee_ty`, binding pattern variables in `elab.locals`.
pub fn elaborate_pattern(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    scrutinee_ty: TypeRef,
    mutable: bool,
) -> ElabResult<ElabPattern> {
    if pat_id.is_none() {
        let p = elab.body.pat_wild(SourceRange::DUMMY);
        return Ok(ElabPattern {
            pat_id: p,
            pa_pat: PaPattern::Wild,
        });
    }
    let pat = file.pat(pat_id);
    let span = UnitElab::to_range(pat.span);

    match &pat.kind {
        OwnedPatternKind::Wild => Ok(ElabPattern {
            pat_id: elab.body.pat_wild(span),
            pa_pat: PaPattern::Wild,
        }),
        OwnedPatternKind::Binding { by_ref, name, sub } => {
            let inner = match sub {
                Some(sp) => elaborate_pattern(exec, elab, file, *sp, scrutinee_ty, mutable)?,
                None => ElabPattern {
                    pat_id: elab.body.pat_wild(span),
                    pa_pat: PaPattern::Wild,
                },
            };
            let bind_ty = if *by_ref {
                let ptr_core = elab.pool().intern_term(
                    elab.tid(),
                    &semantic_pool::TermKey::Pointer(scrutinee_ty.core),
                );
                TypeRef::new(ptr_core, scrutinee_ty.env)
            } else {
                scrutinee_ty
            };
            let sym = elab.intern_sym(name);
            let mut flags = LocalSlotFlags::empty();
            if !mutable {
                flags |= LocalSlotFlags::IMMUTABLE;
            }
            let local = elab.alloc_local(bind_ty, flags, pat.local_id, OptSymId::some(sym));
            let body_pat = elab.body.pat_binding(local, inner.pat_id, span);
            Ok(ElabPattern {
                pat_id: body_pat,
                pa_pat: PaPattern::bind_as(name.clone(), inner.pa_pat),
            })
        }
        OwnedPatternKind::OptionNull => Ok(ElabPattern {
            pat_id: elab.body.pat_optional_absent(span),
            pa_pat: PaPattern::OptionalNull,
        }),
        OwnedPatternKind::OptionSome(inner_id) => {
            let inner_ty = match elab.pool().view(scrutinee_ty.core) {
                TermData::Optional(inner) => TypeRef::new(inner, scrutinee_ty.env),
                _ => scrutinee_ty,
            };
            let inner = elaborate_pattern(exec, elab, file, *inner_id, inner_ty, mutable)?;
            Ok(ElabPattern {
                pat_id: elab.body.pat_optional_present(inner.pat_id, span),
                pa_pat: PaPattern::OptionalPresent(Box::new(inner.pa_pat)),
            })
        }
        OwnedPatternKind::ErrorOk(inner_id) => {
            let ok_ty = match elab.pool().view(scrutinee_ty.core) {
                TermData::ErrorResult { result, .. } => TypeRef::new(result, scrutinee_ty.env),
                _ => scrutinee_ty,
            };
            let inner = elaborate_pattern(exec, elab, file, *inner_id, ok_ty, mutable)?;
            Ok(ElabPattern {
                pat_id: elab
                    .body
                    .pat_error_result(OptTermId::NONE, inner.pat_id, span),
                pa_pat: PaPattern::ErrorOk(Box::new(inner.pa_pat)),
            })
        }
        OwnedPatternKind::ErrorErr(inner_id) => {
            let err_label = match elab.pool().view(scrutinee_ty.core) {
                TermData::ErrorResult { errors, .. } => errors.first().copied(),
                _ => None,
            };
            let inner_ty = err_label
                .map(|e| TypeRef::new(e, scrutinee_ty.env))
                .unwrap_or(scrutinee_ty);
            let inner = elaborate_pattern(exec, elab, file, *inner_id, inner_ty, mutable)?;
            let tag = err_label.map(|e| ErrorTag::new(format!("E{}", e.0)));
            Ok(ElabPattern {
                pat_id: elab.body.pat_error_result(
                    err_label.map_or(OptTermId::NONE, OptTermId::some),
                    inner.pat_id,
                    span,
                ),
                pa_pat: PaPattern::ErrorErr {
                    tag,
                    inner: Box::new(inner.pa_pat),
                },
            })
        }
        OwnedPatternKind::Const(expr_id) | OwnedPatternKind::Comptime(expr_id) => {
            match &file.expr(*expr_id).kind {
                OwnedExprKind::Lit(OwnedLit::Bool(b)) => Ok(ElabPattern {
                    pat_id: elab.body.pat_lit_inline(PatInlineLit::Bool(*b), span),
                    pa_pat: PaPattern::Bool(*b),
                }),
                OwnedExprKind::Lit(OwnedLit::Char(c)) => Ok(ElabPattern {
                    pat_id: elab.body.pat_lit_inline(PatInlineLit::Char(*c), span),
                    pa_pat: PaPattern::Char(*c),
                }),
                OwnedExprKind::Lit(OwnedLit::Integer(s)) => {
                    let clean = s.replace('_', "");
                    let parsed = clean.parse::<i128>().unwrap_or(0);
                    let pat_ir = if let Ok(v32) = i32::try_from(parsed) {
                        elab.body.pat_lit_inline(PatInlineLit::I32(v32), span)
                    } else {
                        let sym = elab.intern_sym(&clean);
                        elab.body.pat_lit_pending(false, parsed < 0, sym, span)
                    };
                    Ok(ElabPattern {
                        pat_id: pat_ir,
                        pa_pat: PaPattern::signed(parsed),
                    })
                }
                OwnedExprKind::Lit(OwnedLit::String(s)) => {
                    let sym = elab.intern_sym(s);
                    let term = elab
                        .pool()
                        .intern_term(elab.tid(), &semantic_pool::TermKey::ValString(sym));
                    Ok(ElabPattern {
                        pat_id: elab.body.pat_lit_term(term, span),
                        pa_pat: PaPattern::Wild,
                    })
                }
                OwnedExprKind::Lit(OwnedLit::Symbol(s)) => {
                    let sym = elab.intern_sym(s);
                    let term = elab
                        .pool()
                        .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                    Ok(ElabPattern {
                        pat_id: elab.body.pat_lit_term(term, span),
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(s.clone()),
                            payload: VariantPayloadPattern::Unit,
                        },
                    })
                }
                OwnedExprKind::Unit => Ok(ElabPattern {
                    pat_id: elab.body.pat_unit(span),
                    pa_pat: PaPattern::Wild,
                }),
                _ => Ok(ElabPattern {
                    pat_id: elab.body.pat_wild(span),
                    pa_pat: PaPattern::Wild,
                }),
            }
        }
        OwnedPatternKind::Tuple(elems) => {
            let elem_tys: SmallVec<[TermId; 4]> = match elab.pool().view(scrutinee_ty.core) {
                TermData::Tuple(ts) => ts,
                _ => SmallVec::new(),
            };
            let mut body_pats = SmallVec::<[PatId; 8]>::with_capacity(elems.len());
            let mut pa_pats = Vec::with_capacity(elems.len());
            for (i, &ep) in elems.iter().enumerate() {
                let ety = elem_tys
                    .get(i)
                    .copied()
                    .map(|c| TypeRef::new(c, scrutinee_ty.env))
                    .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
                let el = elaborate_pattern(exec, elab, file, ep, ety, mutable)?;
                body_pats.push(el.pat_id);
                pa_pats.push(el.pa_pat);
            }
            Ok(ElabPattern {
                pat_id: elab.body.pat_tuple(&body_pats, span),
                pa_pat: PaPattern::Tuple(pa_pats),
            })
        }
        OwnedPatternKind::Projection(_base, vname) => {
            let (enum_decl, vidx) = resolve_enum_variant(exec, elab, scrutinee_ty.core, vname);
            let pat_ir = if let Some(d) = enum_decl {
                elab.body.pat_variant(d, vidx, &[], span)
            } else {
                let sym = elab.intern_sym(vname);
                let term = elab
                    .pool()
                    .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                elab.body.pat_lit_term(term, span)
            };
            Ok(ElabPattern {
                pat_id: pat_ir,
                pa_pat: PaPattern::EnumVariant {
                    tag: VariantTag::named(vname.clone()),
                    payload: VariantPayloadPattern::Unit,
                },
            })
        }
        OwnedPatternKind::AppTuple(head, args) => {
            let vname = extract_pat_head_name(file, *head);
            let (enum_decl, vidx) = resolve_enum_variant(exec, elab, scrutinee_ty.core, &vname);
            let mut body_fields = SmallVec::<[PatId; 4]>::with_capacity(args.len());
            let mut pa_fields = Vec::with_capacity(args.len());
            for &ap in args {
                let el = elaborate_pattern(
                    exec,
                    elab,
                    file,
                    ap,
                    TypeRef::from_closed(TermId::ANY_TYPE),
                    mutable,
                )?;
                body_fields.push(el.pat_id);
                pa_fields.push(el.pa_pat);
            }
            let pat_ir =
                elab.body
                    .pat_variant(enum_decl.unwrap_or(DeclId(0)), vidx, &body_fields, span);
            Ok(ElabPattern {
                pat_id: pat_ir,
                pa_pat: PaPattern::EnumVariant {
                    tag: VariantTag::named(vname),
                    payload: VariantPayloadPattern::Tuple(pa_fields),
                },
            })
        }
        OwnedPatternKind::Or(alts) => {
            let mut body_alts = SmallVec::<[PatId; 4]>::with_capacity(alts.len());
            let mut pa_alts = Vec::with_capacity(alts.len());
            for &ap in alts {
                let el = elaborate_pattern(exec, elab, file, ap, scrutinee_ty, mutable)?;
                body_alts.push(el.pat_id);
                pa_alts.push(el.pa_pat);
            }
            Ok(ElabPattern {
                pat_id: elab.body.pat_or(&body_alts, span),
                pa_pat: PaPattern::Or(pa_alts),
            })
        }
        OwnedPatternKind::Guard(inner_id, guard_expr) => {
            let inner = elaborate_pattern(exec, elab, file, *inner_id, scrutinee_ty, mutable)?;
            let (g_expr, _) = elaborate_expr(
                exec,
                elab,
                file,
                *guard_expr,
                Some(TypeRef::from_closed(TermId::BOOL)),
            )?;
            Ok(ElabPattern {
                pat_id: elab.body.pat_guard(inner.pat_id, g_expr, span),
                pa_pat: inner.pa_pat,
            })
        }
        _ => Ok(ElabPattern {
            pat_id: elab.body.pat_wild(span),
            pa_pat: PaPattern::Wild,
        }),
    }
}

/// Compile a `match` expression's arms through `pattern_automata::compile_arms`, emit exhaustiveness
/// / unreachable-arm diagnostics, and push the resulting flat [`CompactMatchPlan`] into `elab.body`.
pub fn compile_match_plan(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee_ty: TypeRef,
    pa_arms: Vec<PaMatchArm>,
    hir_arms: &[OwnedPatternArm],
    match_span: SourceSpan,
) -> MatchPlanIdx {
    let type_desc = term_to_type_desc(exec, elab, scrutinee_ty.core);
    let Ok(output) = compile_arms(type_desc, pa_arms, CompileBudget::default()) else {
        return MatchPlanIdx::NONE;
    };

    if !output.is_exhaustive && !elab.undo.in_speculative_probe() {
        let missing_summary = output
            .missing_witnesses
            .first()
            .map(|w| w.to_string())
            .unwrap_or_else(|| "_".to_string());
        elab.emit_error(
            match_span,
            Some(2301),
            format!("non-exhaustive match: missing pattern `{missing_summary}`"),
        );
    }

    for &unreach in &output.unreachable_arms {
        let sp = hir_arms.get(unreach).map_or(match_span, |a| a.span);
        elab.emit_warning(sp, Some(2302), format!("unreachable match arm #{unreach}"));
    }

    let mut flags = MatchPlanFlags::empty();
    if output.is_exhaustive {
        flags |= MatchPlanFlags::EXHAUSTIVE | MatchPlanFlags::EXACT;
    }

    let pool = elab.pool();
    let tid = elab.tid();
    let plan = CompactMatchPlan::from_decision_dag(
        scrutinee_ty,
        flags,
        &output.dag,
        &output.unreachable_arms,
        |s| pool.intern_sym(tid, s),
    );
    elab.body.push_match_plan(plan)
}

fn term_to_type_desc(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    ty: TermId,
) -> TypeDesc {
    match elab.pool().view(ty) {
        TermData::Primitive(Primitive::Bool) => TypeDesc::Bool,
        TermData::Primitive(Primitive::Char) => TypeDesc::Char,
        TermData::Primitive(Primitive::I8) => TypeDesc::Int(IntType::SignedBits(8)),
        TermData::Primitive(Primitive::I16) => TypeDesc::Int(IntType::SignedBits(16)),
        TermData::Primitive(Primitive::I32) => TypeDesc::Int(IntType::SignedBits(32)),
        TermData::Primitive(Primitive::I64) => TypeDesc::Int(IntType::SignedBits(64)),
        TermData::Primitive(Primitive::I128) => TypeDesc::Int(IntType::SignedBits(128)),
        TermData::Primitive(Primitive::U8) => TypeDesc::Int(IntType::UnsignedBits(8)),
        TermData::Primitive(Primitive::U16) => TypeDesc::Int(IntType::UnsignedBits(16)),
        TermData::Primitive(Primitive::U32) => TypeDesc::Int(IntType::UnsignedBits(32)),
        TermData::Primitive(Primitive::U64) => TypeDesc::Int(IntType::UnsignedBits(64)),
        TermData::Primitive(Primitive::U128) => TypeDesc::Int(IntType::UnsignedBits(128)),
        TermData::Primitive(Primitive::Isize | Primitive::Integer) => {
            TypeDesc::Int(IntType::OpenSigned)
        }
        TermData::Primitive(Primitive::Usize) => TypeDesc::Int(IntType::OpenUnsigned),
        TermData::Primitive(Primitive::BitVec(w)) => TypeDesc::BitVec(w),
        TermData::Optional(inner) => {
            TypeDesc::Optional(Box::new(term_to_type_desc(exec, elab, inner)))
        }
        TermData::ErrorResult { errors, result } => {
            let ok_type = Box::new(term_to_type_desc(exec, elab, result));
            let mut error_tags = BTreeMap::new();
            for e in errors {
                let ety = term_to_type_desc(exec, elab, e);
                error_tags.insert(ErrorTag::new(format!("E{}", e.0)), ety);
            }
            TypeDesc::ErrorRow(ErrorRowType {
                ok_type,
                error_tags,
                is_open: false,
            })
        }
        TermData::Tuple(elems) => TypeDesc::Tuple(
            elems
                .iter()
                .map(|&e| term_to_type_desc(exec, elab, e))
                .collect(),
        ),
        TermData::Nominal { decl, .. } => {
            if let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() {
                if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
                    let mut map = BTreeMap::new();
                    for (idx, v) in variants.iter().enumerate() {
                        let name = elab.pool().sym_str(v.name).to_string();
                        let payload = match v.shape {
                            VariantShape::Unit => VariantPayloadType::Unit,
                            VariantShape::Tuple => VariantPayloadType::Tuple(
                                v.fields
                                    .iter()
                                    .map(|f| term_to_type_desc(exec, elab, f.ty))
                                    .collect(),
                            ),
                            VariantShape::Struct => {
                                let mut fm = BTreeMap::new();
                                for f in &v.fields {
                                    let fname = elab.pool().sym_str(f.name).to_string();
                                    fm.insert(fname, term_to_type_desc(exec, elab, f.ty));
                                }
                                VariantPayloadType::Record(fm)
                            }
                        };
                        map.insert(
                            VariantTag::named(name),
                            VariantSchema {
                                discrete_code: Some(idx as i128),
                                payload,
                            },
                        );
                    }
                    let enum_name = elab
                        .pt
                        .fcu
                        .decls
                        .meta(decl)
                        .map(|m| elab.pool().sym_str(m.name).to_string())
                        .unwrap_or_else(|| format!("Enum{}", decl.0));
                    return TypeDesc::Enum(EnumType::closed(enum_name, map));
                }
            }
            TypeDesc::Any
        }
        _ => TypeDesc::Any,
    }
}

fn resolve_enum_variant(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (Option<DeclId>, u32) {
    let decl = match elab.pool().view(scrutinee) {
        TermData::Nominal { decl, .. } => decl,
        _ => return (None, 0),
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (Some(decl), 0);
    };
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    for (idx, v) in variants.iter().enumerate() {
        if elab.pool().sym_str(v.name) == vname {
            return (Some(decl), idx as u32);
        }
    }
    (Some(decl), 0)
}

fn extract_pat_head_name(file: &OwnedFileHir, pat_id: OwnedPatId) -> String {
    if pat_id.is_none() {
        return String::new();
    }
    match &file.pat(pat_id).kind {
        OwnedPatternKind::Projection(_, name) => name.clone(),
        OwnedPatternKind::Binding { name, .. } => name.clone(),
        OwnedPatternKind::Const(e) => match &file.expr(*e).kind {
            OwnedExprKind::Lit(OwnedLit::Symbol(s)) | OwnedExprKind::UnresolvedIdent(s) => {
                s.clone()
            }
            OwnedExprKind::Projection(_, n) => n.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}
