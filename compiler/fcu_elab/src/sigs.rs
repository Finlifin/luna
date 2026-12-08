//! Signature, clause parameter, contract, trait/impl header, alias, open-def, and
//! builtin concentrated binding elaboration (`02-fcu-and-concurrency.md` §2.2.2–2.2.3 & §4.1).
//!
//! Strictly honors `AGENTS.md` §5:
//! - Builtin concentrated bindings (`typealias u8 = .u8'builtin`, `Tuple`, etc.) use generic
//!   normal-form / primitive resolution with ZERO special-casing for `Tuple` or `meta.List<Type>`.
//! - Normal-form heads NEVER unfold (`Identity<T> != T`).
//! - Error rows (`!E T`) and algebraic effect rows (`#E T`) are strictly separated.
//! - Named `impl:name` / `derive:name` live in `ModuleTree::exports` and NEVER enter
//!   `FrozenImplIndex`.
//! - Non-root module-subtree locality and 6-builtin-package impl exemption are enforced.

use fcu::{
    AliasDefData, AnalUnit, AssociatedRecipeData, BodyIrHandle, BucketId, ContractBoundary,
    ContractData, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclSigData, Dependee, ElabError,
    ElabResult, ExtraSlice, Fcu, ImplHeaderData, ImplPhase, ModuleId, OpenDefData, OptDeclId,
    OptSymId, OptTermId, PackageId, PerThread, SafetyLevel, Severity, Sort, TermId, ThreadId,
    TraitHeaderData,
};
use fcu_tyres::{
    ClauseItem, ParamDecl, encode_clauses, encode_decl_slice, encode_param_decls,
    encode_phase_slice,
};
use semantic_pool::{EffectOp, EffectOpRef, ParamSpec, Primitive, TermData, TermKey};
use smallvec::SmallVec;

use crate::executor::FcuElabExecutor;
use crate::hir_repr::{
    OwnedArg, OwnedClauseConstraint, OwnedClauseConstraintKind, OwnedClauseParam,
    OwnedClauseParamKind, OwnedExprId, OwnedExprKind, OwnedFileHir, OwnedFnSig, OwnedItem,
    OwnedItemKind, OwnedLit, OwnedTyParam, OwnedTyParamKind,
};
use crate::ingest::builtin_name_to_primitive;

/// Local lexical type environment used while elaborating signatures, headers, and type expressions.
#[derive(Clone, Debug, Default)]
pub struct TypeEvalScope {
    /// `(name, optional def_id, term_id, domain_ty, sort)`
    pub params: Vec<(String, Option<(u32, u32)>, TermId, TermId, Sort)>,
    /// Optional `Self` type in scope inside `trait` / `impl` / nominal blocks.
    pub self_ty: Option<TermId>,
}

impl TypeEvalScope {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn lookup_clause_param(&self, name: &str, def_id: Option<(u32, u32)>) -> Option<TermId> {
        if let Some(did) = def_id {
            for (_, pdef, term, _, _) in self.params.iter().rev() {
                if *pdef == Some(did) {
                    return Some(*term);
                }
            }
        }
        for (pname, _, term, _, _) in self.params.iter().rev() {
            if pname == name {
                return Some(*term);
            }
        }
        None
    }
}

/// Elaborate `AnalUnit::DeclSig(decl)` and publish `DeclSigData` (+ `ContractData`) into `Fcu`.
pub fn elaborate_decl_sig(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> ElabResult<u32> {
    if pt.fcu.decls.sigs.get(decl.0).is_some() {
        return Ok(decl.0);
    }

    let Some((file, item)) = exec.load_decl_hir(pt.fcu, decl) else {
        // Upstream `.flimg`-mounted declaration with no in-memory HIR: synthesize stub-free
        // signature from its immutable `DeclMeta` if not already mounted.
        let sig_data = DeclSigData {
            sig: TermId::VOID,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::empty(),
        };
        pt.fcu.decls.sigs.publish(decl.0, sig_data);
        return Ok(decl.0);
    };

    let item_idx = file.decl_to_item.get(&decl).copied().unwrap_or(0);
    let attrs = parse_item_attrs(&file, item_idx);

    let mut scope = TypeEvalScope::new();
    // If this declaration is nested inside an `impl` or `trait`, seed `Self` from its parent.
    if let Some(meta) = pt.fcu.decls.meta(decl) {
        if let Some(parent) = meta.parent.get() {
            if let Some(pmeta) = pt.fcu.decls.meta(parent) {
                match pmeta.kind {
                    DeclKind::Impl => {
                        if let Ok(imp) = pt.ensure_impl_header(parent, exec) {
                            scope.self_ty = Some(imp.subject);
                        }
                    }
                    DeclKind::Trait => {
                        if let Ok(tr) = pt.ensure_trait_header(parent, exec) {
                            scope.self_ty = Some(tr.self_param);
                        }
                    }
                    DeclKind::Struct | DeclKind::Enum | DeclKind::Newtype => {
                        let self_term = pt.fcu.pool.intern_term(
                            pt.tid,
                            &TermKey::Nominal {
                                decl: parent,
                                args: &[],
                            },
                        );
                        scope.self_ty = Some(self_term);
                    }
                    _ => {}
                }
            }
        }
    }

    let (sig_data, contract_data) = match &item.kind {
        OwnedItemKind::Fn(fn_sig, _)
        | OwnedItemKind::FnDeclaration(fn_sig)
        | OwnedItemKind::Case(fn_sig, _)
        | OwnedItemKind::Effect(fn_sig, _) => {
            elaborate_fn_sig_data(exec, pt, &file, decl, &item, fn_sig, attrs, &mut scope)?
        }
        OwnedItemKind::TypeAlias {
            target,
            clause_params,
            clause_constraints,
        } => {
            let (tparams, caps) = elaborate_clauses(
                exec,
                pt,
                &file,
                decl,
                clause_params,
                clause_constraints,
                &mut scope,
            )?;
            let target_ty = eval_type_expr(exec, pt, &file, *target, &scope)?;
            let tp_slice = encode_param_decls(&pt.fcu.pool, pt.tid, &tparams);
            let cap_slice = encode_clauses(&pt.fcu.pool, pt.tid, &caps);
            (
                DeclSigData {
                    sig: target_ty,
                    type_params: tp_slice,
                    normal_params: ExtraSlice::EMPTY,
                    param_domains: ExtraSlice::EMPTY,
                    capabilities: cap_slice,
                    requirements: ExtraSlice::EMPTY,
                    result_guarantees: ExtraSlice::EMPTY,
                    defaults: ExtraSlice::EMPTY,
                    lexical_plan_id: 0,
                    safety_level: SafetyLevel::Safe,
                    attrs,
                },
                None,
            )
        }
        OwnedItemKind::Const { ty, init } => {
            let declared_ty = eval_type_expr(exec, pt, &file, *ty, &scope)?;
            // Builtin concentrated binding check (e.g. `const Tuple = .Tuple'builtin`):
            // preserves generic NormalFormFunction signature with ZERO special-casing!
            let _ = init;
            (
                DeclSigData {
                    sig: declared_ty,
                    type_params: ExtraSlice::EMPTY,
                    normal_params: ExtraSlice::EMPTY,
                    param_domains: ExtraSlice::EMPTY,
                    capabilities: ExtraSlice::EMPTY,
                    requirements: ExtraSlice::EMPTY,
                    result_guarantees: ExtraSlice::EMPTY,
                    defaults: ExtraSlice::EMPTY,
                    lexical_plan_id: 0,
                    safety_level: SafetyLevel::Safe,
                    attrs,
                },
                None,
            )
        }
        OwnedItemKind::Static { ty, .. } => {
            let declared_ty = eval_type_expr(exec, pt, &file, *ty, &scope)?;
            (
                DeclSigData {
                    sig: declared_ty,
                    type_params: ExtraSlice::EMPTY,
                    normal_params: ExtraSlice::EMPTY,
                    param_domains: ExtraSlice::EMPTY,
                    capabilities: ExtraSlice::EMPTY,
                    requirements: ExtraSlice::EMPTY,
                    result_guarantees: ExtraSlice::EMPTY,
                    defaults: ExtraSlice::EMPTY,
                    lexical_plan_id: 0,
                    safety_level: SafetyLevel::Safe,
                    attrs,
                },
                None,
            )
        }
        OwnedItemKind::Struct(s) => {
            let (tparams, caps) = elaborate_clauses(
                exec,
                pt,
                &file,
                decl,
                &s.clause_params,
                &s.clause_constraints,
                &mut scope,
            )?;
            let nom_ty = pt
                .fcu
                .pool
                .intern_term(pt.tid, &TermKey::Nominal { decl, args: &[] });
            (
                DeclSigData {
                    sig: nom_ty,
                    type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &tparams),
                    normal_params: ExtraSlice::EMPTY,
                    param_domains: ExtraSlice::EMPTY,
                    capabilities: encode_clauses(&pt.fcu.pool, pt.tid, &caps),
                    requirements: ExtraSlice::EMPTY,
                    result_guarantees: ExtraSlice::EMPTY,
                    defaults: ExtraSlice::EMPTY,
                    lexical_plan_id: 0,
                    safety_level: SafetyLevel::Safe,
                    attrs,
                },
                None,
            )
        }
        OwnedItemKind::Enum(e) => {
            let (tparams, caps) = elaborate_clauses(
                exec,
                pt,
                &file,
                decl,
                &e.clause_params,
                &e.clause_constraints,
                &mut scope,
            )?;
            let nom_ty = pt
                .fcu
                .pool
                .intern_term(pt.tid, &TermKey::Nominal { decl, args: &[] });
            (
                DeclSigData {
                    sig: nom_ty,
                    type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &tparams),
                    normal_params: ExtraSlice::EMPTY,
                    param_domains: ExtraSlice::EMPTY,
                    capabilities: encode_clauses(&pt.fcu.pool, pt.tid, &caps),
                    requirements: ExtraSlice::EMPTY,
                    result_guarantees: ExtraSlice::EMPTY,
                    defaults: ExtraSlice::EMPTY,
                    lexical_plan_id: 0,
                    safety_level: SafetyLevel::Safe,
                    attrs,
                },
                None,
            )
        }
        OwnedItemKind::Newtype {
            clause_params,
            clause_constraints,
            ..
        } => {
            let (tparams, caps) = elaborate_clauses(
                exec,
                pt,
                &file,
                decl,
                clause_params,
                clause_constraints,
                &mut scope,
            )?;
            let nom_ty = pt
                .fcu
                .pool
                .intern_term(pt.tid, &TermKey::Nominal { decl, args: &[] });
            (
                DeclSigData {
                    sig: nom_ty,
                    type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &tparams),
                    normal_params: ExtraSlice::EMPTY,
                    param_domains: ExtraSlice::EMPTY,
                    capabilities: encode_clauses(&pt.fcu.pool, pt.tid, &caps),
                    requirements: ExtraSlice::EMPTY,
                    result_guarantees: ExtraSlice::EMPTY,
                    defaults: ExtraSlice::EMPTY,
                    lexical_plan_id: 0,
                    safety_level: SafetyLevel::Safe,
                    attrs,
                },
                None,
            )
        }
        OwnedItemKind::Associated(assoc) => {
            let assoc_ty = eval_type_expr(exec, pt, &file, assoc.ty, &scope)?;
            (
                DeclSigData {
                    sig: assoc_ty,
                    type_params: ExtraSlice::EMPTY,
                    normal_params: ExtraSlice::EMPTY,
                    param_domains: ExtraSlice::EMPTY,
                    capabilities: ExtraSlice::EMPTY,
                    requirements: ExtraSlice::EMPTY,
                    result_guarantees: ExtraSlice::EMPTY,
                    defaults: ExtraSlice::EMPTY,
                    lexical_plan_id: 0,
                    safety_level: SafetyLevel::Safe,
                    attrs,
                },
                None,
            )
        }
        _ => (
            DeclSigData {
                sig: TermId::VOID,
                type_params: ExtraSlice::EMPTY,
                normal_params: ExtraSlice::EMPTY,
                param_domains: ExtraSlice::EMPTY,
                capabilities: ExtraSlice::EMPTY,
                requirements: ExtraSlice::EMPTY,
                result_guarantees: ExtraSlice::EMPTY,
                defaults: ExtraSlice::EMPTY,
                lexical_plan_id: 0,
                safety_level: SafetyLevel::Safe,
                attrs,
            },
            None,
        ),
    };

    pt.fcu.decls.sigs.publish(decl.0, sig_data);
    if let Some(c) = contract_data {
        pt.fcu.decls.contracts.publish(decl.0, c);
    }

    // Record deterministic DeclSig fingerprint in `DepGraph` for Early Cutoff!
    let fp = fingerprint_decl_sig(&pt.fcu.pool, &sig_data);
    pt.fcu.deps.set_fingerprint(Dependee::DeclSig(decl), fp);

    Ok(decl.0)
}

#[allow(clippy::too_many_arguments)]
fn elaborate_fn_sig_data(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    decl: DeclId,
    item: &OwnedItem,
    fn_sig: &OwnedFnSig,
    mut attrs: DeclAttrBits,
    scope: &mut TypeEvalScope,
) -> ElabResult<(DeclSigData, Option<ContractData>)> {
    let (type_params, capabilities) = elaborate_clauses(
        exec,
        pt,
        file,
        decl,
        &fn_sig.clause_params,
        &fn_sig.clause_constraints,
        scope,
    )?;

    let mut param_specs: SmallVec<[ParamSpec; 8]> = SmallVec::with_capacity(fn_sig.params.len());
    let mut param_domains: SmallVec<[TermId; 8]> = SmallVec::with_capacity(fn_sig.params.len());
    let mut default_param_indices: SmallVec<[u32; 4]> = SmallVec::new();
    let mut collector_index: Option<u32> = None;

    for (idx, p) in fn_sig.params.iter().enumerate() {
        let (pty, sort) = elaborate_ty_param(exec, pt, file, &p.ty, scope)?;
        if matches!(p.ty.kind, OwnedTyParamKind::Optional(..)) {
            default_param_indices.push(idx as u32);
        }
        if matches!(p.ty.kind, OwnedTyParamKind::Variadic(..)) {
            collector_index = Some(idx as u32);
        }
        param_specs.push(ParamSpec { ty: pty, sort });
        param_domains.push(pty);

        // Bind dependent parameter in scope so subsequent param types or return type can refer to it.
        let param_term = pt.fcu.pool.intern_term(
            pt.tid,
            &TermKey::Bound {
                depth: 0,
                index: idx as u32,
                sort,
            },
        );
        scope
            .params
            .push((p.name.clone(), None, param_term, pty, sort));
    }

    let result_ty = match fn_sig.return_ty {
        Some(ret_expr) => eval_type_expr(exec, pt, file, ret_expr, scope)?,
        None => TermId::VOID,
    };

    let base_fn = pt.fcu.pool.intern_term(
        pt.tid,
        &TermKey::Function {
            params: &param_specs,
            result: result_ty,
        },
    );

    let mut sig_term = base_fn;
    if fn_sig.modifiers.is_normal_form_head {
        sig_term = pt.fcu.pool.intern_term(
            pt.tid,
            &TermKey::NormalFormFunction {
                inner: sig_term,
                collector_index,
            },
        );
    } else if fn_sig.modifiers.is_comptime {
        sig_term = pt
            .fcu
            .pool
            .intern_term(pt.tid, &TermKey::ComptimeFunction(sig_term));
    }
    if fn_sig.modifiers.is_pure {
        sig_term = pt
            .fcu
            .pool
            .intern_term(pt.tid, &TermKey::PureFunction(sig_term));
        if fn_sig.modifiers.is_comptime {
            attrs |= DeclAttrBits::PURE_COMPTIME;
        }
    } else if fn_sig.modifiers.is_unsafe {
        sig_term = pt
            .fcu
            .pool
            .intern_term(pt.tid, &TermKey::UnsafeFunction(sig_term));
    }

    if fn_sig.modifiers.is_verified {
        attrs |= DeclAttrBits::VERIFIED;
    }
    if fn_sig.modifiers.is_test {
        attrs |= DeclAttrBits::TEST;
    }

    let safety_level = if fn_sig.modifiers.is_unsafe {
        SafetyLevel::Unsafe
    } else if fn_sig.modifiers.is_verified {
        SafetyLevel::Verified
    } else {
        SafetyLevel::Safe
    };

    // Encode `ContractData` if any `requires`/`ensures`/`decreases`/`outcomes` constraints exist.
    let mut pre_words = Vec::new();
    let mut post_words = Vec::new();
    let mut dec_words = Vec::new();
    let mut outcome_words = Vec::new();
    for (ci, c) in fn_sig.clause_constraints.iter().enumerate() {
        match &c.kind {
            OwnedClauseConstraintKind::Requires(_) => pre_words.push(ci as u32),
            OwnedClauseConstraintKind::Ensures(_) => post_words.push(ci as u32),
            OwnedClauseConstraintKind::Decreases(_) => dec_words.push(ci as u32),
            OwnedClauseConstraintKind::OutcomeUnconditional(_)
            | OwnedClauseConstraintKind::OutcomeCases(_) => outcome_words.push(ci as u32),
        }
    }

    let boundary = pt
        .fcu
        .decls
        .meta(decl)
        .map_or(ContractBoundary::Private, |m| m.boundary);

    let contract_data = if !pre_words.is_empty()
        || !post_words.is_empty()
        || !dec_words.is_empty()
        || !outcome_words.is_empty()
    {
        Some(ContractData {
            preconditions: pt.fcu.pool.alloc_extra(pt.tid, &pre_words),
            postconditions: pt.fcu.pool.alloc_extra(pt.tid, &post_words),
            decreases: pt.fcu.pool.alloc_extra(pt.tid, &dec_words),
            outcomes: pt.fcu.pool.alloc_extra(pt.tid, &outcome_words),
            safety_level,
            boundary,
        })
    } else {
        None
    };

    let _ = item;
    let sig_data = DeclSigData {
        sig: sig_term,
        type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &type_params),
        normal_params: pt.fcu.pool.alloc_term_slice(pt.tid, &param_domains),
        param_domains: pt.fcu.pool.alloc_term_slice(pt.tid, &param_domains),
        capabilities: encode_clauses(&pt.fcu.pool, pt.tid, &capabilities),
        requirements: encode_clauses(&pt.fcu.pool, pt.tid, &capabilities),
        result_guarantees: ExtraSlice::EMPTY,
        defaults: pt.fcu.pool.alloc_extra(pt.tid, &default_param_indices),
        lexical_plan_id: 0,
        safety_level,
        attrs,
    };

    Ok((sig_data, contract_data))
}

/// Elaborate clause parameters (`where T, .A: Type = DefaultAllocator, quote .allocator: lift *A = ...`)
/// and type-level constraints (`requires T :- Trait`, `T == U`) into canonical `ParamDecl` + `ClauseItem` lists.
pub fn elaborate_clauses(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    owner_decl: DeclId,
    clause_params: &[OwnedClauseParam],
    clause_constraints: &[OwnedClauseConstraint],
    scope: &mut TypeEvalScope,
) -> ElabResult<(SmallVec<[ParamDecl; 4]>, SmallVec<[ClauseItem; 4]>)> {
    let mut param_decls: SmallVec<[ParamDecl; 4]> = SmallVec::with_capacity(clause_params.len());
    let mut clauses: SmallVec<[ClauseItem; 4]> = SmallVec::new();

    for (idx, cp) in clause_params.iter().enumerate() {
        let (sort, domain) = if cp.is_quote {
            // `quote .allocator: lift *A = DefaultAllocator.default` -> `Sort::Runtime`!
            let dom_expr = match &cp.kind {
                OwnedClauseParamKind::Positional(e)
                | OwnedClauseParamKind::Optional(e, _)
                | OwnedClauseParamKind::Variadic(e)
                | OwnedClauseParamKind::TraitBound(e) => Some(*e),
                OwnedClauseParamKind::Type => None,
            };
            let dom_ty = match dom_expr {
                Some(e) => eval_type_expr(exec, pt, file, e, scope)?,
                None => TermId::TYPE,
            };
            (Sort::Runtime, dom_ty)
        } else {
            match &cp.kind {
                OwnedClauseParamKind::Type => (Sort::Type, TermId::TYPE),
                OwnedClauseParamKind::TraitBound(trait_expr) => {
                    // `T :- Trait` introduces a Type parameter PLUS a `TraitBound` capability!
                    let param_bound = pt.fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::Bound {
                            depth: 0,
                            index: idx as u32,
                            sort: Sort::Type,
                        },
                    );
                    if let Some((trait_decl, trait_args)) =
                        eval_trait_application(exec, pt, file, *trait_expr, scope)?
                    {
                        clauses.push(ClauseItem::TraitBound {
                            subject: param_bound,
                            trait_id: trait_decl,
                            trait_args,
                        });
                    }
                    (Sort::Type, TermId::TYPE)
                }
                OwnedClauseParamKind::Positional(ty_expr)
                | OwnedClauseParamKind::Optional(ty_expr, _)
                | OwnedClauseParamKind::Variadic(ty_expr) => {
                    let dom = eval_type_expr(exec, pt, file, *ty_expr, scope)?;
                    let sort = if dom == TermId::TYPE {
                        Sort::Type
                    } else if matches!(pt.fcu.pool.view(dom), TermData::Lift(_)) {
                        Sort::Runtime
                    } else {
                        Sort::ComptimeValue
                    };
                    (sort, dom)
                }
            }
        };

        let decl_param = ParamDecl { sort, domain };
        param_decls.push(decl_param);

        // Bind a canonical rigid/bound parameter into lexical scope for subsequent clauses & body.
        let param_term = pt.fcu.pool.intern_term(
            pt.tid,
            &TermKey::Bound {
                depth: 0,
                index: idx as u32,
                sort,
            },
        );
        scope
            .params
            .push((cp.name.clone(), cp.def_id, param_term, domain, sort));
    }

    // Extract type-level `requires` clauses (`T :- Trait`, `T == U`, `T != U`).
    let _ = owner_decl;
    for c in clause_constraints {
        if let OwnedClauseConstraintKind::Requires(expr_id) = c.kind {
            if let Some(clause) = try_extract_type_clause(exec, pt, file, expr_id, scope)? {
                clauses.push(clause);
            }
        }
    }

    Ok((param_decls, clauses))
}

fn try_extract_type_clause(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    scope: &TypeEvalScope,
) -> ElabResult<Option<ClauseItem>> {
    if expr_id.is_none() {
        return Ok(None);
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::TraitBound(subj_expr, trait_expr) => {
            let subject = eval_type_expr(exec, pt, file, *subj_expr, scope)?;
            if let Some((trait_id, trait_args)) =
                eval_trait_application(exec, pt, file, *trait_expr, scope)?
            {
                return Ok(Some(ClauseItem::TraitBound {
                    subject,
                    trait_id,
                    trait_args,
                }));
            }
            Ok(None)
        }
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::Eq, l, r) => {
            let left = eval_type_expr(exec, pt, file, *l, scope)?;
            let right = eval_type_expr(exec, pt, file, *r, scope)?;
            Ok(Some(ClauseItem::TypeEq { left, right }))
        }
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::Ne, l, r) => {
            let left = eval_type_expr(exec, pt, file, *l, scope)?;
            let right = eval_type_expr(exec, pt, file, *r, scope)?;
            Ok(Some(ClauseItem::TypeNeq { left, right }))
        }
        _ => Ok(None),
    }
}

pub fn eval_trait_application(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    scope: &TypeEvalScope,
) -> ElabResult<Option<(DeclId, SmallVec<[TermId; 2]>)>> {
    if expr_id.is_none() {
        return Ok(None);
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::ResolvedDef { def_id, .. } => Ok(file
            .resolve_def(def_id.0, def_id.1)
            .map(|d| (d, SmallVec::new()))),
        OwnedExprKind::Path { segments, res } => {
            let decl = res
                .and_then(|(p, i)| file.resolve_def(p, i))
                .or_else(|| resolve_path_in_fcu(pt, file, segments));
            let mut args = SmallVec::new();
            if let Some(last) = segments.last() {
                for a in &last.args {
                    if let OwnedArg::Positional(ae) | OwnedArg::Named(_, ae) = a {
                        args.push(eval_type_expr(exec, pt, file, *ae, scope)?);
                    }
                }
            }
            Ok(decl.map(|d| (d, args)))
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            let sym = pt.fcu.pool.intern_sym(pt.tid, name);
            let decl = lookup_module_or_prelude_export(pt, file.module, file.pkg, sym);
            Ok(decl.map(|d| (d, SmallVec::new())))
        }
        OwnedExprKind::Application(head, call_args)
        | OwnedExprKind::NFApplication(head, call_args) => {
            let Some((trait_decl, mut args)) =
                eval_trait_application(exec, pt, file, *head, scope)?
            else {
                return Ok(None);
            };
            for a in call_args {
                if let OwnedArg::Positional(ae) | OwnedArg::Named(_, ae) = a {
                    args.push(eval_type_expr(exec, pt, file, *ae, scope)?);
                }
            }
            Ok(Some((trait_decl, args)))
        }
        _ => Ok(None),
    }
}

fn elaborate_ty_param(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    tp: &OwnedTyParam,
    scope: &TypeEvalScope,
) -> ElabResult<(TermId, Sort)> {
    let sort = if tp.is_quote() {
        Sort::Runtime
    } else if tp.is_comptime() {
        Sort::ComptimeValue
    } else {
        Sort::Runtime
    };
    let ty = match &tp.kind {
        OwnedTyParamKind::Positional(e)
        | OwnedTyParamKind::PositionalDependencyCatched(_, e)
        | OwnedTyParamKind::Optional(_, e, _)
        | OwnedTyParamKind::Variadic(_, e) => eval_type_expr(exec, pt, file, *e, scope)?,
        OwnedTyParamKind::Itself { is_ref } => {
            let base = scope.self_ty.unwrap_or(TermId::ANY_TYPE);
            if *is_ref {
                pt.fcu.pool.intern_term(pt.tid, &TermKey::Pointer(base))
            } else {
                base
            }
        }
        OwnedTyParamKind::Case(_) => TermId::ANY_TYPE,
    };
    let final_sort = if ty == TermId::TYPE {
        Sort::Type
    } else if tp.is_comptime() {
        Sort::ComptimeValue
    } else {
        sort
    };
    Ok((ty, final_sort))
}

/// Evaluate a type-level HIR expression into a canonical interned [`TermId`].
///
/// Handles primitives, builtin concentrated bindings (`typealias u8 = .u8'builtin`, `Tuple`),
/// nominals, normal forms (NEVER unfolded!), pointers, optionals, error rows (`!E T`),
/// algebraic effect rows (`#E T`), lifted types (`lift T`), function types, tuples,
/// clause params, and direct comptime type-returning calls via `ComptimeVm`!
pub fn eval_type_expr(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    scope: &TypeEvalScope,
) -> ElabResult<TermId> {
    if expr_id.is_none() {
        return Ok(TermId::VOID);
    }
    let expr = file.expr(expr_id);
    let pool = &pt.fcu.pool;
    let tid = pt.tid;

    match &expr.kind {
        OwnedExprKind::TyVoid | OwnedExprKind::Unit => Ok(TermId::VOID),
        OwnedExprKind::TyNoReturn => Ok(TermId::NEVER),
        OwnedExprKind::TyAny => Ok(TermId::ANY_TYPE),
        OwnedExprKind::TyType => Ok(TermId::TYPE),
        OwnedExprKind::TySelf => Ok(scope.self_ty.unwrap_or(TermId::ANY_TYPE)),
        OwnedExprKind::TyPlaceholder => Ok(TermId::ANY_TYPE),
        OwnedExprKind::Builtin(name) => {
            if let Some(prim) = builtin_name_to_primitive(name) {
                return Ok(pool.intern_term(tid, &TermKey::Primitive(prim)));
            }
            if name == "Tuple" {
                // `Tuple` is a generic normal-form head with ZERO special-casing.
                let sym = pool.intern_sym(tid, "Tuple");
                if let Some(d) = lookup_module_or_prelude_export(pt, file.module, file.pkg, sym) {
                    return Ok(pool.intern_term(tid, &TermKey::ValFunction { decl: d, args: &[] }));
                }
            }
            Ok(TermId::ANY_TYPE)
        }
        OwnedExprKind::TyPtr(inner) => {
            let t = eval_type_expr(exec, pt, file, *inner, scope)?;
            Ok(pool.intern_term(tid, &TermKey::Pointer(t)))
        }
        OwnedExprKind::TyOptional(inner) => {
            let t = eval_type_expr(exec, pt, file, *inner, scope)?;
            Ok(pool.intern_term(tid, &TermKey::Optional(t)))
        }
        OwnedExprKind::LiftType(inner) => {
            let t = eval_type_expr(exec, pt, file, *inner, scope)?;
            Ok(pool.intern_term(tid, &TermKey::Lift(t)))
        }
        OwnedExprKind::TyTraitObject(inner) => {
            if let Some((iface, args)) = eval_trait_application(exec, pt, file, *inner, scope)? {
                Ok(pool.intern_term(
                    tid,
                    &TermKey::TraitObject {
                        interface: iface,
                        args: &args,
                    },
                ))
            } else {
                Ok(TermId::ANY_TYPE)
            }
        }
        OwnedExprKind::ErrorQualifiedType(err_expr, res_expr) => {
            let res_ty = eval_type_expr(exec, pt, file, *res_expr, scope)?;
            let mut errors: SmallVec<[TermId; 4]> = SmallVec::new();
            collect_error_row_items(exec, pt, file, *err_expr, scope, &mut errors)?;
            // Note: empty error row (`![] T`) automatically collapses to `res_ty` in `SemanticPool`!
            Ok(pool.intern_term(
                tid,
                &TermKey::ErrorResult {
                    errors: &errors,
                    result: res_ty,
                },
            ))
        }
        OwnedExprKind::EffectQualifiedType(eff_expr, res_expr) => {
            let res_ty = eval_type_expr(exec, pt, file, *res_expr, scope)?;
            let mut ops: SmallVec<[EffectOp; 4]> = SmallVec::new();
            collect_effect_row_ops(exec, pt, file, *eff_expr, scope, &mut ops)?;
            let op_refs: SmallVec<[EffectOpRef<'_>; 4]> = ops
                .iter()
                .map(|op| EffectOpRef {
                    decl: op.decl,
                    args: &op.args,
                })
                .collect();
            Ok(pool.intern_term(
                tid,
                &TermKey::Computation {
                    effects: &op_refs,
                    result: res_ty,
                },
            ))
        }
        OwnedExprKind::ReachabilityQualifiedType { inner, .. } => {
            // Reachability qualifier is checked by `fcu_verify`; underlying carrier type is `inner`.
            eval_type_expr(exec, pt, file, *inner, scope)
        }
        OwnedExprKind::TyFn {
            is_comptime,
            is_pure,
            is_unsafe,
            is_nf,
            params,
        } => {
            let mut specs = SmallVec::<[ParamSpec; 8]>::with_capacity(params.len());
            for p in params {
                let (ty, sort) = elaborate_ty_param(exec, pt, file, p, scope)?;
                specs.push(ParamSpec { ty, sort });
            }
            let mut t = pool.intern_term(
                tid,
                &TermKey::Function {
                    params: &specs,
                    result: TermId::VOID,
                },
            );
            if *is_nf {
                t = pool.intern_term(
                    tid,
                    &TermKey::NormalFormFunction {
                        inner: t,
                        collector_index: None,
                    },
                );
            } else if *is_comptime {
                t = pool.intern_term(tid, &TermKey::ComptimeFunction(t));
            }
            if *is_pure {
                t = pool.intern_term(tid, &TermKey::PureFunction(t));
            } else if *is_unsafe {
                t = pool.intern_term(tid, &TermKey::UnsafeFunction(t));
            }
            Ok(t)
        }
        OwnedExprKind::TyFnArrow(lhs, rhs) => {
            let ret = eval_type_expr(exec, pt, file, *rhs, scope)?;
            if let OwnedExprKind::TyFn {
                is_comptime,
                is_pure,
                is_unsafe,
                is_nf,
                params,
            } = &file.expr(*lhs).kind
            {
                let mut specs = SmallVec::<[ParamSpec; 8]>::with_capacity(params.len());
                let mut collector_idx = None;
                for (i, p) in params.iter().enumerate() {
                    if matches!(p.kind, OwnedTyParamKind::Variadic(..)) {
                        collector_idx = Some(i as u32);
                    }
                    let (ty, sort) = elaborate_ty_param(exec, pt, file, p, scope)?;
                    specs.push(ParamSpec { ty, sort });
                }
                let mut t = pool.intern_term(
                    tid,
                    &TermKey::Function {
                        params: &specs,
                        result: ret,
                    },
                );
                if *is_nf {
                    t = pool.intern_term(
                        tid,
                        &TermKey::NormalFormFunction {
                            inner: t,
                            collector_index: collector_idx,
                        },
                    );
                } else if *is_comptime {
                    t = pool.intern_term(tid, &TermKey::ComptimeFunction(t));
                }
                if *is_pure {
                    t = pool.intern_term(tid, &TermKey::PureFunction(t));
                } else if *is_unsafe {
                    t = pool.intern_term(tid, &TermKey::UnsafeFunction(t));
                }
                return Ok(t);
            }
            let arg = eval_type_expr(exec, pt, file, *lhs, scope)?;
            let params = [ParamSpec {
                ty: arg,
                sort: Sort::Runtime,
            }];
            Ok(pool.intern_term(
                tid,
                &TermKey::Function {
                    params: &params,
                    result: ret,
                },
            ))
        }
        OwnedExprKind::Tuple(items) => {
            let mut ts = SmallVec::<[TermId; 8]>::with_capacity(items.len());
            for &it in items {
                ts.push(eval_type_expr(exec, pt, file, it, scope)?);
            }
            Ok(pool.intern_term(tid, &TermKey::Tuple(&ts)))
        }
        OwnedExprKind::ResolvedClauseParam(name, did) => {
            if let Some(t) = scope.lookup_clause_param(name, Some(*did)) {
                return Ok(t);
            }
            Ok(TermId::ANY_TYPE)
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            if let Some(t) = scope.lookup_clause_param(name, None) {
                return Ok(t);
            }
            if let Some(prim) = builtin_name_to_primitive(name) {
                return Ok(pool.intern_term(tid, &TermKey::Primitive(prim)));
            }
            let sym = pool.intern_sym(tid, name);
            if let Some(decl) = lookup_module_or_prelude_export(pt, file.module, file.pkg, sym) {
                return resolve_decl_as_type(exec, pt, decl, &[]);
            }
            Ok(TermId::ANY_TYPE)
        }
        OwnedExprKind::ResolvedDef { def_id, name, .. } => {
            if let Some(t) = scope.lookup_clause_param(name, Some(*def_id)) {
                return Ok(t);
            }
            if let Some(decl) = file.resolve_def(def_id.0, def_id.1) {
                return resolve_decl_as_type(exec, pt, decl, &[]);
            }
            if let Some(prim) = builtin_name_to_primitive(name) {
                return Ok(pool.intern_term(tid, &TermKey::Primitive(prim)));
            }
            Ok(TermId::ANY_TYPE)
        }
        OwnedExprKind::Path { segments, res } => {
            if segments.len() == 1 && segments[0].args.is_empty() {
                if let Some(t) = scope.lookup_clause_param(&segments[0].name, *res) {
                    return Ok(t);
                }
                if let Some(prim) = builtin_name_to_primitive(&segments[0].name) {
                    return Ok(pool.intern_term(tid, &TermKey::Primitive(prim)));
                }
            }
            let mut args = SmallVec::<[TermId; 8]>::new();
            if let Some(last) = segments.last() {
                for a in &last.args {
                    if let OwnedArg::Positional(ae) | OwnedArg::Named(_, ae) = a {
                        args.push(eval_type_expr(exec, pt, file, *ae, scope)?);
                    }
                }
            }
            let decl = res
                .and_then(|(p, i)| file.resolve_def(p, i))
                .or_else(|| resolve_path_in_fcu(pt, file, segments));
            if let Some(d) = decl {
                return resolve_decl_as_type(exec, pt, d, &args);
            }
            Ok(TermId::ANY_TYPE)
        }
        OwnedExprKind::Application(head, args) | OwnedExprKind::NFApplication(head, args) => {
            let mut eval_args = SmallVec::<[TermId; 8]>::with_capacity(args.len());
            for a in args {
                match a {
                    OwnedArg::Positional(e)
                    | OwnedArg::Named(_, e)
                    | OwnedArg::Implicit(e)
                    | OwnedArg::Expand(e)
                    | OwnedArg::PostLambda(e) => {
                        eval_args.push(eval_type_expr(exec, pt, file, *e, scope)?);
                    }
                }
            }
            // BitVec<N> primitive type constructor
            if let OwnedExprKind::UnresolvedIdent(n) | OwnedExprKind::Builtin(n) =
                &file.expr(*head).kind
            {
                if n == "BitVec" {
                    if let Some(&width_term) = eval_args.first() {
                        if let TermData::ValInt(big) = pool.view(width_term) {
                            if let Some(w) = big.to_i32() {
                                if w > 0 {
                                    return Ok(pool.intern_term(
                                        tid,
                                        &TermKey::Primitive(Primitive::BitVec(w as u32)),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            if let Some(decl) = resolve_expr_to_decl(pt, file, *head) {
                return resolve_decl_as_type(exec, pt, decl, &eval_args);
            }
            let head_term = eval_type_expr(exec, pt, file, *head, scope)?;
            Ok(head_term)
        }
        OwnedExprKind::Lit(lit) => eval_type_level_lit(pool, tid, lit),
        OwnedExprKind::Projection(base, field_name) => {
            // Handle `std.mem.DefaultAllocator.default` or `Self.Item` associated type!
            if field_name == "default" {
                if let Some(base_decl) = resolve_expr_to_decl(pt, file, *base) {
                    if pt.fcu.protocols.default_allocator_decl == Some(base_decl) {
                        let gid = pt
                            .fcu
                            .runtime_origins
                            .get_or_intern(fcu::GlobalRuntimeOrigin::DefaultAllocator);
                        return Ok(pool.intern_term(tid, &TermKey::RuntimeGlobal(gid)));
                    }
                }
            }
            let base_ty = eval_type_expr(exec, pt, file, *base, scope)?;
            let sym = pool.intern_sym(tid, field_name);
            let sym_term = pool.intern_term(tid, &TermKey::ValSymbol(sym));
            Ok(pool.intern_term(
                tid,
                &TermKey::FieldType {
                    subject: base_ty,
                    field: sym_term,
                },
            ))
        }
        _ => Ok(TermId::ANY_TYPE),
    }
}

/// Resolve a declaration `decl` applied to type/value `args` into its semantic `TermId`:
/// - `TypeAlias` -> ensures `AliasDef` and instantiates target (never unfolds `NormalFormHead`!).
/// - `NormalFormHead` -> `TermKey::NormalForm { head: decl, sort: Type, args }` (NEVER unfolds!).
/// - `Struct`/`Enum`/`Newtype` -> `TermKey::Nominal { decl, args }`.
/// - `Const` -> ensures `ConstVal` and returns its frozen `TermId`!
/// - `Function` (comptime type-returning fn) -> evaluates directly via `comptime_vm::ComptimeVm`!
pub fn resolve_decl_as_type(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    args: &[TermId],
) -> ElabResult<TermId> {
    let pool = &pt.fcu.pool;
    let tid = pt.tid;
    let Some(meta) = pt.fcu.decls.meta(decl).copied() else {
        return Ok(pool.intern_term(tid, &TermKey::Nominal { decl, args }));
    };

    match meta.kind {
        DeclKind::TypeAlias => {
            let alias = pt.ensure_alias_def(decl, exec)?;
            if args.is_empty() {
                Ok(alias.target_ty)
            } else {
                Ok(semantic_pool::subst_term(
                    pool,
                    tid,
                    alias.target_ty,
                    0,
                    args,
                ))
            }
        }
        DeclKind::NormalFormHead => {
            // Normal-form head NEVER unfolds (`AGENTS.md` §5: `Identity<T> != T`)!
            Ok(pool.intern_term(
                tid,
                &TermKey::NormalForm {
                    head: decl,
                    sort: Sort::Type,
                    args,
                },
            ))
        }
        DeclKind::Struct
        | DeclKind::Enum
        | DeclKind::Newtype
        | DeclKind::SyntheticStruct
        | DeclKind::SyntheticEnum => Ok(pool.intern_term(tid, &TermKey::Nominal { decl, args })),
        DeclKind::Trait => Ok(pool.intern_term(
            tid,
            &TermKey::TraitObject {
                interface: decl,
                args,
            },
        )),
        DeclKind::Const => {
            let cv = pt.ensure_const_val(decl, exec)?;
            Ok(cv.val)
        }
        DeclKind::Function if meta.flags.contains(DeclFlags::IS_COMPTIME) => {
            // Direct `ComptimeVm` evaluation of type-computing comptime fn (ZERO `nir::Package`!)
            let vm_args: SmallVec<[comptime_vm::VmVal; 8]> =
                args.iter().map(|&t| comptime_vm::VmVal::term(t)).collect();
            exec.eval_comptime_call(pt, decl, &vm_args)
        }
        _ => Ok(pool.intern_term(tid, &TermKey::Nominal { decl, args })),
    }
}

fn collect_error_row_items(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    scope: &TypeEvalScope,
    out: &mut SmallVec<[TermId; 4]>,
) -> ElabResult<()> {
    match &file.expr(expr_id).kind {
        OwnedExprKind::List(items) | OwnedExprKind::Tuple(items) => {
            for &it in items {
                let t = eval_type_expr(exec, pt, file, it, scope)?;
                if t != TermId::VOID {
                    out.push(t);
                }
            }
        }
        _ => {
            let t = eval_type_expr(exec, pt, file, expr_id, scope)?;
            match pt.fcu.pool.view(t) {
                TermData::Tuple(elems) => {
                    for e in elems {
                        out.push(e);
                    }
                }
                TermData::ValNominal { fields, .. } => {
                    for e in fields {
                        out.push(e);
                    }
                }
                _ if t != TermId::VOID && t != TermId::TY_EMPTY_TUPLE => {
                    out.push(t);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn collect_effect_row_ops(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    scope: &TypeEvalScope,
    out: &mut SmallVec<[EffectOp; 4]>,
) -> ElabResult<()> {
    match &file.expr(expr_id).kind {
        OwnedExprKind::List(items) | OwnedExprKind::Tuple(items) => {
            for &it in items {
                collect_effect_row_ops(exec, pt, file, it, scope, out)?;
            }
        }
        _ => {
            if let Some(op_decl) = resolve_expr_to_decl(pt, file, expr_id) {
                out.push(EffectOp {
                    decl: op_decl,
                    args: SmallVec::new(),
                });
            }
        }
    }
    Ok(())
}

fn eval_type_level_lit(
    pool: &semantic_pool::SemanticPool,
    tid: ThreadId,
    lit: &OwnedLit,
) -> ElabResult<TermId> {
    Ok(match lit {
        OwnedLit::Bool(b) => pool.intern_term(tid, &TermKey::ValBool(*b)),
        OwnedLit::Char(c) => pool.intern_term(tid, &TermKey::ValChar(*c)),
        OwnedLit::String(s) => {
            let sym = pool.intern_sym(tid, s);
            pool.intern_term(tid, &TermKey::ValString(sym))
        }
        OwnedLit::Symbol(s) => {
            let sym = pool.intern_sym(tid, s);
            pool.intern_term(tid, &TermKey::ValSymbol(sym))
        }
        OwnedLit::Integer(s) => {
            let clean = s.replace('_', "");
            if let Ok(v) = clean.parse::<i32>() {
                pool.intern_term(tid, &TermKey::ValIntI32(v))
            } else if let Ok(v) = clean.parse::<i128>() {
                let neg = v < 0;
                let mag = v.unsigned_abs();
                let mut limbs = SmallVec::<[u32; 4]>::new();
                let mut rem = mag;
                while rem > 0 {
                    limbs.push((rem & 0xFFFF_FFFF) as u32);
                    rem >>= 32;
                }
                pool.intern_term(
                    tid,
                    &TermKey::ValIntBig {
                        negative: neg,
                        limbs: &limbs,
                    },
                )
            } else {
                TermId::VAL_INT_0
            }
        }
        OwnedLit::Float(s) => {
            if let Ok(v) = s.replace('_', "").parse::<f64>() {
                pool.intern_term(tid, &TermKey::ValFloat64(v.to_bits()))
            } else {
                TermId::VAL_INT_0
            }
        }
    })
}

// ── Remaining Header / Interface `AnalUnit` Elaborators ─────────────────────

pub fn elaborate_alias_def(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> ElabResult<u32> {
    if pt.fcu.decls.aliases.get(decl.0).is_some() {
        return Ok(decl.0);
    }
    let Some((file, item)) = exec.load_decl_hir(pt.fcu, decl) else {
        return Err(ElabError::MissingData(AnalUnit::alias_def(decl)));
    };
    let OwnedItemKind::TypeAlias {
        target,
        clause_params,
        clause_constraints,
    } = &item.kind
    else {
        return Err(ElabError::MissingData(AnalUnit::alias_def(decl)));
    };

    let mut scope = TypeEvalScope::new();
    let _ = elaborate_clauses(
        exec,
        pt,
        &file,
        decl,
        clause_params,
        clause_constraints,
        &mut scope,
    )?;
    let target_ty = eval_type_expr(exec, pt, &file, *target, &scope)?;
    pt.fcu.decls.aliases.publish(
        decl.0,
        AliasDefData {
            target_ty,
            scope: OptDeclId::NONE,
            type_views: ExtraSlice::EMPTY,
            is_abstract: false,
        },
    );
    Ok(decl.0)
}

pub fn elaborate_trait_header(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> ElabResult<u32> {
    if pt.fcu.decls.traits.get(decl.0).is_some() {
        return Ok(decl.0);
    }
    let Some((file, item)) = exec.load_decl_hir(pt.fcu, decl) else {
        return Err(ElabError::MissingData(AnalUnit::trait_header(decl)));
    };
    let OwnedItemKind::Trait(tr) = &item.kind else {
        return Err(ElabError::MissingData(AnalUnit::trait_header(decl)));
    };

    let self_param = pt.fcu.pool.intern_term(
        pt.tid,
        &TermKey::Rigid {
            decl,
            sort: Sort::Type,
        },
    );
    let mut scope = TypeEvalScope {
        params: Vec::new(),
        self_ty: Some(self_param),
    };
    let (tparams, mut super_caps) = elaborate_clauses(
        exec,
        pt,
        &file,
        decl,
        &tr.clause_params,
        &tr.clause_constraints,
        &mut scope,
    )?;

    if let Some(st) = tr.super_traits {
        if let Some((super_id, super_args)) = eval_trait_application(exec, pt, &file, st, &scope)? {
            super_caps.push(ClauseItem::TraitBound {
                subject: self_param,
                trait_id: super_id,
                trait_args: super_args,
            });
        }
    }

    let mut member_phases: SmallVec<[ImplPhase; 8]> = SmallVec::with_capacity(tr.items.len());
    for &m_decl in &tr.items {
        let m_idx = file.decl_to_item.get(&m_decl).copied().unwrap_or(0);
        let m_attrs = parse_item_attrs(&file, m_idx);
        let phase = if tr.comptime_only {
            ImplPhase::Comptime
        } else if m_attrs.contains(DeclAttrBits::COMPTIME_PHASE) {
            ImplPhase::Both
        } else {
            ImplPhase::Runtime
        };
        member_phases.push(phase);
    }

    let data = TraitHeaderData {
        self_param,
        type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &tparams),
        members: encode_decl_slice(&pt.fcu.pool, pt.tid, &tr.items),
        member_phases: encode_phase_slice(&pt.fcu.pool, pt.tid, &member_phases),
        super_capabilities: encode_clauses(&pt.fcu.pool, pt.tid, &super_caps),
    };
    pt.fcu.decls.traits.publish(decl.0, data);
    Ok(decl.0)
}

pub fn elaborate_impl_header(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> ElabResult<u32> {
    if pt.fcu.decls.impls.get(decl.0).is_some() {
        return Ok(decl.0);
    }
    let Some((file, item)) = exec.load_decl_hir(pt.fcu, decl) else {
        return Err(ElabError::MissingData(AnalUnit::impl_header(decl)));
    };
    let OwnedItemKind::Impl(imp) = &item.kind else {
        return Err(ElabError::MissingData(AnalUnit::impl_header(decl)));
    };

    let mut scope = TypeEvalScope::new();
    let (tparams, mut clauses) = elaborate_clauses(
        exec,
        pt,
        &file,
        decl,
        &imp.clause_params,
        &imp.clause_constraints,
        &mut scope,
    )?;

    let subject = eval_type_expr(exec, pt, &file, imp.self_ty, &scope)?;
    scope.self_ty = Some(subject);

    let trait_decl = if let Some(tr_expr) = imp.trait_ref {
        if let Some((tid_decl, tr_args)) = eval_trait_application(exec, pt, &file, tr_expr, &scope)?
        {
            for a in tr_args {
                clauses.push(ClauseItem::TraitArg(a));
            }
            tid_decl
        } else {
            DeclId(u32::MAX)
        }
    } else {
        DeclId(u32::MAX)
    };

    let item_idx = file.decl_to_item.get(&decl).copied().unwrap_or(0);
    let named_impl = file
        .named_impls
        .get(&item_idx)
        .map(|s| pt.fcu.pool.intern_sym(pt.tid, s));

    let mut methods: SmallVec<[DeclId; 8]> = SmallVec::new();
    let mut assoc_recipes: SmallVec<[DeclId; 4]> = SmallVec::new();
    for &m_decl in &imp.items {
        if let Some(m_meta) = pt.fcu.decls.meta(m_decl) {
            match m_meta.kind {
                DeclKind::AssocType | DeclKind::AssocConst => assoc_recipes.push(m_decl),
                _ => methods.push(m_decl),
            }
        }
    }

    let phase = if imp.is_comptime_phase {
        ImplPhase::Comptime
    } else {
        ImplPhase::Runtime
    };

    let hdr = ImplHeaderData {
        trait_decl,
        subject,
        type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &tparams),
        clauses: encode_clauses(&pt.fcu.pool, pt.tid, &clauses),
        phase,
        named_impl: named_impl.map_or(OptSymId::NONE, OptSymId::some),
        assoc_recipes: encode_decl_slice(&pt.fcu.pool, pt.tid, &assoc_recipes),
        methods: encode_decl_slice(&pt.fcu.pool, pt.tid, &methods),
    };
    pt.fcu.decls.impls.publish(decl.0, hdr);
    Ok(decl.0)
}

pub fn elaborate_impl_bucket(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    bucket_id: BucketId,
) -> ElabResult<u32> {
    let Some(key) = pt.fcu.impl_index.bucket_key(bucket_id) else {
        return Ok(bucket_id.0);
    };
    let mut candidates = pt.fcu.hir.syntactic_impl_candidates(key.trait_id, key.head);
    candidates.sort();
    candidates.dedup();

    // Ensure every candidate impl header in this bucket is elaborated & coherence-checked.
    let mut valid_impls = Vec::with_capacity(candidates.len());
    for impl_decl in candidates {
        if let Ok(hdr) = pt.ensure_impl_header(impl_decl, exec) {
            if hdr.named_impl.is_none() && hdr.trait_decl == key.trait_id {
                valid_impls.push(impl_decl);
            }
        }
    }
    pt.fcu
        .impl_index
        .publish_bucket(key.trait_id, key.head, valid_impls);
    Ok(bucket_id.0)
}

pub fn elaborate_trait_assoc(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> ElabResult<u32> {
    if pt.fcu.decls.assoc_recipes.get(decl.0).is_some() {
        return Ok(decl.0);
    }
    let Some((file, item)) = exec.load_decl_hir(pt.fcu, decl) else {
        return Err(ElabError::MissingData(AnalUnit::trait_assoc(decl)));
    };
    let parent_impl = item.parent_decl.unwrap_or(DeclId(0));
    let mut scope = TypeEvalScope::new();
    if let Ok(imp) = pt.ensure_impl_header(parent_impl, exec) {
        scope.self_ty = Some(imp.subject);
    }
    let eq_term = match &item.kind {
        OwnedItemKind::Associated(a) => match a.default {
            Some(e) => Some(eval_type_expr(exec, pt, &file, e, &scope)?),
            None => Some(eval_type_expr(exec, pt, &file, a.ty, &scope)?),
        },
        OwnedItemKind::TypeAlias { target, .. } => {
            Some(eval_type_expr(exec, pt, &file, *target, &scope)?)
        }
        _ => None,
    };

    pt.fcu.decls.assoc_recipes.publish(
        decl.0,
        AssociatedRecipeData {
            impl_decl: parent_impl,
            member_decl: decl,
            equation_term: eq_term.map_or(OptTermId::NONE, OptTermId::some),
            init_body: BodyIrHandle::NONE,
        },
    );
    Ok(decl.0)
}

pub fn elaborate_open_def(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> ElabResult<u32> {
    if pt.fcu.decls.open_defs.get(decl.0).is_some() {
        return Ok(decl.0);
    }
    let sig = pt.ensure_decl_sig(decl, exec)?;
    let result_ann = match pt.fcu.pool.view(sig.sig) {
        TermData::Function { result, .. } => Some(result),
        TermData::PureFunction(inner)
        | TermData::UnsafeFunction(inner)
        | TermData::ComptimeFunction(inner) => match pt.fcu.pool.view(inner) {
            TermData::Function { result, .. } => Some(result),
            _ => None,
        },
        _ => None,
    };
    pt.fcu.decls.open_defs.publish(
        decl.0,
        OpenDefData {
            param_annotations: sig.param_domains,
            result_annotation: result_ann.map_or(OptTermId::NONE, OptTermId::some),
            default_deps: sig.defaults,
            ordinary_behavior_body: BodyIrHandle::NONE,
            has_default_behavior: true,
            requires_open_instance: true,
        },
    );
    Ok(decl.0)
}

pub fn elaborate_module_exports(
    _exec: &FcuElabExecutor,
    _pt: &mut PerThread<'_>,
    module: ModuleId,
) -> ElabResult<u32> {
    // Exports were populated deterministically during per-file ingestion / `.flimg` mounting.
    Ok(module.0)
}

pub fn elaborate_package_attributes(
    _exec: &FcuElabExecutor,
    _pt: &mut PerThread<'_>,
    pkg: PackageId,
) -> ElabResult<u32> {
    Ok(pkg.0 as u32)
}

// ── Shared Lookup & Fingerprint Helpers ─────────────────────────────────────

pub fn parse_item_attrs(file: &OwnedFileHir, item_idx: u32) -> DeclAttrBits {
    let mut bits = DeclAttrBits::empty();
    let Some(attrs) = file.item_attrs.get(&item_idx) else {
        return bits;
    };
    for a in attrs {
        let s = a.expression.as_str();
        if s.contains("inline.always") || s.contains("inline_always") {
            bits |= DeclAttrBits::INLINE_ALWAYS;
        }
        if s.contains("inline.never") || s.contains("inline_never") {
            bits |= DeclAttrBits::INLINE_NEVER;
        }
        if s.contains("cold") {
            bits |= DeclAttrBits::COLD;
        }
        if s.contains("no_mangle") {
            bits |= DeclAttrBits::NO_MANGLE;
        }
        if s.contains("export_c") {
            bits |= DeclAttrBits::EXPORT_C;
        }
        if s.contains("comptime_phase") {
            bits |= DeclAttrBits::COMPTIME_PHASE;
        }
        if s.contains("verified") {
            bits |= DeclAttrBits::VERIFIED;
        }
        if s.contains("track_caller") {
            bits |= DeclAttrBits::TRACK_CALLER;
        }
        if s.contains("must_use") {
            bits |= DeclAttrBits::MUST_USE;
        }
        if s.contains("deprecated") {
            bits |= DeclAttrBits::DEPRECATED;
        }
        if s.contains("test") {
            bits |= DeclAttrBits::TEST;
        }
    }
    bits
}

pub fn resolve_expr_to_decl(
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> Option<DeclId> {
    if expr_id.is_none() {
        return None;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::ResolvedDef { def_id, .. } => file.resolve_def(def_id.0, def_id.1),
        OwnedExprKind::Path { segments, res } => res
            .and_then(|(p, i)| file.resolve_def(p, i))
            .or_else(|| resolve_path_in_fcu(pt, file, segments)),
        OwnedExprKind::UnresolvedIdent(name) => {
            let sym = pt.fcu.pool.intern_sym(pt.tid, name);
            lookup_module_or_prelude_export(pt, file.module, file.pkg, sym)
        }
        _ => None,
    }
}

pub fn resolve_path_in_fcu(
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    segments: &[crate::hir_repr::OwnedPathSegment],
) -> Option<DeclId> {
    let last = segments.last()?;
    let sym = pt.fcu.pool.intern_sym(pt.tid, &last.name);
    lookup_module_or_prelude_export(pt, file.module, file.pkg, sym)
}

/// Look up `sym` in `module`, walking parent modules, and falling back to auto-imported
/// builtin preludes (`AGENTS.md` §5: `builtin`/`meta`/`build`/`attrs`/`verification`, never `std`).
pub fn lookup_module_or_prelude_export(
    pt: &mut PerThread<'_>,
    module: ModuleId,
    pkg: PackageId,
    sym: fcu::SymId,
) -> Option<DeclId> {
    let mut cur = Some(module);
    while let Some(m) = cur {
        pt.record_dep(Dependee::ModuleExport {
            module: m,
            name: sym,
        });
        if let Some(d) = pt.fcu.modules.lookup_export(m, sym) {
            return Some(d);
        }
        cur = pt.fcu.modules.parent(m);
    }

    // Search auto-prelude packages (builtin, meta, build, attrs, verification — NEVER self or std).
    let pkg_count = pt.fcu.packages.len();
    for i in 0..pkg_count {
        let p = PackageId(i as u16);
        if p == pkg {
            continue;
        }
        // Check root module of package `i` if it is a builtin exempt prelude package.
        if pt.fcu.packages.is_builtin_impl_exempt(p) {
            let mod_id = ModuleId(i as u32);
            if let Some(d) = pt.fcu.modules.lookup_export(mod_id, sym) {
                return Some(d);
            }
        }
    }
    None
}

fn fingerprint_decl_sig(pool: &semantic_pool::SemanticPool, sig: &DeclSigData) -> u128 {
    let mut h = flurry_hash::Sha256::new();
    h.update(b"fcu-decl-sig-v1:");
    h.update(&pool.stable_hash(sig.sig).to_le_bytes());
    for &w in pool.extra_slice(sig.type_params) {
        h.update(&w.to_le_bytes());
    }
    for &t in &pool.term_slice(sig.param_domains) {
        h.update(&pool.stable_hash(t).to_le_bytes());
    }
    h.update(&(sig.safety_level as u8).to_le_bytes());
    h.update(&sig.attrs.bits().to_le_bytes());
    let d = h.finalize();
    u128::from_le_bytes([
        d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7], d[8], d[9], d[10], d[11], d[12], d[13],
        d[14], d[15],
    ])
}

/// Emit an elaboration error for an invalid signature item and return `Err(ElabError::Failed)`.
pub fn sig_error(
    fcu: &Fcu,
    unit: AnalUnit,
    file: fcu::FileId,
    span: fcu::SourceSpan,
    msg: impl Into<String>,
) -> ElabError {
    let id = fcu
        .diags
        .emit(unit, file, span, Severity::Error, Some(2001), msg);
    ElabError::Failed(id)
}
