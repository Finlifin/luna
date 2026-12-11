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
                TermData::ErrorResult { result, .. }
                | TermData::DeferredErrorResult { result, .. } => {
                    TypeRef::new(result, scrutinee_ty.env)
                }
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
                fn extract_err_owner_expr<'f>(
                    fcu: &fcu::Fcu,
                    file: &'f OwnedFileHir,
                    expr_id: crate::hir_repr::OwnedExprId,
                ) -> (Option<DeclId>, Option<&'f str>) {
                    match &file.expr(expr_id).kind {
                        OwnedExprKind::NFApplication(head, _) => {
                            extract_err_owner_expr(fcu, file, *head)
                        }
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
                            extract_err_owner_expr(fcu, file, *base)
                        }
                        OwnedExprKind::UnresolvedIdent(name) => (None, Some(name.as_str())),
                        _ => (None, None),
                    }
                }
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
                        OwnedPatternKind::NormalForm { head, .. } => {
                            extract_err_owner_expr(fcu, file, *head)
                        }
                        OwnedPatternKind::Binding { name, .. } => (None, Some(name.as_str())),
                        OwnedPatternKind::Const(expr_id) | OwnedPatternKind::Comptime(expr_id) => {
                            extract_err_owner_expr(fcu, file, *expr_id)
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
            if scrutinee_ty.core == TermId::TYPE {
                let scope = crate::exprs::current_type_scope(elab);
                if let Ok(ty_term) =
                    crate::sigs::eval_type_expr(exec, elab.pt, file, *expr_id, &scope)
                    && ty_term != TermId::ANY_TYPE
                {
                    return Ok(ElabPattern {
                        pat_id: elab.body.pat_lit_term(ty_term, span),
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(format!("type:{}", ty_term.0)),
                            payload: VariantPayloadPattern::Unit,
                        },
                    });
                }
            }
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
                    let (enum_decl, vidx_opt) =
                        resolve_enum_variant(exec, elab, scrutinee_ty.core, s);
                    let pat_ir = if let Some(d) = enum_decl {
                        if let Some(vidx) = vidx_opt {
                            elab.body.pat_variant(d, vidx, &[], span)
                        } else if let Some(grp) =
                            try_elaborate_enum_group_pattern(exec, elab, d, s, span)
                        {
                            return Ok(grp);
                        } else {
                            if !elab.undo.in_speculative_probe() {
                                let ename = elab
                                    .pt
                                    .fcu
                                    .decls
                                    .meta(d)
                                    .map(|m| elab.pool().sym_str(m.name).to_string())
                                    .unwrap_or_else(|| format!("enum#{}", d.0));
                                let diag = elab.emit_error(
                                    pat.span,
                                    Some(2201),
                                    format!("enum `{ename}` has no variant `{s}`"),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            return Ok(ElabPattern {
                                pat_id: elab.body.pat_wild(span),
                                pa_pat: PaPattern::Wild,
                            });
                        }
                    } else {
                        let sym = elab.intern_sym(s);
                        let term = elab
                            .pool()
                            .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                        elab.body.pat_lit_term(term, span)
                    };
                    Ok(ElabPattern {
                        pat_id: pat_ir,
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(s.clone()),
                            payload: VariantPayloadPattern::Unit,
                        },
                    })
                }
                OwnedExprKind::Projection(_, name) => {
                    let (enum_decl, vidx_opt) =
                        resolve_enum_variant(exec, elab, scrutinee_ty.core, name);
                    let pat_ir = if let Some(d) = enum_decl {
                        let Some(vidx) = vidx_opt else {
                            if !elab.undo.in_speculative_probe() {
                                let ename = elab
                                    .pt
                                    .fcu
                                    .decls
                                    .meta(d)
                                    .map(|m| elab.pool().sym_str(m.name).to_string())
                                    .unwrap_or_else(|| format!("enum#{}", d.0));
                                let diag = elab.emit_error(
                                    pat.span,
                                    Some(2201),
                                    format!("enum `{ename}` has no variant `{name}`"),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            elab.body.pat_variant(d, 0, &[], span);
                            return Ok(ElabPattern {
                                pat_id: elab.body.pat_wild(span),
                                pa_pat: PaPattern::Wild,
                            });
                        };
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
                OwnedExprKind::ResolvedDef { name, .. } | OwnedExprKind::UnresolvedIdent(name) => {
                    let (enum_decl, vidx_opt) =
                        resolve_enum_variant(exec, elab, scrutinee_ty.core, name);
                    let pat_ir = if let (Some(d), Some(vidx)) = (enum_decl, vidx_opt) {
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
                    let (enum_decl, vidx_opt) =
                        resolve_enum_variant(exec, elab, scrutinee_ty.core, name);
                    let pat_ir = if let Some(d) = enum_decl {
                        let Some(vidx) = vidx_opt else {
                            if !elab.undo.in_speculative_probe() && segments.len() >= 2 {
                                let ename = elab
                                    .pt
                                    .fcu
                                    .decls
                                    .meta(d)
                                    .map(|m| elab.pool().sym_str(m.name).to_string())
                                    .unwrap_or_else(|| format!("enum#{}", d.0));
                                let diag = elab.emit_error(
                                    pat.span,
                                    Some(2201),
                                    format!("enum `{ename}` has no variant `{name}`"),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            let sym = elab.intern_sym(name);
                            let term = elab
                                .pool()
                                .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                            elab.body.pat_lit_term(term, span);
                            return Ok(ElabPattern {
                                pat_id: elab.body.pat_wild(span),
                                pa_pat: PaPattern::EnumVariant {
                                    tag: VariantTag::named(name.to_string()),
                                    payload: VariantPayloadPattern::Unit,
                                },
                            });
                        };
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
            let full_vname = extract_pat_head_name(file, pat_id);
            let lookup_name = if full_vname.is_empty() {
                vname.as_str()
            } else {
                full_vname.as_str()
            };
            let (enum_decl, vidx_opt) =
                resolve_enum_variant(exec, elab, scrutinee_ty.core, lookup_name);
            let pat_ir = if let Some(d) = enum_decl {
                if let Some(vidx) = vidx_opt {
                    elab.body.pat_variant(d, vidx, &[], span)
                } else if let Some(grp) =
                    try_elaborate_enum_group_pattern(exec, elab, d, lookup_name, span)
                {
                    return Ok(grp);
                } else {
                    if !elab.undo.in_speculative_probe() {
                        let ename = elab
                            .pt
                            .fcu
                            .decls
                            .meta(d)
                            .map(|m| elab.pool().sym_str(m.name).to_string())
                            .unwrap_or_else(|| format!("enum#{}", d.0));
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2201),
                            format!("enum `{ename}` has no variant `{lookup_name}`"),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    return Ok(ElabPattern {
                        pat_id: elab.body.pat_wild(span),
                        pa_pat: PaPattern::Wild,
                    });
                }
            } else {
                let sym = elab.intern_sym(lookup_name);
                let term = elab
                    .pool()
                    .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                elab.body.pat_lit_term(term, span)
            };
            Ok(ElabPattern {
                pat_id: pat_ir,
                pa_pat: PaPattern::EnumVariant {
                    tag: VariantTag::named(lookup_name.to_string()),
                    payload: VariantPayloadPattern::Unit,
                },
            })
        }
        OwnedPatternKind::AppTuple(head, args) => {
            let vname = extract_pat_head_name(file, *head);
            let (enum_decl, vidx_opt, shape_opt, field_tys) =
                resolve_enum_variant_with_fields(exec, elab, scrutinee_ty.core, &vname);
            // Custom `case` pattern view on a struct/nominal (`pub case adult(*self) -> ?T`):
            // when scrutinee is not an enum, look up an inherent `case` view method and desugar
            // to `PatView::Then(Binding(s), CallDirect(case_decl, &s), OptionalPresent(args...))`!
            if enum_decl.is_none()
                && let Some(case_res) = try_elaborate_case_view_pattern(
                    exec,
                    elab,
                    file,
                    scrutinee_ty,
                    &vname,
                    args,
                    mutable,
                    span,
                )?
            {
                return Ok(case_res);
            }
            let vidx = if let Some(d) = enum_decl {
                let vi = match vidx_opt {
                    Some(vi) => vi,
                    None => {
                        if !elab.undo.in_speculative_probe() {
                            let ename = elab
                                .pt
                                .fcu
                                .decls
                                .meta(d)
                                .map(|m| elab.pool().sym_str(m.name).to_string())
                                .unwrap_or_else(|| format!("enum#{}", d.0));
                            let diag = elab.emit_error(
                                pat.span,
                                Some(2201),
                                format!("enum `{ename}` has no variant `{vname}`"),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        0
                    }
                };
                if !elab.undo.in_speculative_probe() {
                    if matches!(shape_opt, Some(VariantShape::Unit)) && !args.is_empty() {
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2202),
                            format!(
                                "unit variant `{vname}` cannot be matched with a tuple payload pattern"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    if matches!(shape_opt, Some(VariantShape::Tuple))
                        && args.len() != field_tys.len()
                    {
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2202),
                            format!(
                                "variant `{vname}` expects {} field(s), found {}",
                                field_tys.len(),
                                args.len()
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
                vi
            } else {
                0
            };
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
            let (enum_decl, vidx_opt, ordered_fields) =
                resolve_enum_variant_named_fields(exec, elab, scrutinee_ty.core, &vname);
            let vidx = if let Some(d) = enum_decl {
                let vi = match vidx_opt {
                    Some(vi) => vi,
                    None => {
                        if !elab.undo.in_speculative_probe() {
                            let ename = elab
                                .pt
                                .fcu
                                .decls
                                .meta(d)
                                .map(|m| elab.pool().sym_str(m.name).to_string())
                                .unwrap_or_else(|| format!("enum#{}", d.0));
                            let diag = elab.emit_error(
                                pat.span,
                                Some(2201),
                                format!("enum `{ename}` has no variant `{vname}`"),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        0
                    }
                };
                if !elab.undo.in_speculative_probe() {
                    for fp in fields {
                        if !ordered_fields.iter().any(|(n, _)| n == &fp.name) {
                            let diag = elab.emit_error(
                                fp.span,
                                Some(2201),
                                format!("variant `{vname}` has no field `{}`", fp.name),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                    }
                }
                vi
            } else {
                0
            };
            let mut pa_fields = BTreeMap::new();
            let mut body_fields = SmallVec::<[PatId; 4]>::new();
            if !ordered_fields.is_empty() {
                body_fields.reserve(ordered_fields.len());
                // Elaborate and emit fields in declared field order (padding omitted fields with `_`)
                // so positional extraction matches layout AND forward field guards are rejected!
                for (decl_name, decl_ty) in &ordered_fields {
                    if let Some(fp) = fields.iter().find(|f| f.name == *decl_name) {
                        let fty = TypeRef::new(*decl_ty, scrutinee_ty.env);
                        let el = elaborate_pattern(exec, elab, file, fp.pat, fty, mutable)?;
                        body_fields.push(el.pat_id);
                        pa_fields.insert(fp.name.clone(), el.pa_pat);
                    } else {
                        body_fields.push(elab.body.pat_wild(span));
                    }
                }
            } else {
                for fp in fields {
                    let fty = TypeRef::from_closed(TermId::ANY_TYPE);
                    let el = elaborate_pattern(exec, elab, file, fp.pat, fty, mutable)?;
                    body_fields.push(el.pat_id);
                    pa_fields.insert(fp.name.clone(), el.pa_pat);
                }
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
            let (is_enum, enum_decl, vidx_opt, ordered_fields) =
                resolve_struct_or_variant_fields(exec, elab, scrutinee_ty.core, &vname);
            let vidx = if is_enum {
                match vidx_opt {
                    Some(vi) => vi,
                    None => {
                        if !elab.undo.in_speculative_probe() {
                            let ename = enum_decl
                                .and_then(|d| elab.pt.fcu.decls.meta(d))
                                .map(|m| elab.pool().sym_str(m.name).to_string())
                                .unwrap_or_else(|| "enum".to_string());
                            let diag = elab.emit_error(
                                pat.span,
                                Some(2201),
                                format!("enum `{ename}` has no variant `{vname}`"),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        0
                    }
                }
            } else {
                0
            };
            if !elab.undo.in_speculative_probe() && (!ordered_fields.is_empty() || is_enum) {
                for fp in fields {
                    if !ordered_fields.iter().any(|(n, _)| n == &fp.name) {
                        let target_desc = if is_enum {
                            format!("variant `{vname}`")
                        } else {
                            enum_decl
                                .and_then(|d| elab.pt.fcu.decls.meta(d))
                                .map(|m| format!("struct `{}`", elab.pool().sym_str(m.name)))
                                .unwrap_or_else(|| "record".to_string())
                        };
                        let diag = elab.emit_error(
                            fp.span,
                            Some(2201),
                            format!("{target_desc} has no field `{}`", fp.name),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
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
                            if let Some(&(_, fc)) =
                                ordered_fields.iter().find(|(n, _)| n == &fp.name)
                            {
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
            let mut body_fields = SmallVec::<[PatId; 4]>::new();
            let mut pa_fields = BTreeMap::new();
            if !ordered_fields.is_empty() {
                body_fields.reserve(ordered_fields.len());
                // Elaborate and emit fields in declared field order (padding omitted fields with `_`)
                // so positional extraction matches struct/variant layout AND forward field guards
                // referencing later-declared fields are rejected!
                for (decl_name, decl_ty) in &ordered_fields {
                    if let Some(fp) = fields.iter().find(|f| f.name == *decl_name) {
                        let fty = TypeRef::new(*decl_ty, scrutinee_ty.env);
                        let el = elaborate_pattern(exec, elab, file, fp.pat, fty, mutable)?;
                        body_fields.push(el.pat_id);
                        pa_fields.insert(fp.name.clone(), el.pa_pat);
                    } else {
                        body_fields.push(elab.body.pat_wild(span));
                    }
                }
            } else {
                for fp in fields {
                    let fty = TypeRef::from_closed(TermId::ANY_TYPE);
                    let el = elaborate_pattern(exec, elab, file, fp.pat, fty, mutable)?;
                    body_fields.push(el.pat_id);
                    pa_fields.insert(fp.name.clone(), el.pa_pat);
                }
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
                let anon_fields: SmallVec<[(fcu::SymId, PatId); 4]> = ordered_fields
                    .iter()
                    .zip(body_fields.iter())
                    .map(|((fname, _), &pid)| (elab.intern_sym(fname), pid))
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
                let eff = match &file.expr(eid).kind {
                    OwnedExprKind::LiteralConversion { literal, .. } => *literal,
                    _ => eid,
                };
                match &file.expr(eff).kind {
                    OwnedExprKind::Lit(OwnedLit::Integer(s)) => parse_int_pattern_literal(s),
                    OwnedExprKind::Lit(OwnedLit::Char(c)) => Some(*c as i128),
                    OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Neg, inner) => {
                        let inner_eff = match &file.expr(*inner).kind {
                            OwnedExprKind::LiteralConversion { literal, .. } => *literal,
                            _ => *inner,
                        };
                        if let OwnedExprKind::Lit(OwnedLit::Integer(s)) = &file.expr(inner_eff).kind
                        {
                            parse_uint_pattern_literal(s).and_then(|mag| {
                                if mag == 0 {
                                    Some(0)
                                } else if mag <= (i128::MAX as u128) + 1 {
                                    Some(mag.wrapping_neg() as i128)
                                } else {
                                    None
                                }
                            })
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
            let pat_ir = if lo.is_some() || hi.is_some() {
                let tmp_loc = elab.alloc_local(
                    scrutinee_ty,
                    LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                    crate::locals::NO_HIR_LOCAL,
                    OptSymId::NONE,
                );
                let bool_ty = TypeRef::from_closed(TermId::BOOL);
                let make_bound_lit = |elab: &mut UnitElab<'_, '_, '_>, val: i128| {
                    let term = if matches!(
                        elab.pool().view(scrutinee_ty.core),
                        TermData::Primitive(Primitive::Char)
                    ) {
                        elab.pool().intern_term(
                            elab.tid(),
                            &semantic_pool::TermKey::ValChar(
                                char::from_u32(val as u32).unwrap_or('\0'),
                            ),
                        )
                    } else {
                        let neg = val < 0;
                        let mag = val.unsigned_abs();
                        let mut limbs = SmallVec::<[u32; 4]>::new();
                        let mut rem = mag;
                        while rem != 0 {
                            limbs.push((rem & 0xFFFF_FFFF) as u32);
                            rem >>= 32;
                        }
                        elab.pool().intern_term(
                            elab.tid(),
                            &semantic_pool::TermKey::ValIntBig {
                                negative: neg,
                                limbs: &limbs,
                            },
                        )
                    };
                    elab.body.emit_lit_term(term, scrutinee_ty, span)
                };
                let mut cond_opt: Option<body_ir::ExprId> = None;
                if let Some(lv) = lo {
                    let lhs = elab.body.emit_local(tmp_loc, scrutinee_ty, span);
                    let rhs = make_bound_lit(elab, lv);
                    let cmp = elab.body.emit_int_binary(
                        body_ir::IntegerOp::GreaterEqual,
                        lhs,
                        rhs,
                        bool_ty,
                        span,
                    );
                    cond_opt = Some(cmp);
                }
                if let Some(hv) = hi {
                    let lhs = elab.body.emit_local(tmp_loc, scrutinee_ty, span);
                    let rhs = make_bound_lit(elab, hv);
                    let op = if *inclusive {
                        body_ir::IntegerOp::LessEqual
                    } else {
                        body_ir::IntegerOp::Less
                    };
                    let cmp = elab.body.emit_int_binary(op, lhs, rhs, bool_ty, span);
                    cond_opt = Some(match cond_opt {
                        Some(prev) => {
                            elab.body
                                .emit_binary(body_ir::RawOp::AND, prev, cmp, bool_ty, span)
                        }
                        None => cmp,
                    });
                }
                let wild = elab.body.pat_wild(span);
                let bind = elab.body.pat_binding(tmp_loc, wild, span);
                if let Some(cond) = cond_opt {
                    elab.body.pat_guard(bind, cond, span)
                } else {
                    bind
                }
            } else {
                elab.body.pat_wild(span)
            };
            Ok(ElabPattern {
                pat_id: pat_ir,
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
            let e1 = elaborate_pattern(exec, elab, file, *p1, scrutinee_ty, mutable)?;
            let (ir_e, next_ty) = elaborate_expr(exec, elab, file, *expr_id, None)?;
            let e2 = elaborate_pattern(exec, elab, file, *p2, next_ty, mutable)?;
            let pat_ir = elab.body.pat_then(e1.pat_id, ir_e, e2.pat_id, span);
            Ok(ElabPattern {
                pat_id: pat_ir,
                pa_pat: e1.pa_pat,
            })
        }
        OwnedPatternKind::Not(inner_id) => {
            let tmp_loc = elab.alloc_local(
                scrutinee_ty,
                LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                crate::locals::NO_HIR_LOCAL,
                OptSymId::NONE,
            );
            elab.locals.push_scope();
            let inner_res = elaborate_pattern(exec, elab, file, *inner_id, scrutinee_ty, false);
            elab.locals.pop_scope();
            let inner = inner_res?;
            let bool_ty = TypeRef::from_closed(TermId::BOOL);
            let scrut_ref = elab.body.emit_local(tmp_loc, scrutinee_ty, span);
            let false_e = elab.body.emit_lit_bool(false, bool_ty, span);
            let true_e = elab.body.emit_lit_bool(true, bool_ty, span);
            let wild_arm = elab.body.pat_wild(span);
            let arms = [
                body_ir::MatchArmRef {
                    pattern: inner.pat_id,
                    guard: body_ir::ExprId::NONE,
                    body: false_e,
                },
                body_ir::MatchArmRef {
                    pattern: wild_arm,
                    guard: body_ir::ExprId::NONE,
                    body: true_e,
                },
            ];
            let cond = elab
                .body
                .emit_match(scrut_ref, MatchPlanIdx::NONE, &arms, bool_ty, span);
            let wild_bind = elab.body.pat_wild(span);
            let bind = elab.body.pat_binding(tmp_loc, wild_bind, span);
            Ok(ElabPattern {
                pat_id: elab.body.pat_guard(bind, cond, span),
                pa_pat: PaPattern::Wild,
            })
        }
        OwnedPatternKind::BitVec { radix, segments } => {
            let total_w = match elab.pool().view(scrutinee_ty.core) {
                TermData::Primitive(Primitive::BitVec(w)) => w,
                TermData::Bound { .. } | TermData::Rigid { .. } | TermData::Hole { .. } => 0,
                _ if scrutinee_ty.core == TermId::ANY_TYPE => 0,
                _ => {
                    if !elab.undo.in_speculative_probe() {
                        let got_s = elab.format_type_ref(scrutinee_ty);
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2202),
                            format!(
                                "BitVec pattern requires a `BitVec<N>` scrutinee, found `{got_s}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    0
                }
            };
            if total_w == 0 {
                return Ok(ElabPattern {
                    pat_id: elab.body.pat_wild(span),
                    pa_pat: PaPattern::EnumVariant {
                        tag: VariantTag::named(format!("bitvec:{}", pat_id.0)),
                        payload: VariantPayloadPattern::Unit,
                    },
                });
            }
            let bv_loc = elab.alloc_local(
                scrutinee_ty,
                LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                crate::locals::NO_HIR_LOCAL,
                OptSymId::NONE,
            );
            let bv_wild = elab.body.pat_wild(span);
            let mut cur_pat = elab.body.pat_binding(bv_loc, bv_wild, span);
            let mut bit_pos: u32 = total_w;
            let bits_per_digit: u32 = match *radix {
                2 => 1,
                8 => 3,
                16 => 4,
                _ => 1,
            };
            let mut scope = crate::sigs::TypeEvalScope::new();
            for &(sym, def_id, term, dom) in &elab.clause_scope {
                let name = elab.pool().sym_str(sym).to_string();
                let sort = elab.pool().sort(term);
                scope.params.push((name, def_id, term, dom, sort));
            }
            for seg in segments {
                match seg {
                    crate::hir_repr::OwnedBitSegment::Literal { spelling, .. } => {
                        let stripped = spelling
                            .strip_prefix("0b")
                            .or_else(|| spelling.strip_prefix("0B"))
                            .or_else(|| spelling.strip_prefix("0o"))
                            .or_else(|| spelling.strip_prefix("0O"))
                            .or_else(|| spelling.strip_prefix("0x"))
                            .or_else(|| spelling.strip_prefix("0X"))
                            .unwrap_or(spelling.as_str());
                        // Flush contiguous non-wildcard digit runs MSB-to-LSB.
                        let mut run_bits: u32 = 0;
                        let mut run_val: u128 = 0;
                        let flush_run =
                            |elab: &mut UnitElab<'_, '_, '_>,
                             cur_pat: &mut PatId,
                             bit_pos: &mut u32,
                             run_bits: &mut u32,
                             run_val: &mut u128| {
                                if *run_bits == 0 {
                                    return;
                                }
                                let w = *run_bits;
                                let end = *bit_pos;
                                let start = end.saturating_sub(w);
                                *bit_pos = start;
                                let slice_ty = TypeRef::from_closed(elab.pool().intern_term(
                                    elab.tid(),
                                    &semantic_pool::TermKey::Primitive(Primitive::BitVec(w)),
                                ));
                                let bv_ref = elab.body.emit_local(bv_loc, scrutinee_ty, span);
                                let slice_e =
                                    elab.body.emit_bit_slice(bv_ref, start, end, slice_ty, span);
                                let word_count = (w as usize).div_ceil(32).max(1);
                                let mut words = SmallVec::<[u32; 4]>::new();
                                let mut rem = *run_val;
                                for _ in 0..word_count {
                                    words.push((rem & 0xFFFF_FFFF) as u32);
                                    rem >>= 32;
                                }
                                let lit_term = elab.pool().intern_term(
                                    elab.tid(),
                                    &semantic_pool::TermKey::ValBitVec {
                                        width: w,
                                        words: &words,
                                    },
                                );
                                let lit_pat = elab.body.pat_lit_term(lit_term, span);
                                *cur_pat = elab.body.pat_then(*cur_pat, slice_e, lit_pat, span);
                                *run_bits = 0;
                                *run_val = 0;
                            };
                        for ch in stripped.chars() {
                            if ch == '_' {
                                continue;
                            }
                            if matches!(ch, 'x' | 'X' | '?') {
                                flush_run(
                                    elab,
                                    &mut cur_pat,
                                    &mut bit_pos,
                                    &mut run_bits,
                                    &mut run_val,
                                );
                                bit_pos = bit_pos.saturating_sub(bits_per_digit);
                            } else if let Some(d) = ch.to_digit(*radix) {
                                if run_bits + bits_per_digit > 128 {
                                    flush_run(
                                        elab,
                                        &mut cur_pat,
                                        &mut bit_pos,
                                        &mut run_bits,
                                        &mut run_val,
                                    );
                                }
                                run_val = (run_val << bits_per_digit) | (d as u128);
                                run_bits += bits_per_digit;
                            }
                        }
                        flush_run(
                            elab,
                            &mut cur_pat,
                            &mut bit_pos,
                            &mut run_bits,
                            &mut run_val,
                        );
                    }
                    crate::hir_repr::OwnedBitSegment::Typed {
                        pat: sub_p,
                        ty: ty_e,
                    } => {
                        let seg_ty_core =
                            crate::sigs::eval_type_expr(exec, elab.pt, file, *ty_e, &scope)
                                .unwrap_or(TermId::ANY_TYPE);
                        let seg_w: u32 = match elab.pool().view(seg_ty_core) {
                            TermData::Primitive(Primitive::BitVec(w)) => w,
                            TermData::Primitive(Primitive::Bool) => 1,
                            TermData::Primitive(Primitive::U8 | Primitive::I8) => 8,
                            TermData::Primitive(
                                Primitive::U16 | Primitive::I16 | Primitive::F16 | Primitive::Bf16,
                            ) => 16,
                            TermData::Primitive(
                                Primitive::U32 | Primitive::I32 | Primitive::F32 | Primitive::Char,
                            ) => 32,
                            TermData::Primitive(
                                Primitive::U64 | Primitive::I64 | Primitive::F64,
                            ) => 64,
                            TermData::Primitive(Primitive::U128 | Primitive::I128) => 128,
                            _ => bit_pos,
                        };
                        let end = bit_pos;
                        let start = end.saturating_sub(seg_w);
                        bit_pos = start;
                        let slice_ty_core = elab.pool().intern_term(
                            elab.tid(),
                            &semantic_pool::TermKey::Primitive(Primitive::BitVec(seg_w.max(1))),
                        );
                        let slice_ty = TypeRef::from_closed(slice_ty_core);
                        let bv_ref = elab.body.emit_local(bv_loc, scrutinee_ty, span);
                        let slice_e = elab.body.emit_bit_slice(bv_ref, start, end, slice_ty, span);
                        let seg_ty = TypeRef::from_closed(seg_ty_core);
                        let val_e =
                            if seg_ty_core != slice_ty_core && seg_ty_core != TermId::ANY_TYPE {
                                elab.body.emit_unary_conv(
                                    body_ir::UnaryConvOp::BitConvert,
                                    slice_e,
                                    seg_ty,
                                    span,
                                )
                            } else {
                                slice_e
                            };
                        let sub_el = elaborate_pattern(exec, elab, file, *sub_p, seg_ty, mutable)?;
                        cur_pat = elab.body.pat_then(cur_pat, val_e, sub_el.pat_id, span);
                    }
                    crate::hir_repr::OwnedBitSegment::Computed(_) => {}
                }
            }
            Ok(ElabPattern {
                pat_id: cur_pat,
                pa_pat: PaPattern::EnumVariant {
                    tag: VariantTag::named(format!("bitvec:{}", pat_id.0)),
                    payload: VariantPayloadPattern::Unit,
                },
            })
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
        OwnedPatternKind::NormalForm { head, args } => {
            let head_decl_opt =
                crate::sigs::resolve_expr_to_decl(elab.pt, file, *head).or_else(|| {
                    let scope = crate::exprs::current_type_scope(elab);
                    crate::sigs::eval_type_expr(exec, elab.pt, file, *head, &scope)
                        .ok()
                        .and_then(|t| match elab.pool().view(t) {
                            TermData::Nominal { decl, .. } => Some(decl),
                            TermData::NormalForm { head, .. } => Some(head),
                            _ => None,
                        })
                });
            let Some(head_decl) = head_decl_opt else {
                let diag = elab.emit_error(
                    pat.span,
                    Some(2201),
                    "unresolved normal-form or nominal type pattern head",
                );
                return Err(ElabError::Failed(diag));
            };
            // Extract expected argument domains from `head_decl`'s type_params or function signature.
            let mut arg_domains: SmallVec<[(Option<String>, TermId); 4]> = SmallVec::new();
            if let Ok(sig) = elab.pt.ensure_decl_sig(head_decl, exec).copied() {
                let tparams = fcu_tyres::decode_param_decls(elab.pool(), sig.type_params);
                if !tparams.is_empty() {
                    for pd in tparams {
                        let name = pd.name.get().map(|s| elab.pool().sym_str(s).to_string());
                        arg_domains.push((name, pd.domain));
                    }
                } else {
                    let mut cur = sig.sig;
                    for _ in 0..6 {
                        match elab.pool().view(cur) {
                            TermData::ComptimeFunction(inner)
                            | TermData::PureFunction(inner)
                            | TermData::UnsafeFunction(inner)
                            | TermData::AbiFunction { inner, .. }
                            | TermData::NormalFormFunction { inner, .. } => cur = inner,
                            TermData::Function { params, .. } => {
                                for p in params {
                                    arg_domains.push((None, p.ty));
                                }
                                break;
                            }
                            _ => break,
                        }
                    }
                }
            }
            let mut sub_pats = SmallVec::<[PatId; 4]>::with_capacity(args.len());
            for (ai, (opt_name, arg_pat_id)) in args.iter().enumerate() {
                let dom = if let Some(nm) = opt_name {
                    arg_domains
                        .iter()
                        .find(|(dn, _)| dn.as_deref() == Some(nm.as_str()))
                        .map(|&(_, d)| d)
                } else {
                    arg_domains.get(ai).map(|&(_, d)| d)
                }
                .filter(|&d| d != TermId::ANY_TYPE)
                .unwrap_or(TermId::TYPE);
                let el = elaborate_pattern(
                    exec,
                    elab,
                    file,
                    *arg_pat_id,
                    TypeRef::from_closed(dom),
                    mutable,
                )?;
                sub_pats.push(el.pat_id);
            }
            let is_nominal = elab.pt.fcu.decls.meta(head_decl).is_some_and(|m| {
                matches!(
                    m.kind,
                    DeclKind::Struct
                        | DeclKind::SyntheticStruct
                        | DeclKind::Enum
                        | DeclKind::SyntheticEnum
                        | DeclKind::Newtype
                )
            });
            let pat_ir = if is_nominal {
                elab.body.pat_nominal_type(head_decl, &sub_pats, span)
            } else {
                elab.body.pat_normal_form(head_decl, &sub_pats, span)
            };
            Ok(ElabPattern {
                pat_id: pat_ir,
                pa_pat: PaPattern::EnumVariant {
                    tag: VariantTag::named(format!("nf:{}:{}", head_decl.0, pat_id.0)),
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
        TermData::Pointer(inner) => {
            if matches!(
                elab.pool().view(inner),
                TermData::Nominal { decl, .. }
                    if elab.pt.fcu.decls.meta(decl).is_some_and(|m| matches!(
                        m.kind,
                        DeclKind::Enum | DeclKind::SyntheticEnum
                    ))
            ) {
                term_to_type_desc(exec, elab, inner)
            } else {
                TypeDesc::Any
            }
        }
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

fn try_elaborate_enum_group_pattern(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    enum_decl: DeclId,
    group_name: &str,
    span: SourceRange,
) -> Option<ElabPattern> {
    let hdr = elab
        .pt
        .ensure_nominal_header(enum_decl, exec)
        .ok()
        .copied()?;
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    let eff_name = strip_enum_prefix(elab.pt.fcu, enum_decl, group_name);
    let prefix = format!("{eff_name}.");
    let mut pat_alts = SmallVec::<[PatId; 8]>::new();
    let mut pa_alts = Vec::new();
    for (idx, v) in variants.iter().enumerate() {
        let vname = elab.pool().sym_str(v.name).to_string();
        if vname.starts_with(&prefix) {
            let wilds: SmallVec<[PatId; 4]> = (0..v.fields.len())
                .map(|_| elab.body.pat_wild(span))
                .collect();
            pat_alts.push(elab.body.pat_variant(enum_decl, idx as u32, &wilds, span));
            let payload = match v.shape {
                VariantShape::Unit => VariantPayloadPattern::Unit,
                VariantShape::Tuple => {
                    VariantPayloadPattern::Tuple(vec![PaPattern::Wild; v.fields.len()])
                }
                VariantShape::Struct => VariantPayloadPattern::Record(BTreeMap::new()),
            };
            pa_alts.push(PaPattern::EnumVariant {
                tag: VariantTag::named(vname),
                payload,
            });
        }
    }
    if pat_alts.is_empty() {
        return None;
    }
    let pat_id = if pat_alts.len() == 1 {
        pat_alts[0]
    } else {
        elab.body.pat_or(&pat_alts, span)
    };
    let pa_pat = if pa_alts.len() == 1 {
        pa_alts.pop().unwrap()
    } else {
        PaPattern::Or(pa_alts)
    };
    Some(ElabPattern { pat_id, pa_pat })
}

fn try_elaborate_case_view_pattern(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    scrutinee_ty: TypeRef,
    vname: &str,
    args: &[OwnedPatId],
    mutable: bool,
    span: SourceRange,
) -> ElabResult<Option<ElabPattern>> {
    let TermData::Nominal {
        decl: nom_decl,
        args: nom_args,
    } = elab.pool().view(scrutinee_ty.core)
    else {
        return Ok(None);
    };
    let nom_args_vec: SmallVec<[TermId; 4]> = nom_args.into_iter().collect();
    let sym = elab.intern_sym(vname);
    let mut case_decl_opt = None;
    for idx in 0..elab.pt.fcu.decls.decl_count() {
        let cd = DeclId(idx);
        if elab.pt.fcu.decls.meta(cd).is_some_and(|m| {
            m.parent.get() == Some(nom_decl)
                && m.name == sym
                && m.boundary == fcu::ContractBoundary::CaseDef
        }) {
            case_decl_opt = Some(cd);
            break;
        }
    }
    let Some(case_decl) = case_decl_opt else {
        return Ok(None);
    };
    let sig_data = elab.pt.ensure_decl_sig(case_decl, exec)?;
    let inst_sig = if nom_args_vec.is_empty() {
        sig_data.sig
    } else {
        semantic_pool::subst_term(elab.pool(), elab.tid(), sig_data.sig, 0, &nom_args_vec)
    };
    let (param_tys, ret_ty_core) = {
        let mut cur = inst_sig;
        let mut res = (SmallVec::<[TermId; 4]>::new(), TermId::ANY_TYPE);
        for _ in 0..4 {
            match elab.pool().view(cur) {
                TermData::Function { params, result, .. } => {
                    res = (params.into_iter().map(|p| p.ty).collect(), result);
                    break;
                }
                TermData::PureFunction(i)
                | TermData::UnsafeFunction(i)
                | TermData::ComptimeFunction(i)
                | TermData::AbiFunction { inner: i, .. }
                | TermData::NormalFormFunction { inner: i, .. } => cur = i,
                _ => break,
            }
        }
        res
    };
    let s_loc = elab.alloc_local(
        scrutinee_ty,
        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        crate::locals::NO_HIR_LOCAL,
        OptSymId::NONE,
    );
    let s_ref = elab.body.emit_local(s_loc, scrutinee_ty, span);
    let self_arg = if param_tys
        .first()
        .is_some_and(|&p| matches!(elab.pool().view(p), TermData::Pointer(_)))
    {
        let ptr_core = elab.pool().intern_term(
            elab.tid(),
            &semantic_pool::TermKey::Pointer(scrutinee_ty.core),
        );
        elab.body
            .emit_address_of(s_ref, TypeRef::new(ptr_core, scrutinee_ty.env), span)
    } else {
        s_ref
    };
    let callee_e = if nom_args_vec.is_empty() {
        elab.body
            .emit_function(case_decl, TypeRef::from_closed(inst_sig), span)
    } else {
        let arg_slice = elab.pool().alloc_term_slice(elab.tid(), &nom_args_vec);
        elab.body
            .emit_function_instance(case_decl, arg_slice, TypeRef::from_closed(inst_sig), span)
    };
    let ret_ty = TypeRef::new(ret_ty_core, scrutinee_ty.env);
    let call_arg = body_ir::CallArgument::value_arg(0, self_arg);
    let call_e = elab
        .body
        .emit_call(callee_e, &[call_arg], &[], &[], ret_ty, span);

    let (is_opt, inner_core) = match elab.pool().view(ret_ty_core) {
        TermData::Optional(inner) => (true, inner),
        other_core => {
            let _ = other_core;
            (false, ret_ty_core)
        }
    };
    let inner_ty = TypeRef::new(inner_core, scrutinee_ty.env);
    let payload_pat = if args.is_empty() {
        elab.body.pat_wild(span)
    } else if args.len() == 1 && extract_tuple_elem_tys(elab.pool(), inner_core).len() <= 1 {
        elaborate_pattern(exec, elab, file, args[0], inner_ty, mutable)?.pat_id
    } else {
        let elem_tys = extract_tuple_elem_tys(elab.pool(), inner_core);
        let mut sub_pats = SmallVec::<[PatId; 4]>::with_capacity(args.len());
        for (i, &ap) in args.iter().enumerate() {
            let ety = elem_tys
                .get(i)
                .copied()
                .map(|c| TypeRef::new(c, scrutinee_ty.env))
                .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
            sub_pats.push(elaborate_pattern(exec, elab, file, ap, ety, mutable)?.pat_id);
        }
        elab.body.pat_tuple(&sub_pats, span)
    };
    let next_pat = if is_opt {
        elab.body.pat_optional_present(payload_pat, span)
    } else {
        payload_pat
    };
    let s_wild = elab.body.pat_wild(span);
    let s_bind = elab.body.pat_binding(s_loc, s_wild, span);
    let then_pat = elab.body.pat_then(s_bind, call_e, next_pat, span);
    Ok(Some(ElabPattern {
        pat_id: then_pat,
        pa_pat: PaPattern::EnumVariant {
            tag: VariantTag::named(format!("case:{vname}")),
            payload: VariantPayloadPattern::Unit,
        },
    }))
}

fn unwrap_enum_scrutinee(
    pool: &semantic_pool::SemanticPool,
    scrutinee: TermId,
) -> Option<(DeclId, SmallVec<[TermId; 4]>, bool)> {
    match pool.view(scrutinee) {
        TermData::Nominal { decl, args } => Some((decl, args.into_iter().collect(), false)),
        TermData::Pointer(inner) => match pool.view(inner) {
            TermData::Nominal { decl, args } => Some((decl, args.into_iter().collect(), true)),
            _ => None,
        },
        _ => None,
    }
}

fn strip_enum_prefix<'a>(
    fcu: &fcu::Fcu,
    decl: DeclId,
    vname: &'a str,
) -> &'a str {
    if let Some(meta) = fcu.decls.meta(decl) {
        let ename = fcu.pool.sym_str(meta.name);
        if let Some(rest) = vname.strip_prefix(ename)
            && let Some(rest) = rest.strip_prefix('.')
        {
            return rest;
        }
    }
    vname
}

fn resolve_enum_variant(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (Option<DeclId>, Option<u32>) {
    let Some((decl, _args, _is_ptr)) = unwrap_enum_scrutinee(elab.pool(), scrutinee) else {
        return (None, None);
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (None, None);
    };
    if !matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
        return (None, None);
    }
    let eff_name = strip_enum_prefix(elab.pt.fcu, decl, vname);
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    for (idx, v) in variants.iter().enumerate() {
        let s = elab.pool().sym_str(v.name);
        if s == vname || s == eff_name {
            return (Some(decl), Some(idx as u32));
        }
    }
    (Some(decl), None)
}

fn resolve_enum_variant_with_fields(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (
    Option<DeclId>,
    Option<u32>,
    Option<VariantShape>,
    SmallVec<[TermId; 4]>,
) {
    let Some((decl, args, is_ptr)) = unwrap_enum_scrutinee(elab.pool(), scrutinee) else {
        return (None, None, None, SmallVec::new());
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (None, None, None, SmallVec::new());
    };
    if !matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
        return (None, None, None, SmallVec::new());
    }
    let eff_name = strip_enum_prefix(elab.pt.fcu, decl, vname);
    let is_pattern_enum = elab.pt.fcu.pattern_enums.read().contains_key(&decl);
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    for (idx, v) in variants.iter().enumerate() {
        let s = elab.pool().sym_str(v.name);
        if s == vname || s == eff_name {
            let mut tys = SmallVec::with_capacity(v.fields.len());
            for f in &v.fields {
                let mut ft = if args.is_empty() {
                    f.ty
                } else {
                    semantic_pool::subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
                };
                if is_ptr && !is_pattern_enum {
                    ft = elab
                        .pool()
                        .intern_term(elab.tid(), &semantic_pool::TermKey::Pointer(ft));
                }
                tys.push(ft);
            }
            return (Some(decl), Some(idx as u32), Some(v.shape), tys);
        }
    }
    (Some(decl), None, None, SmallVec::new())
}

fn resolve_enum_variant_named_fields(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (Option<DeclId>, Option<u32>, Vec<(String, TermId)>) {
    let Some((decl, args, is_ptr)) = unwrap_enum_scrutinee(elab.pool(), scrutinee) else {
        return (None, None, Vec::new());
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (None, None, Vec::new());
    };
    if !matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
        return (None, None, Vec::new());
    }
    let eff_name = strip_enum_prefix(elab.pt.fcu, decl, vname);
    let is_pattern_enum = elab.pt.fcu.pattern_enums.read().contains_key(&decl);
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    for (idx, v) in variants.iter().enumerate() {
        let s = elab.pool().sym_str(v.name);
        if s == vname || s == eff_name {
            let mut ordered = Vec::with_capacity(v.fields.len());
            for f in &v.fields {
                let fname = elab.pool().sym_str(f.name).to_string();
                let mut ft = if args.is_empty() {
                    f.ty
                } else {
                    semantic_pool::subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
                };
                if is_ptr && !is_pattern_enum {
                    ft = elab
                        .pool()
                        .intern_term(elab.tid(), &semantic_pool::TermKey::Pointer(ft));
                }
                ordered.push((fname, ft));
            }
            return (Some(decl), Some(idx as u32), ordered);
        }
    }
    (Some(decl), None, Vec::new())
}

fn resolve_struct_or_variant_fields(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (bool, Option<DeclId>, Option<u32>, Vec<(String, TermId)>) {
    let (eff_scrutinee, is_ptr) = match elab.pool().view(scrutinee) {
        TermData::Pointer(inner) => (inner, true),
        _ => (scrutinee, false),
    };
    let (decl, args) = match elab.pool().view(eff_scrutinee) {
        TermData::Nominal { decl, args } => (decl, args),
        TermData::Record(rec_fields) => {
            let mut ordered = Vec::with_capacity(rec_fields.len());
            for (fname_sym, fty) in rec_fields {
                let ft = if is_ptr {
                    elab.pool()
                        .intern_term(elab.tid(), &semantic_pool::TermKey::Pointer(fty))
                } else {
                    fty
                };
                ordered.push((elab.pool().sym_str(fname_sym).to_string(), ft));
            }
            return (false, None, None, ordered);
        }
        _ => return (false, None, None, Vec::new()),
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (false, Some(decl), None, Vec::new());
    };
    if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
        let (d, idx_opt, ordered) = resolve_enum_variant_named_fields(exec, elab, scrutinee, vname);
        return (true, d, idx_opt, ordered);
    }
    let fields = comptime_vm::decode_nominal_fields(elab.pool(), hdr.fields);
    let mut ordered = Vec::with_capacity(fields.len());
    for f in &fields {
        let fname = elab.pool().sym_str(f.name).to_string();
        let mut ft = if args.is_empty() {
            f.ty
        } else {
            semantic_pool::subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
        };
        if is_ptr {
            ft = elab
                .pool()
                .intern_term(elab.tid(), &semantic_pool::TermKey::Pointer(ft));
        }
        ordered.push((fname, ft));
    }
    (false, Some(decl), None, ordered)
}

fn extract_pat_head_name(file: &OwnedFileHir, pat_id: OwnedPatId) -> String {
    if pat_id.is_none() {
        return String::new();
    }
    match &file.pat(pat_id).kind {
        OwnedPatternKind::Projection(base, name) => {
            let prefix = extract_pat_head_name(file, *base);
            if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}.{name}")
            }
        }
        OwnedPatternKind::Binding { name, .. } => name.clone(),
        OwnedPatternKind::Const(e) => extract_expr_head_name(file, *e),
        _ => String::new(),
    }
}

fn extract_expr_head_name(file: &OwnedFileHir, expr_id: crate::hir_repr::OwnedExprId) -> String {
    match &file.expr(expr_id).kind {
        OwnedExprKind::Lit(OwnedLit::Symbol(s)) | OwnedExprKind::UnresolvedIdent(s) => s.clone(),
        OwnedExprKind::Projection(base, n) => {
            let prefix = extract_expr_head_name(file, *base);
            if prefix.is_empty() {
                n.clone()
            } else {
                format!("{prefix}.{n}")
            }
        }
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
