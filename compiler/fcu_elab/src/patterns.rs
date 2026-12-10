//! Pattern elaboration (`OwnedPattern` -> `BodyIr::patterns`) and Maranget decision-DAG
//! compilation (`pattern_automata::compile_arms` -> `body_ir::CompactMatchPlan`).
//!
//! All match plans are unit-local inside `UnitElab::body` (ZERO global `UndoMatchPlans`!).

use std::collections::BTreeMap;

use body_ir::{CompactMatchPlan, MatchPlanFlags, MatchPlanIdx, PatId, PatInlineLit, SourceRange};
use comptime_vm::decode_nominal_variants;
use fcu::{
    DeclId, DeclKind, ElabError, ElabResult, OptSymId, OptTermId, SourceSpan, TermId, TypeRef,
};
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
            let local = if let Some(existing) = elab
                .or_pat_bindings
                .as_ref()
                .and_then(|m| m.get(&sym).copied())
            {
                elab.alias_hir_local(pat.local_id, existing);
                existing
            } else {
                let mut flags = LocalSlotFlags::empty();
                if !mutable {
                    flags |= LocalSlotFlags::IMMUTABLE;
                }
                let loc = elab.alloc_local(bind_ty, flags, pat.local_id, OptSymId::some(sym));
                if let Some(map) = elab.or_pat_bindings.as_mut() {
                    map.insert(sym, loc);
                }
                loc
            };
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
            let is_catch_all_err = matches!(
                file.pat(*inner_id).kind,
                OwnedPatternKind::Wild | OwnedPatternKind::Binding { sub: None, .. }
            );
            let err_list: SmallVec<[TermId; 4]> = match elab.pool().view(scrutinee_ty.core) {
                TermData::ErrorResult { errors, .. } => errors.into_iter().collect(),
                _ => SmallVec::new(),
            };
            // For a specific error pattern (`error InnerErr.Bad`) against a multi-error row,
            // match the variant/constructor's owner type against `err_list` instead of blindly
            // picking `errors[0]`.
            let matched_err = if !is_catch_all_err && err_list.len() > 1 {
                fn extract_err_owner<'f>(
                    fcu: &fcu::Fcu,
                    file: &'f OwnedFileHir,
                    pat_id: OwnedPatId,
                ) -> (Option<DeclId>, Option<&'f str>) {
                    match &file.pat(pat_id).kind {
                        OwnedPatternKind::Projection(base, _) => {
                            extract_err_owner(fcu, file, *base)
                        }
                        OwnedPatternKind::AppTuple(head, _)
                        | OwnedPatternKind::AppStruct(head, _)
                        | OwnedPatternKind::Struct { head, .. } => {
                            extract_err_owner(fcu, file, *head)
                        }
                        OwnedPatternKind::Binding { name, .. } => (None, Some(name.as_str())),
                        OwnedPatternKind::Const(expr_id) | OwnedPatternKind::Comptime(expr_id) => {
                            match &file.expr(*expr_id).kind {
                                OwnedExprKind::ResolvedDef { def_id, .. } => {
                                    if let Some(d) = file.resolve_def(def_id.0, def_id.1) {
                                        let owner = fcu
                                            .decls
                                            .meta(d)
                                            .and_then(|m| {
                                                if matches!(
                                                    m.kind,
                                                    DeclKind::Enum
                                                        | DeclKind::SyntheticEnum
                                                        | DeclKind::Struct
                                                        | DeclKind::SyntheticStruct
                                                ) {
                                                    Some(d)
                                                } else {
                                                    m.parent.get()
                                                }
                                            })
                                            .or(Some(d));
                                        (owner, None)
                                    } else {
                                        (None, None)
                                    }
                                }
                                OwnedExprKind::Path { segments, res } => {
                                    if let Some(def_id) = res {
                                        if let Some(d) = file.resolve_def(def_id.0, def_id.1) {
                                            let owner = fcu
                                                .decls
                                                .meta(d)
                                                .and_then(|m| {
                                                    if matches!(
                                                        m.kind,
                                                        DeclKind::Enum
                                                            | DeclKind::SyntheticEnum
                                                            | DeclKind::Struct
                                                            | DeclKind::SyntheticStruct
                                                    ) {
                                                        Some(d)
                                                    } else {
                                                        m.parent.get()
                                                    }
                                                })
                                                .or(Some(d));
                                            return (owner, None);
                                        }
                                    }
                                    if segments.len() >= 2 {
                                        (None, Some(segments[segments.len() - 2].name.as_str()))
                                    } else {
                                        (None, segments.last().map(|s| s.name.as_str()))
                                    }
                                }
                                OwnedExprKind::Projection(base, _) => {
                                    match &file.expr(*base).kind {
                                        OwnedExprKind::ResolvedDef { def_id, .. } => {
                                            (file.resolve_def(def_id.0, def_id.1), None)
                                        }
                                        OwnedExprKind::Path { segments, res } => {
                                            if let Some(def_id) = res {
                                                if let Some(d) =
                                                    file.resolve_def(def_id.0, def_id.1)
                                                {
                                                    return (Some(d), None);
                                                }
                                            }
                                            (None, segments.last().map(|s| s.name.as_str()))
                                        }
                                        _ => (None, None),
                                    }
                                }
                                _ => (None, None),
                            }
                        }
                        _ => (None, None),
                    }
                }
                let (owner_decl, pat_head_name) = extract_err_owner(elab.pt.fcu, file, *inner_id);
                owner_decl
                    .and_then(|od| {
                        err_list.iter().copied().find(|&et| {
                            matches!(elab.pool().view(et), TermData::Nominal { decl, .. } if decl == od)
                        })
                    })
                    .or_else(|| {
                        pat_head_name.and_then(|head| {
                            err_list.iter().copied().find(|&et| {
                                if let TermData::Nominal { decl, .. } = elab.pool().view(et) {
                                    elab.pt
                                        .fcu
                                        .decls
                                        .meta(decl)
                                        .is_some_and(|m| elab.pool().sym_str(m.name) == head)
                                } else {
                                    false
                                }
                            })
                        })
                    })
                    .or_else(|| err_list.first().copied())
            } else {
                err_list.first().copied()
            };
            let inner_ty = if is_catch_all_err && err_list.len() > 1 {
                let err_union = elab.pool().intern_term(
                    elab.tid(),
                    &semantic_pool::TermKey::ErrorResult {
                        errors: &err_list,
                        result: TermId::NEVER,
                    },
                );
                TypeRef::new(err_union, scrutinee_ty.env)
            } else {
                matched_err
                    .map(|e| TypeRef::new(e, scrutinee_ty.env))
                    .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE))
            };
            let inner = elaborate_pattern(exec, elab, file, *inner_id, inner_ty, mutable)?;
            // `error e` / `error _` with a catch-all inner binding matches ANY error tag in the
            // error row (`label: ANY_TYPE`, `tag: None`), whereas `error FooErr.Bar` narrows to
            // that specific error type's tag!
            let tag = if is_catch_all_err {
                None
            } else {
                matched_err.map(|e| ErrorTag::new(format!("E{}", e.0)))
            };
            let pat_label = if is_catch_all_err {
                TermId::ANY_TYPE
            } else {
                matched_err.unwrap_or(TermId::ANY_TYPE)
            };
            Ok(ElabPattern {
                pat_id: elab
                    .body
                    .pat_error_result(OptTermId::some(pat_label), inner.pat_id, span),
                pa_pat: PaPattern::ErrorErr {
                    tag,
                    inner: Box::new(inner.pa_pat),
                },
            })
        }
        OwnedPatternKind::Const(expr_id) | OwnedPatternKind::Comptime(expr_id) => {
            let effective_expr = match &file.expr(*expr_id).kind {
                OwnedExprKind::LiteralConversion { literal, .. } => *literal,
                _ => *expr_id,
            };
            match &file.expr(effective_expr).kind {
                OwnedExprKind::Lit(OwnedLit::Bool(b)) => Ok(ElabPattern {
                    pat_id: elab.body.pat_lit_inline(PatInlineLit::Bool(*b), span),
                    pa_pat: PaPattern::Bool(*b),
                }),
                OwnedExprKind::Lit(OwnedLit::Char(c)) => Ok(ElabPattern {
                    pat_id: elab.body.pat_lit_inline(PatInlineLit::Char(*c), span),
                    pa_pat: PaPattern::Char(*c),
                }),
                OwnedExprKind::Lit(OwnedLit::Integer(s)) => {
                    let mag = parse_uint_pattern_literal(s).unwrap_or(0);
                    let pat_ir = if let Ok(v32) = i32::try_from(mag) {
                        elab.body.pat_lit_inline(PatInlineLit::I32(v32), span)
                    } else if let Ok(u32v) = u32::try_from(mag) {
                        elab.body.pat_lit_inline(PatInlineLit::U32(u32v), span)
                    } else {
                        let sym = elab.intern_sym(&mag.to_string());
                        elab.body.pat_lit_pending(false, false, sym, span)
                    };
                    let pa_pat = if let Ok(s128) = i128::try_from(mag) {
                        PaPattern::signed(s128)
                    } else {
                        PaPattern::EnumVariant {
                            tag: VariantTag::named(format!("u128:{mag}")),
                            payload: VariantPayloadPattern::Unit,
                        }
                    };
                    Ok(ElabPattern {
                        pat_id: pat_ir,
                        pa_pat,
                    })
                }
                OwnedExprKind::Lit(OwnedLit::Float(s)) => {
                    let v = parse_float_pattern_literal(s).unwrap_or(0.0);
                    let term = match elab.pool().view(scrutinee_ty.core) {
                        TermData::Primitive(Primitive::F32) => elab.pool().intern_term(
                            elab.tid(),
                            &semantic_pool::TermKey::ValFloat32((v as f32).to_bits()),
                        ),
                        _ => elab.pool().intern_term(
                            elab.tid(),
                            &semantic_pool::TermKey::ValFloat64(v.to_bits()),
                        ),
                    };
                    Ok(ElabPattern {
                        pat_id: elab.body.pat_lit_term(term, span),
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(format!("float:{v}")),
                            payload: VariantPayloadPattern::Unit,
                        },
                    })
                }
                OwnedExprKind::Lit(OwnedLit::String(s)) => {
                    let sym = elab.intern_sym(s);
                    let term = elab
                        .pool()
                        .intern_term(elab.tid(), &semantic_pool::TermKey::ValString(sym));
                    Ok(ElabPattern {
                        pat_id: elab.body.pat_lit_term(term, span),
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(format!("str:{s}")),
                            payload: VariantPayloadPattern::Unit,
                        },
                    })
                }
                OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Neg, inner_e) => {
                    let neg_inner = match &file.expr(*inner_e).kind {
                        OwnedExprKind::LiteralConversion { literal, .. } => *literal,
                        _ => *inner_e,
                    };
                    if let OwnedExprKind::Lit(OwnedLit::Integer(s)) = &file.expr(neg_inner).kind {
                        let mag = parse_uint_pattern_literal(s).unwrap_or(0);
                        let pat_ir = if mag == 0 {
                            elab.body.pat_lit_inline(PatInlineLit::I32(0), span)
                        } else if mag <= (i32::MAX as u128) + 1 {
                            elab.body
                                .pat_lit_inline(PatInlineLit::I32(mag.wrapping_neg() as i32), span)
                        } else {
                            let sym = elab.intern_sym(&mag.to_string());
                            elab.body.pat_lit_pending(false, true, sym, span)
                        };
                        let pa_pat = if mag <= (i128::MAX as u128) + 1 {
                            PaPattern::signed(mag.wrapping_neg() as i128)
                        } else {
                            PaPattern::EnumVariant {
                                tag: VariantTag::named(format!("neg_u128:{mag}")),
                                payload: VariantPayloadPattern::Unit,
                            }
                        };
                        return Ok(ElabPattern {
                            pat_id: pat_ir,
                            pa_pat,
                        });
                    }
                    if let OwnedExprKind::Lit(OwnedLit::Float(s)) = &file.expr(neg_inner).kind {
                        let v = -parse_float_pattern_literal(s).unwrap_or(0.0);
                        let term = match elab.pool().view(scrutinee_ty.core) {
                            TermData::Primitive(Primitive::F32) => elab.pool().intern_term(
                                elab.tid(),
                                &semantic_pool::TermKey::ValFloat32((v as f32).to_bits()),
                            ),
                            _ => elab.pool().intern_term(
                                elab.tid(),
                                &semantic_pool::TermKey::ValFloat64(v.to_bits()),
                            ),
                        };
                        return Ok(ElabPattern {
                            pat_id: elab.body.pat_lit_term(term, span),
                            pa_pat: PaPattern::EnumVariant {
                                tag: VariantTag::named(format!("float:{v}")),
                                payload: VariantPayloadPattern::Unit,
                            },
                        });
                    }
                    Ok(ElabPattern {
                        pat_id: elab.body.pat_wild(span),
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(format!("const:{}", expr_id.0)),
                            payload: VariantPayloadPattern::Unit,
                        },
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
                OwnedExprKind::Projection(_, name)
                | OwnedExprKind::ResolvedDef { name, .. }
                | OwnedExprKind::UnresolvedIdent(name) => {
                    let (enum_decl, vidx) =
                        resolve_enum_variant(exec, elab, scrutinee_ty.core, name);
                    let pat_ir = if let Some(d) = enum_decl {
                        elab.body.pat_variant(d, vidx, &[], span)
                    } else {
                        let sym = elab.intern_sym(name);
                        let term = elab
                            .pool()
                            .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                        elab.body.pat_lit_term(term, span)
                    };
                    Ok(ElabPattern {
                        pat_id: pat_ir,
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(name.clone()),
                            payload: VariantPayloadPattern::Unit,
                        },
                    })
                }
                OwnedExprKind::Path { segments, .. } => {
                    let name = segments.last().map(|s| s.name.as_str()).unwrap_or("const");
                    let (enum_decl, vidx) =
                        resolve_enum_variant(exec, elab, scrutinee_ty.core, name);
                    let pat_ir = if let Some(d) = enum_decl {
                        elab.body.pat_variant(d, vidx, &[], span)
                    } else {
                        let sym = elab.intern_sym(name);
                        let term = elab
                            .pool()
                            .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                        elab.body.pat_lit_term(term, span)
                    };
                    Ok(ElabPattern {
                        pat_id: pat_ir,
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(name.to_string()),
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
                    pa_pat: PaPattern::EnumVariant {
                        tag: VariantTag::named(format!("expr:{}", expr_id.0)),
                        payload: VariantPayloadPattern::Unit,
                    },
                }),
            }
        }
        OwnedPatternKind::Tuple(elems) => {
            let elem_tys = extract_tuple_elem_tys(elab.pool(), scrutinee_ty.core);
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
            let (enum_decl, vidx, field_tys) =
                resolve_enum_variant_with_fields(exec, elab, scrutinee_ty.core, &vname);
            let mut body_fields = SmallVec::<[PatId; 4]>::with_capacity(args.len());
            let mut pa_fields = Vec::with_capacity(args.len());
            for (i, &ap) in args.iter().enumerate() {
                let fty = field_tys
                    .get(i)
                    .copied()
                    .map(|c| TypeRef::new(c, scrutinee_ty.env))
                    .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
                let el = elaborate_pattern(exec, elab, file, ap, fty, mutable)?;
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
        OwnedPatternKind::AppStruct(head, fields) => {
            let vname = extract_pat_head_name(file, *head);
            let (enum_decl, vidx, field_map) =
                resolve_enum_variant_named_fields(exec, elab, scrutinee_ty.core, &vname);
            let mut body_fields = SmallVec::<[PatId; 4]>::with_capacity(fields.len());
            let mut pa_fields = BTreeMap::new();
            for fp in fields {
                let fty = field_map
                    .get(&fp.name)
                    .copied()
                    .map(|c| TypeRef::new(c, scrutinee_ty.env))
                    .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
                let el = elaborate_pattern(exec, elab, file, fp.pat, fty, mutable)?;
                body_fields.push(el.pat_id);
                pa_fields.insert(fp.name.clone(), el.pa_pat);
            }
            let pat_ir =
                elab.body
                    .pat_variant(enum_decl.unwrap_or(DeclId(0)), vidx, &body_fields, span);
            Ok(ElabPattern {
                pat_id: pat_ir,
                pa_pat: PaPattern::EnumVariant {
                    tag: VariantTag::named(vname),
                    payload: VariantPayloadPattern::Record(pa_fields),
                },
            })
        }
        OwnedPatternKind::Struct {
            head,
            fields,
            has_rest,
        } => {
            let vname = extract_pat_head_name(file, *head);
            let (is_enum, enum_decl, vidx, field_map) =
                resolve_struct_or_variant_fields(exec, elab, scrutinee_ty.core, &vname);
            // Partial move out of a `Drop` struct or enum using `...` is forbidden unless
            // every bound field is `Copy` (moving out a non-`Copy` field would leave the parent
            // partially moved when `Drop` runs).
            if *has_rest {
                if let TermData::Nominal {
                    decl: subj_decl, ..
                } = elab.pool().view(scrutinee_ty.core)
                {
                    let has_drop = elab.pt.fcu.protocols.drop_trait.is_some_and(|dt| {
                        !elab
                            .pt
                            .fcu
                            .impl_index
                            .lookup_bucket(dt, fcu::TypeHeadKey::nominal(subj_decl))
                            .is_empty()
                    });
                    if has_drop {
                        for fp in fields {
                            if matches!(file.pat(fp.pat).kind, OwnedPatternKind::Wild) {
                                continue;
                            }
                            if let Some(&fc) = field_map.get(&fp.name) {
                                if crate::exprs::is_type_provably_non_copy(exec, elab, fc) {
                                    let diag = elab.emit_error(
                                        pat.span,
                                        Some(2236),
                                        format!(
                                            "cannot partially move non-Copy field `{}` out of a `Drop` type using `...`",
                                            fp.name
                                        ),
                                    );
                                    return Err(ElabError::Failed(diag));
                                }
                            }
                        }
                    }
                }
            }
            let mut body_fields = SmallVec::<[PatId; 4]>::with_capacity(fields.len());
            let mut pa_fields = BTreeMap::new();
            for fp in fields {
                let fty = field_map
                    .get(&fp.name)
                    .copied()
                    .map(|c| TypeRef::new(c, scrutinee_ty.env))
                    .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
                let el = elaborate_pattern(exec, elab, file, fp.pat, fty, mutable)?;
                body_fields.push(el.pat_id);
                pa_fields.insert(fp.name.clone(), el.pa_pat);
            }
            if is_enum {
                let pat_ir =
                    elab.body
                        .pat_variant(enum_decl.unwrap_or(DeclId(0)), vidx, &body_fields, span);
                Ok(ElabPattern {
                    pat_id: pat_ir,
                    pa_pat: PaPattern::EnumVariant {
                        tag: VariantTag::named(vname),
                        payload: VariantPayloadPattern::Record(pa_fields),
                    },
                })
            } else if matches!(elab.pool().view(scrutinee_ty.core), TermData::Record(_)) {
                let anon_fields: SmallVec<[(fcu::SymId, PatId); 4]> = fields
                    .iter()
                    .zip(body_fields.iter())
                    .map(|(fp, &pid)| (elab.intern_sym(&fp.name), pid))
                    .collect();
                Ok(ElabPattern {
                    pat_id: elab.body.pat_anon_record(&anon_fields, span),
                    pa_pat: PaPattern::Record(pa_fields),
                })
            } else {
                Ok(ElabPattern {
                    pat_id: elab.body.pat_tuple(&body_fields, span),
                    pa_pat: PaPattern::Record(pa_fields),
                })
            }
        }
        OwnedPatternKind::List { elems, rest } => {
            let mut body_elems = SmallVec::<[PatId; 4]>::with_capacity(elems.len());
            let mut pa_elems = Vec::with_capacity(elems.len());
            for &ep in elems {
                let el = elaborate_pattern(
                    exec,
                    elab,
                    file,
                    ep,
                    TypeRef::from_closed(TermId::ANY_TYPE),
                    mutable,
                )?;
                body_elems.push(el.pat_id);
                pa_elems.push(el.pa_pat);
            }
            let pa_rest = match rest {
                Some(rp) => {
                    let el = elaborate_pattern(exec, elab, file, *rp, scrutinee_ty, mutable)?;
                    Some(Box::new(el.pa_pat))
                }
                None => None,
            };
            Ok(ElabPattern {
                pat_id: elab.body.pat_tuple(&body_elems, span),
                pa_pat: PaPattern::List {
                    prefix: pa_elems,
                    rest: pa_rest,
                },
            })
        }
        OwnedPatternKind::Range {
            start,
            end,
            inclusive,
        } => {
            let parse_int = |opt_e: Option<crate::hir_repr::OwnedExprId>| -> Option<i128> {
                let eid = opt_e?;
                match &file.expr(eid).kind {
                    OwnedExprKind::Lit(OwnedLit::Integer(s)) => {
                        s.replace('_', "").parse::<i128>().ok()
                    }
                    OwnedExprKind::Lit(OwnedLit::Char(c)) => Some(*c as i128),
                    OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Neg, inner) => {
                        if let OwnedExprKind::Lit(OwnedLit::Integer(s)) = &file.expr(*inner).kind {
                            s.replace('_', "")
                                .parse::<i128>()
                                .ok()
                                .map(|v| v.saturating_neg())
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            };
            let lo = parse_int(*start);
            let hi = parse_int(*end);
            let pa_pat = if lo.is_some() || hi.is_some() {
                let s_bound = match lo {
                    Some(v) => {
                        pattern_automata::RangeBound::Inclusive(pattern_automata::IntLit::Signed(v))
                    }
                    None => pattern_automata::RangeBound::Unbounded,
                };
                let e_bound = match hi {
                    Some(v) if *inclusive => {
                        pattern_automata::RangeBound::Inclusive(pattern_automata::IntLit::Signed(v))
                    }
                    Some(v) => {
                        pattern_automata::RangeBound::Exclusive(pattern_automata::IntLit::Signed(v))
                    }
                    None => pattern_automata::RangeBound::Unbounded,
                };
                PaPattern::IntRange {
                    start: s_bound,
                    end: e_bound,
                }
            } else {
                PaPattern::EnumVariant {
                    tag: VariantTag::named(format!("range:{}", pat_id.0)),
                    payload: VariantPayloadPattern::Unit,
                }
            };
            Ok(ElabPattern {
                pat_id: elab.body.pat_wild(span),
                pa_pat,
            })
        }
        OwnedPatternKind::Typed(inner_id, ty_expr) => {
            let mut scope = crate::sigs::TypeEvalScope::new();
            for &(sym, def_id, term, dom) in &elab.clause_scope {
                let name = elab.pool().sym_str(sym).to_string();
                let sort = elab.pool().sort(term);
                scope.params.push((name, def_id, term, dom, sort));
            }
            let target_ty = crate::sigs::eval_type_expr(exec, elab.pt, file, *ty_expr, &scope)
                .map(TypeRef::from_closed)
                .unwrap_or(scrutinee_ty);
            elaborate_pattern(exec, elab, file, *inner_id, target_ty, mutable)
        }
        OwnedPatternKind::Then(p1, expr_id, p2) => {
            let _e1 = elaborate_pattern(exec, elab, file, *p1, scrutinee_ty, mutable)?;
            let (_ir_e, next_ty) = elaborate_expr(exec, elab, file, *expr_id, None)?;
            elaborate_pattern(exec, elab, file, *p2, next_ty, mutable)
        }
        OwnedPatternKind::Or(alts) => {
            let is_outer_or = elab.or_pat_bindings.is_none();
            if is_outer_or {
                elab.or_pat_bindings = Some(BTreeMap::new());
            }
            let mut body_alts = SmallVec::<[PatId; 4]>::with_capacity(alts.len());
            let mut pa_alts = Vec::with_capacity(alts.len());
            let mut err_out = None;
            for &ap in alts {
                match elaborate_pattern(exec, elab, file, ap, scrutinee_ty, mutable) {
                    Ok(el) => {
                        body_alts.push(el.pat_id);
                        pa_alts.push(el.pa_pat);
                    }
                    Err(e) => {
                        err_out = Some(e);
                        break;
                    }
                }
            }
            if is_outer_or {
                elab.or_pat_bindings = None;
            }
            if let Some(e) = err_out {
                return Err(e);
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
        OwnedPatternKind::Ref(inner_id) => {
            let pointee = match elab.pool().view(scrutinee_ty.core) {
                TermData::Pointer(inner) => TypeRef::new(inner, scrutinee_ty.env),
                _ => {
                    let diag = elab.emit_error(
                        pat.span,
                        Some(2226),
                        "`ref` pattern requires a pointer scrutinee",
                    );
                    return Err(ElabError::Failed(diag));
                }
            };
            if crate::exprs::is_type_provably_non_copy(exec, elab, pointee.core) {
                let diag = elab.emit_error(
                    pat.span,
                    Some(2227),
                    "`ref` pattern cannot move out of a pointer to a non-`Copy` type",
                );
                return Err(ElabError::Failed(diag));
            }
            elaborate_pattern(exec, elab, file, *inner_id, pointee, mutable)
        }
        OwnedPatternKind::Async(_) => {
            let diag = elab.emit_error(pat.span, Some(2228), "async patterns are not supported");
            Err(ElabError::Failed(diag))
        }
        OwnedPatternKind::CodeSplice { expr, outputs } => {
            if !elab.modal.contains(crate::undo::UnitModalFlags::IN_QUOTE)
                && (elab
                    .modal
                    .contains(crate::undo::UnitModalFlags::IN_COMPTIME)
                    || matches!(
                        elab.body.header.phase(),
                        Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
                    ))
            {
                let diag = elab.emit_error(
                    pat.span,
                    Some(2405),
                    "runtime pattern code cannot be spliced inside a `comptime` context",
                );
                return Err(ElabError::Failed(diag));
            }
            let (code_ir, code_ty) = elaborate_expr(exec, elab, file, *expr, None)?;
            if !elab.in_symbolic_inline_fallback {
                let Some(handle) = crate::cmtt_elab::resolve_expr_code_handle(elab, code_ir) else {
                    if let TermData::CodePattern { subject, context } =
                        elab.pool().view(code_ty.core)
                        && elab.modal.contains(crate::undo::UnitModalFlags::IN_QUOTE)
                    {
                        if scrutinee_ty.core != TermId::ANY_TYPE
                            && subject != TermId::ANY_TYPE
                            && !elab.undo.in_speculative_probe()
                        {
                            crate::exprs::unify_expected(
                                elab,
                                scrutinee_ty,
                                TypeRef::new(subject, code_ty.env),
                                pat.span,
                            )?;
                        }
                        let ctx_pairs: SmallVec<[(fcu::SymId, TermId); 4]> =
                            context.into_iter().collect();
                        for (src_sym, out_ty) in ctx_pairs {
                            let src_name = elab.pool().sym_str(src_sym).to_string();
                            let mapped = outputs.iter().find(|(s, _, _)| s == &src_name);
                            let (bind_sym, hir_loc) = match mapped {
                                Some((_, dst, hl)) => (elab.intern_sym(dst), *hl),
                                None => (src_sym, crate::locals::NO_HIR_LOCAL),
                            };
                            let flags = if mutable {
                                LocalSlotFlags::empty()
                            } else {
                                LocalSlotFlags::IMMUTABLE
                            };
                            let _ = elab.alloc_local(
                                TypeRef::from_closed(out_ty),
                                flags,
                                hir_loc,
                                OptSymId::some(bind_sym),
                            );
                        }
                        return Ok(ElabPattern {
                            pat_id: elab.body.pat_wild(span),
                            pa_pat: PaPattern::EnumVariant {
                                tag: VariantTag::named(format!("pat_splice:{}", pat_id.0)),
                                payload: VariantPayloadPattern::Unit,
                            },
                        });
                    }
                    if !elab.undo.in_speculative_probe()
                        && !matches!(
                            elab.pool().view(code_ty.core),
                            TermData::CodePattern { .. }
                                | TermData::Rigid { .. }
                                | TermData::Bound { .. }
                        )
                    {
                        let ty_s = elab.format_type_ref(code_ty);
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2402),
                            format!(
                                "expected pattern code `< Subject -| ... >` in pattern splice `~<...>`, found `{ty_s}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    let diag = elab.emit_error(
                        pat.span,
                        Some(2402),
                        "pattern splice `~<...>` requires a statically known pattern code value",
                    );
                    return Err(ElabError::Failed(diag));
                };
                let pfrag = match elab.code_store.get_pattern(handle) {
                    Ok(pf) => pf.clone(),
                    Err(_) => {
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2402),
                            "expected pattern code `< Subject -| ... >` in pattern splice `~<...>`, found expression code",
                        );
                        return Err(ElabError::Failed(diag));
                    }
                };
                if scrutinee_ty.core != TermId::ANY_TYPE
                    && pfrag.subject_ty.core != TermId::ANY_TYPE
                    && !elab.undo.in_speculative_probe()
                {
                    crate::exprs::unify_expected(elab, scrutinee_ty, pfrag.subject_ty, pat.span)?;
                }
                match comptime_vm::splice_pattern_fragment(&mut elab.body, &pfrag, span) {
                    Ok((spliced_pat, local_map)) => {
                        let mut out_by_new: rustc_hash::FxHashMap<
                            body_ir::LocalIdx,
                            (fcu::SymId, TypeRef),
                        > = rustc_hash::FxHashMap::default();
                        for (out, &(_, new_loc)) in pfrag.outputs.iter().zip(local_map.iter()) {
                            out_by_new.insert(new_loc, (out.name, out.ty));
                        }
                        while elab.locals.slots.len() < elab.body.local_count() {
                            let idx = body_ir::LocalIdx(elab.locals.slots.len() as u32);
                            if let Some(&(src_sym, out_ty)) = out_by_new.get(&idx) {
                                let src_name = elab.pool().sym_str(src_sym).to_string();
                                let mapped = outputs.iter().find(|(s, _, _)| s == &src_name);
                                let (bind_sym, hir_loc) = match mapped {
                                    Some((_, dst, hl)) => (elab.intern_sym(dst), *hl),
                                    None => (src_sym, crate::locals::NO_HIR_LOCAL),
                                };
                                let flags = if mutable {
                                    LocalSlotFlags::empty()
                                } else {
                                    LocalSlotFlags::IMMUTABLE
                                };
                                elab.locals.push_slot(crate::locals::LocalSlot::new(
                                    out_ty,
                                    flags,
                                    hir_loc,
                                    OptSymId::some(bind_sym),
                                ));
                            } else {
                                elab.locals.push_slot(crate::locals::LocalSlot::new(
                                    TypeRef::from_closed(TermId::ANY_TYPE),
                                    LocalSlotFlags::SYNTHETIC,
                                    crate::locals::NO_HIR_LOCAL,
                                    OptSymId::NONE,
                                ));
                            }
                        }
                        return Ok(ElabPattern {
                            pat_id: spliced_pat,
                            pa_pat: PaPattern::EnumVariant {
                                tag: VariantTag::named(format!("pat_splice:{}", pat_id.0)),
                                payload: VariantPayloadPattern::Unit,
                            },
                        });
                    }
                    Err(vm_err) => {
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2402),
                            format!("CMTT pattern splice failed: {vm_err}"),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            for (_, dst_name, hir_loc) in outputs {
                let sym = elab.intern_sym(dst_name);
                let flags = if mutable {
                    LocalSlotFlags::empty()
                } else {
                    LocalSlotFlags::IMMUTABLE
                };
                let _ = elab.alloc_local(
                    TypeRef::from_closed(TermId::ANY_TYPE),
                    flags,
                    *hir_loc,
                    OptSymId::some(sym),
                );
            }
            Ok(ElabPattern {
                pat_id: elab.body.pat_wild(span),
                pa_pat: PaPattern::EnumVariant {
                    tag: VariantTag::named(format!("pat_splice:{}", pat_id.0)),
                    payload: VariantPayloadPattern::Unit,
                },
            })
        }
        _ => Ok(ElabPattern {
            pat_id: elab.body.pat_wild(span),
            pa_pat: PaPattern::EnumVariant {
                tag: VariantTag::named(format!("pat:{}", pat_id.0)),
                payload: VariantPayloadPattern::Unit,
            },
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
    compile_match_plan_opts(
        exec,
        elab,
        scrutinee_ty,
        pa_arms,
        hir_arms,
        match_span,
        true,
    )
}

pub fn compile_match_plan_opts(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee_ty: TypeRef,
    pa_arms: Vec<PaMatchArm>,
    hir_arms: &[OwnedPatternArm],
    match_span: SourceSpan,
    check_exhaustive: bool,
) -> MatchPlanIdx {
    let type_desc = term_to_type_desc(exec, elab, scrutinee_ty.core);
    let Ok(output) = compile_arms(type_desc, pa_arms, CompileBudget::default()) else {
        return MatchPlanIdx::NONE;
    };

    if check_exhaustive && !output.is_exhaustive && !elab.undo.in_speculative_probe() {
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
        TermData::NormalForm { .. } => {
            let elems = extract_tuple_elem_tys(elab.pool(), ty);
            if !elems.is_empty() {
                TypeDesc::Tuple(
                    elems
                        .iter()
                        .map(|&e| term_to_type_desc(exec, elab, e))
                        .collect(),
                )
            } else {
                TypeDesc::Any
            }
        }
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

fn extract_tuple_elem_tys(pool: &semantic_pool::SemanticPool, ty: TermId) -> SmallVec<[TermId; 4]> {
    match pool.view(ty) {
        TermData::Tuple(ts) => ts,
        TermData::NormalForm { args, .. } => {
            if args.len() == 1 {
                match pool.view(args[0]) {
                    TermData::ValTuple(elems) => return elems,
                    TermData::ValListConcat { .. } | TermData::ValNominal { .. } => {
                        let flat = crate::sigs::extract_subject_clause_args(pool, ty);
                        return flat.into_iter().collect();
                    }
                    _ => {}
                }
            }
            args
        }
        _ => SmallVec::new(),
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

fn resolve_enum_variant_with_fields(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (Option<DeclId>, u32, SmallVec<[TermId; 4]>) {
    let (decl, args) = match elab.pool().view(scrutinee) {
        TermData::Nominal { decl, args } => (decl, args),
        _ => return (None, 0, SmallVec::new()),
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (Some(decl), 0, SmallVec::new());
    };
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    for (idx, v) in variants.iter().enumerate() {
        if elab.pool().sym_str(v.name) == vname {
            let mut tys = SmallVec::with_capacity(v.fields.len());
            for f in &v.fields {
                let ft = if args.is_empty() {
                    f.ty
                } else {
                    semantic_pool::subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
                };
                tys.push(ft);
            }
            return (Some(decl), idx as u32, tys);
        }
    }
    (Some(decl), 0, SmallVec::new())
}

fn resolve_enum_variant_named_fields(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (Option<DeclId>, u32, BTreeMap<String, TermId>) {
    let (decl, args) = match elab.pool().view(scrutinee) {
        TermData::Nominal { decl, args } => (decl, args),
        _ => return (None, 0, BTreeMap::new()),
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (Some(decl), 0, BTreeMap::new());
    };
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    for (idx, v) in variants.iter().enumerate() {
        if elab.pool().sym_str(v.name) == vname {
            let mut map = BTreeMap::new();
            for f in &v.fields {
                let fname = elab.pool().sym_str(f.name).to_string();
                let ft = if args.is_empty() {
                    f.ty
                } else {
                    semantic_pool::subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
                };
                map.insert(fname, ft);
            }
            return (Some(decl), idx as u32, map);
        }
    }
    (Some(decl), 0, BTreeMap::new())
}

fn resolve_struct_or_variant_fields(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (bool, Option<DeclId>, u32, BTreeMap<String, TermId>) {
    let (decl, args) = match elab.pool().view(scrutinee) {
        TermData::Nominal { decl, args } => (decl, args),
        TermData::Record(rec_fields) => {
            let mut map = BTreeMap::new();
            for (fname_sym, fty) in rec_fields {
                map.insert(elab.pool().sym_str(fname_sym).to_string(), fty);
            }
            return (false, None, 0, map);
        }
        _ => return (false, None, 0, BTreeMap::new()),
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (false, Some(decl), 0, BTreeMap::new());
    };
    if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
        let (d, idx, map) = resolve_enum_variant_named_fields(exec, elab, scrutinee, vname);
        return (true, d, idx, map);
    }
    let fields = comptime_vm::decode_nominal_fields(elab.pool(), hdr.fields);
    let mut map = BTreeMap::new();
    for f in &fields {
        let fname = elab.pool().sym_str(f.name).to_string();
        let ft = if args.is_empty() {
            f.ty
        } else {
            semantic_pool::subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
        };
        map.insert(fname, ft);
    }
    (false, Some(decl), 0, map)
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

pub(crate) fn parse_uint_pattern_literal(raw: &str) -> Option<u128> {
    let mut digits = raw;
    for suf in [
        "usize", "isize", "u128", "i128", "u64", "i64", "u32", "i32", "u16", "i16", "u8", "i8",
    ] {
        if let Some(prefix) = raw.strip_suffix(suf) {
            if !prefix.is_empty() {
                digits = prefix;
                break;
            }
        }
    }
    let clean = digits.replace('_', "");
    if let Some(hex) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        u128::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = clean
        .strip_prefix("0b")
        .or_else(|| clean.strip_prefix("0B"))
    {
        u128::from_str_radix(bin, 2).ok()
    } else if let Some(oct) = clean
        .strip_prefix("0o")
        .or_else(|| clean.strip_prefix("0O"))
    {
        u128::from_str_radix(oct, 8).ok()
    } else {
        clean.parse::<u128>().ok()
    }
}

pub(crate) fn parse_float_pattern_literal(raw: &str) -> Option<f64> {
    let mut digits = raw;
    for suf in ["bf16", "f16", "f32", "f64"] {
        if let Some(prefix) = raw.strip_suffix(suf) {
            if !prefix.is_empty() {
                digits = prefix;
                break;
            }
        }
    }
    digits.replace('_', "").parse::<f64>().ok()
}

pub(crate) fn parse_int_pattern_literal(raw: &str) -> Option<i128> {
    parse_uint_pattern_literal(raw).and_then(|v| i128::try_from(v).ok())
}
