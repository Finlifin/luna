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

use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AliasDefData, AnalUnit, AssociatedRecipeData, BodyIrHandle, BucketId, ContractBoundary,
    ContractData, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclSigData, Dependee, ElabError,
    ElabResult, ExtraSlice, Fcu, ImplHeaderData, ImplPhase, ModuleId, OpenDefData, OptDeclId,
    OptSymId, OptTermId, PackageId, PerThread, SafetyLevel, Severity, Sort, SourceSpan, TermId,
    ThreadId, TraitHeaderData,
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
    /// Runtime argument occurrences bound before evaluating the enclosing
    /// type. File-local IDs must never escape this evaluation.
    pub runtime_inputs: Vec<(fcu::FileId, OwnedExprId, TermId)>,
    /// Independently known runtime types for runtime input holes (`(hole_term, carrier_ty)`),
    /// e.g. `(Hole(0, Runtime), *ArenaAllocator)` for `.allocator = arena.ref`.
    pub runtime_input_tys: SmallVec<[(TermId, TermId); 4]>,
    /// `(name, optional def_id, term_id, domain_ty, sort)`
    pub params: Vec<(String, Option<(u32, u32)>, TermId, TermId, Sort)>,
    /// Optional `Self` type in scope inside `trait` / `impl` / nominal blocks.
    pub self_ty: Option<TermId>,
    /// Known `TypeHeadKey` refinements seeded from `requires` predicates (e.g. `is_tuple(Tup)`).
    pub known_type_heads: SmallVec<[(TermId, fcu::TypeHeadKey); 4]>,
    /// When true (elaborating optional defaults in `template where`), preserve nullary
    /// `ComptimeCall` defaults unevaluated until actually needed so overridden defaults are skipped.
    pub defer_default_calls: bool,
}

impl TypeEvalScope {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return an independently known runtime/value carrier type for `term` if available
    /// (from local `runtime_input_tys`, `RuntimeGlobal` origin, or lexical `quote` parameter domain).
    pub fn known_arg_type(
        &self,
        exec: &FcuElabExecutor,
        pt: &mut PerThread<'_>,
        term: TermId,
    ) -> Option<TermId> {
        let pool = &pt.fcu.pool;
        for &(hole, ty) in self.runtime_input_tys.iter().rev() {
            if hole == term && ty != TermId::ANY_TYPE {
                return Some(ty);
            }
        }
        if let TermData::RuntimeGlobal(gid) = pool.view(term) {
            return match pt.fcu.runtime_origins.origin(gid) {
                Some(fcu::GlobalRuntimeOrigin::ConstAddr { ty, .. }) => Some(ty),
                Some(fcu::GlobalRuntimeOrigin::StaticAddr(d)) => {
                    let sig = pt.ensure_decl_sig(d, exec).ok()?.sig;
                    Some(pool.intern_term(pt.tid, &TermKey::Pointer(sig)))
                }
                Some(fcu::GlobalRuntimeOrigin::DefaultAllocator) => {
                    let d = pt.fcu.protocols.default_allocator_decl?;
                    let ty = resolve_decl_as_type(exec, pt, d, &[]).ok()?;
                    Some(pool.intern_term(pt.tid, &TermKey::Pointer(ty)))
                }
                None => None,
            };
        }
        if matches!(
            pool.view(term),
            TermData::Bound {
                sort: Sort::Runtime,
                ..
            } | TermData::Rigid {
                sort: Sort::Runtime,
                ..
            }
        ) {
            for (_, _, pterm, dom, sort) in self.params.iter().rev() {
                if *pterm == term && *sort == Sort::Runtime {
                    return Some(match pool.view(*dom) {
                        TermData::Lift(inner) => inner,
                        _ => *dom,
                    });
                }
            }
        }
        None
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

    /// Shift all bound variables in scope by `delta` when entering a `TermData::Function` binder
    /// frame (matching `semantic_pool::runtime_env` and `fcu_tyres::calls` de Bruijn depth rules).
    pub fn shifted_by(
        &self,
        pool: &semantic_pool::SemanticPool,
        tid: ThreadId,
        delta: i32,
    ) -> Self {
        let params = self
            .params
            .iter()
            .map(|(n, did, term, dom, sort)| {
                (
                    n.clone(),
                    *did,
                    semantic_pool::shift_bound(pool, tid, *term, delta, 0),
                    semantic_pool::shift_bound(pool, tid, *dom, delta, 0),
                    *sort,
                )
            })
            .collect();
        let self_ty = self
            .self_ty
            .map(|st| semantic_pool::shift_bound(pool, tid, st, delta, 0));
        let known_type_heads = self
            .known_type_heads
            .iter()
            .map(|&(t, head)| (semantic_pool::shift_bound(pool, tid, t, delta, 0), head))
            .collect();
        Self {
            params,
            self_ty,
            known_type_heads,
            runtime_inputs: self.runtime_inputs.clone(),
            runtime_input_tys: self.runtime_input_tys.clone(),
            defer_default_calls: self.defer_default_calls,
        }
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

    let attrs =
        crate::attributes::ensure(exec, pt, &file, decl)?.map_or(DeclAttrBits::empty(), |a| a.2);
    check_target_feature_inline_conflict(
        pt.fcu,
        AnalUnit::decl_sig(decl),
        file.file_id,
        item.span,
        decl,
        attrs,
    )?;
    if attrs.contains(DeclAttrBits::VALUE_RECEIVER) {
        let trait_method = pt
            .fcu
            .decls
            .meta(decl)
            .filter(|m| !m.flags.contains(DeclFlags::IS_COMPTIME))
            .and_then(|m| m.parent.get())
            .and_then(|parent| pt.fcu.decls.meta(parent))
            .is_some_and(|m| m.kind == DeclKind::Trait);
        if !trait_method
            || !matches!(
                item.kind,
                OwnedItemKind::Fn(..) | OwnedItemKind::FnDeclaration(_)
            )
        {
            return Err(sig_error(
                pt.fcu,
                AnalUnit::decl_sig(decl),
                file.file_id,
                item.span,
                "`^attrs.purity.value_receiver` is only valid on a runtime trait method",
            ));
        }
    }

    let mut scope = TypeEvalScope::new();
    let mut parent_tparams: SmallVec<[ParamDecl; 4]> = SmallVec::new();
    let mut parent_caps: SmallVec<[ClauseItem; 4]> = SmallVec::new();
    // If this declaration is nested inside an `impl` or `trait`, seed `Self` and inherit its
    // lexical clause parameters (`impl Array<T, N> where T, N: usize` -> `T, N` in scope!).
    if let Some(meta) = pt.fcu.decls.meta(decl) {
        if let Some(parent) = meta.parent.get() {
            if let Some(&p_item_idx) = file.decl_to_item.get(&parent) {
                let p_item = &file.items[p_item_idx as usize];
                match &p_item.kind {
                    OwnedItemKind::Impl(imp) => {
                        let (tp, caps) = elaborate_clauses(
                            exec,
                            pt,
                            &file,
                            parent,
                            &imp.clause_params,
                            &imp.clause_constraints,
                            &mut scope,
                        )?;
                        parent_tparams = tp;
                        parent_caps = caps;
                    }
                    OwnedItemKind::Trait(tr) => {
                        let (tp, caps) = elaborate_clauses(
                            exec,
                            pt,
                            &file,
                            parent,
                            &tr.clause_params,
                            &tr.clause_constraints,
                            &mut scope,
                        )?;
                        parent_tparams = tp;
                        parent_caps = caps;
                    }
                    OwnedItemKind::Deriver {
                        clause_params,
                        clause_constraints,
                        ..
                    } => {
                        let self_bound = pt.fcu.pool.intern_term(
                            pt.tid,
                            &TermKey::Bound {
                                depth: 0,
                                index: 0,
                                sort: Sort::Type,
                            },
                        );
                        let self_sym = pt.fcu.pool.intern_sym(pt.tid, "Self");
                        scope.params.push((
                            "Self".to_string(),
                            None,
                            self_bound,
                            TermId::TYPE,
                            Sort::Type,
                        ));
                        scope.self_ty = Some(self_bound);
                        parent_tparams.push(ParamDecl {
                            name: OptSymId::some(self_sym),
                            domain: TermId::TYPE,
                            default_val: TermId::ANY_TYPE,
                            sort: Sort::Type,
                        });
                        let (tp, caps) = elaborate_clauses(
                            exec,
                            pt,
                            &file,
                            parent,
                            clause_params,
                            clause_constraints,
                            &mut scope,
                        )?;
                        parent_tparams.extend(tp);
                        parent_caps.extend(caps);
                    }
                    OwnedItemKind::Struct(st) | OwnedItemKind::Union(st) => {
                        let (tp, caps) = elaborate_clauses(
                            exec,
                            pt,
                            &file,
                            parent,
                            &st.clause_params,
                            &st.clause_constraints,
                            &mut scope,
                        )?;
                        parent_tparams = tp;
                        parent_caps = caps;
                    }
                    OwnedItemKind::Enum(en) => {
                        let (tp, caps) = elaborate_clauses(
                            exec,
                            pt,
                            &file,
                            parent,
                            &en.clause_params,
                            &en.clause_constraints,
                            &mut scope,
                        )?;
                        parent_tparams = tp;
                        parent_caps = caps;
                    }
                    OwnedItemKind::Newtype {
                        clause_params,
                        clause_constraints,
                        ..
                    } => {
                        let (tp, caps) = elaborate_clauses(
                            exec,
                            pt,
                            &file,
                            parent,
                            clause_params,
                            clause_constraints,
                            &mut scope,
                        )?;
                        parent_tparams = tp;
                        parent_caps = caps;
                    }
                    _ => {}
                }
            }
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
                    DeclKind::CodeGenerator => {
                        if scope.self_ty.is_none() {
                            let self_bound = pt.fcu.pool.intern_term(
                                pt.tid,
                                &TermKey::Bound {
                                    depth: 0,
                                    index: 0,
                                    sort: Sort::Type,
                                },
                            );
                            scope.self_ty = Some(self_bound);
                        }
                    }
                    DeclKind::Struct | DeclKind::Enum | DeclKind::Newtype => {
                        let mut self_args: SmallVec<[TermId; 4]> = SmallVec::new();
                        for (i, pd) in parent_tparams.iter().enumerate() {
                            self_args.push(pt.fcu.pool.intern_term(
                                pt.tid,
                                &TermKey::Bound {
                                    depth: 0,
                                    index: i as u32,
                                    sort: pd.sort,
                                },
                            ));
                        }
                        let self_term = pt.fcu.pool.intern_term(
                            pt.tid,
                            &TermKey::Nominal {
                                decl: parent,
                                args: &self_args,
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
        | OwnedItemKind::Effect(fn_sig, _) => elaborate_fn_sig_data(
            exec,
            pt,
            &file,
            decl,
            &item,
            fn_sig,
            attrs,
            &mut scope,
            &parent_tparams,
            &parent_caps,
        )?,
        OwnedItemKind::TestTemplateInstance { span, .. } => {
            let fn_sig = crate::hir_repr::OwnedFnSig {
                params: Vec::new(),
                return_ty: None,
                return_bind: None,
                return_binding_local: None,
                modifiers: crate::hir_repr::OwnedFnModifiers {
                    is_test: true,
                    ..crate::hir_repr::OwnedFnModifiers::default()
                },
                clause_params: Vec::new(),
                clause_constraints: Vec::new(),
                span: *span,
            };
            elaborate_fn_sig_data(
                exec,
                pt,
                &file,
                decl,
                &item,
                &fn_sig,
                attrs,
                &mut scope,
                &parent_tparams,
                &parent_caps,
            )?
        }
        OwnedItemKind::FunctionTemplateInstance {
            template,
            clause_bindings,
            modifiers,
            span,
            ..
        } => elaborate_fn_template_instance_sig(
            exec,
            pt,
            &file,
            decl,
            *template,
            clause_bindings,
            *modifiers,
            *span,
            attrs,
            &mut scope,
        )?,
        OwnedItemKind::WhereTemplate {
            clause_params,
            clause_constraints,
        } => elaborate_where_template_sig(
            exec,
            pt,
            &file,
            decl,
            &item,
            clause_params,
            clause_constraints,
            attrs,
        )?,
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
            // preserves generic NormalFormFunction signature AND its formal parameter metadata
            // (`name`, `domain`, `default_val`, `sort`) with ZERO special-casing!
            let nf_tparams = extract_nf_const_param_decls(exec, pt, &file, *ty, &scope)?;
            let _ = init;
            (
                DeclSigData {
                    sig: declared_ty,
                    type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &nf_tparams),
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
        OwnedItemKind::Struct(s) | OwnedItemKind::Union(s) => {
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
        OwnedItemKind::Deriver {
            params,
            trait_ref,
            clause_params,
            clause_constraints,
            ..
        } => {
            let self_bound = pt.fcu.pool.intern_term(
                pt.tid,
                &TermKey::Bound {
                    depth: 0,
                    index: 0,
                    sort: Sort::Type,
                },
            );
            let self_sym = pt.fcu.pool.intern_sym(pt.tid, "Self");
            scope.params.push((
                "Self".to_string(),
                None,
                self_bound,
                TermId::TYPE,
                Sort::Type,
            ));
            scope.self_ty = Some(self_bound);
            let mut all_tparams: SmallVec<[ParamDecl; 4]> = SmallVec::new();
            all_tparams.push(ParamDecl {
                name: OptSymId::some(self_sym),
                domain: TermId::TYPE,
                default_val: TermId::ANY_TYPE,
                sort: Sort::Type,
            });
            let (tp, mut caps) =
                elaborate_clauses(exec, pt, &file, decl, clause_params, &[], &mut scope)?;
            all_tparams.extend(tp);
            let mut deriver_param_decls: SmallVec<[ParamDecl; 4]> =
                SmallVec::with_capacity(params.len());
            for (p_idx, p) in params.iter().enumerate() {
                let (pty, sort) = elaborate_ty_param(exec, pt, &file, &p.ty, &scope)?;
                let p_sym = pt.fcu.pool.intern_sym(pt.tid, &p.name);
                let bound_idx = all_tparams.len() as u32 + p_idx as u32;
                let p_bound = pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::Bound {
                        depth: 0,
                        index: bound_idx,
                        sort: Sort::ComptimeValue,
                    },
                );
                scope
                    .params
                    .push((p.name.clone(), None, p_bound, pty, Sort::ComptimeValue));
                let default_val = match &p.ty.kind {
                    OwnedTyParamKind::Optional(_, _, def_e) => {
                        eval_type_expr(exec, pt, &file, *def_e, &scope).unwrap_or(TermId::ANY_TYPE)
                    }
                    _ => TermId::ANY_TYPE,
                };
                deriver_param_decls.push(ParamDecl {
                    name: OptSymId::some(p_sym),
                    domain: pty,
                    default_val,
                    sort,
                });
            }
            for c in clause_constraints {
                if let OwnedClauseConstraintKind::Requires(expr_id) = c.kind {
                    extract_type_clauses(exec, pt, &file, expr_id, &mut scope, &mut caps)?;
                }
            }
            let target_sig = if let Some((td, targs)) =
                eval_trait_application(exec, pt, &file, *trait_ref, &scope)?
            {
                // Default derivation strategies (`^attrs.derivation.default`) must be defined
                // in the trait's defining package (or both in the 6 builtin packages).
                let is_default_deriver = attrs.contains(fcu::DeclAttrBits::DERIVE_STRATEGY);
                if is_default_deriver {
                    let deriver_pkg = pt.fcu.decls.meta(decl).map(|m| m.pkg);
                    let trait_pkg = pt.fcu.decls.meta(td).map(|m| m.pkg);
                    let both_builtin = deriver_pkg.is_some_and(|dp| {
                        pt.fcu
                            .protocols
                            .builtin_implementation_packages
                            .contains(&dp)
                    }) && trait_pkg.is_some_and(|tp| {
                        pt.fcu
                            .protocols
                            .builtin_implementation_packages
                            .contains(&tp)
                    });
                    if deriver_pkg != trait_pkg && !both_builtin {
                        let item_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
                        return Err(sig_error(
                            pt.fcu,
                            AnalUnit::decl_sig(decl),
                            item_file,
                            item.span,
                            "orphan default derivation strategy: `^attrs.derivation.default` must be defined in the trait's package",
                        ));
                    }
                }
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::TraitObject {
                        interface: td,
                        args: &targs,
                    },
                )
            } else {
                TermId::VOID
            };
            (
                DeclSigData {
                    sig: target_sig,
                    type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &all_tparams),
                    normal_params: encode_param_decls(&pt.fcu.pool, pt.tid, &deriver_param_decls),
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
    let fp = fingerprint_decl_sig(
        &pt.fcu.pool,
        &sig_data,
        pt.fcu.decls.effect_catch_slots.get(decl.0).copied(),
    );
    pt.fcu.deps.set_fingerprint(Dependee::DeclSig(decl), fp);

    Ok(decl.0)
}

// After collecting the complete where-clause, check that a type
// parameter projection has a unique source, including trait arguments.
// Keep the unqualified FieldType term for dependent equality constraints
// and defer reduction until instantiation.
// Value parameter fields belong to dependent expression elaboration.
fn resolve_projection(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    sym: fcu::SymId,
    mut pending: Vec<(DeclId, Vec<TermId>, Vec<DeclId>)>,
) -> Result<(DeclId, DeclId, Vec<TermId>), String> {
    let pool = &pt.fcu.pool;
    let mut seen = std::collections::HashSet::new();
    let mut selected = None;
    while let Some((interface, args, mut ancestry)) = pending.pop() {
        if ancestry.contains(&interface) {
            continue;
        }
        ancestry.push(interface);
        if !seen.insert((interface, args.clone())) {
            continue;
        }
        let Ok(tr) = pt.ensure_trait_header(interface, exec).copied() else {
            return Err("cannot resolve trait header for associated member".into());
        };
        if let Some(member) = fcu_tyres::decode_decl_slice(pool, tr.members)
            .into_iter()
            .find(|&id| {
                pt.fcu.decls.meta(id).is_some_and(|m| {
                    m.name == sym && matches!(m.kind, DeclKind::AssocType | DeclKind::AssocConst)
                })
            })
        {
            let projection = (interface, member, args);
            if selected.as_ref().is_some_and(|old| *old != projection) {
                return Err(format!(
                    "ambiguous associated member `{}`",
                    pool.sym_str(sym)
                ));
            }
            selected = Some(projection);
            continue;
        }
        for cap in fcu_tyres::decode_clauses(pool, tr.super_capabilities) {
            if let ClauseItem::TraitBound {
                subject: base,
                trait_id,
                trait_args,
            } = cap
                && base == tr.self_param
            {
                pending.push((
                    trait_id,
                    trait_args
                        .iter()
                        .map(|&a| semantic_pool::subst_term(pool, pt.tid, a, 0, &args))
                        .collect(),
                    ancestry.clone(),
                ));
            }
        }
    }
    selected.ok_or_else(|| {
        format!(
            "no trait bound supplies associated member `{}`",
            pool.sym_str(sym)
        )
    })
}

fn projection_source(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    ty: TermId,
    capabilities: &[ClauseItem],
    depth: u32,
) -> Result<TermId, String> {
    let pool = &pt.fcu.pool;
    if ty.is_preinterned() || capabilities.is_empty() {
        return Ok(ty);
    }
    if let TermData::FieldType { subject, field } = pool.view(ty)
        && let TermData::Bound {
            depth: d,
            index,
            sort: Sort::Type,
        } = pool.view(subject)
        && d == depth
        && let TermData::ValSymbol(sym) = pool.view(field)
    {
        let mut pending = Vec::new();
        for cap in capabilities {
            if let ClauseItem::TraitBound {
                subject: root,
                trait_id,
                trait_args,
            } = cap
                && matches!(pool.view(*root), TermData::Bound { depth: 0, index: i, sort: Sort::Type } if i == index)
            {
                pending.push((*trait_id, trait_args.to_vec(), Vec::<DeclId>::new()));
            }
        }
        if pending.is_empty() {
            return Ok(ty);
        }
        let (interface, member, args) = resolve_projection(exec, pt, sym, pending)?;
        let args: Vec<_> = args
            .into_iter()
            .map(|arg| semantic_pool::shift_bound(pool, pt.tid, arg, depth as i32, 0))
            .collect();
        return Ok(pool.intern_term(
            pt.tid,
            &TermKey::AssociatedType {
                interface,
                member,
                subject,
                args: &args,
            },
        ));
    }
    Ok(ty)
}

fn check_signature_projections(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    ty: TermId,
    capabilities: &[ClauseItem],
    depth: u32,
) -> Result<(), String> {
    if ty.is_preinterned() || capabilities.is_empty() {
        return Ok(());
    }
    projection_source(exec, pt, ty, capabilities, depth)?;
    let pool = &pt.fcu.pool;
    let mut result = Ok(());
    semantic_pool::runtime_env::map_term_children(pool, pt.tid, ty, |child, extra| {
        if result.is_ok() {
            result = check_signature_projections(exec, pt, child, capabilities, depth + extra);
        }
        child
    });
    result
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
    parent_tparams: &[ParamDecl],
    parent_caps: &[ClauseItem],
) -> ElabResult<(DeclSigData, Option<ContractData>)> {
    let (fn_tparams, fn_caps) =
        elaborate_clauses(exec, pt, file, decl, &fn_sig.clause_params, &[], scope)?;
    let mut type_params: SmallVec<[ParamDecl; 4]> =
        SmallVec::with_capacity(parent_tparams.len() + fn_tparams.len());
    type_params.extend_from_slice(parent_tparams);
    type_params.extend_from_slice(&fn_tparams);
    let mut capabilities: SmallVec<[ClauseItem; 4]> =
        SmallVec::with_capacity(parent_caps.len() + fn_caps.len());
    capabilities.extend(parent_caps.iter().cloned());
    capabilities.extend(fn_caps);

    // Inside `TermData::Function { params, result }`, outer clause params sit at de Bruijn
    // `depth = 1` while the function's own dependent value parameters sit at `depth = 0`!
    let mut fn_scope = scope.shifted_by(&pt.fcu.pool, pt.tid, 1);

    let mut param_specs: SmallVec<[ParamSpec; 8]> = SmallVec::with_capacity(fn_sig.params.len());
    let mut param_domains: SmallVec<[TermId; 8]> = SmallVec::with_capacity(fn_sig.params.len());
    let mut default_param_indices: SmallVec<[u32; 4]> = SmallVec::new();
    let mut collector_index: Option<u32> = if fn_sig.modifiers.is_normal_form_head {
        pt.fcu
            .decls
            .expanded_clauses
            .get(decl.0)
            .and_then(|ec| {
                ec.entries.iter().find_map(|e| match e {
                    fcu::ExpandedClauseEntry::Open {
                        open_index,
                        is_variadic: true,
                        ..
                    } => Some(*open_index),
                    _ => None,
                })
            })
            .or_else(|| {
                fn_sig
                    .clause_params
                    .iter()
                    .position(|cp| matches!(cp.kind, OwnedClauseParamKind::Variadic(_)))
                    .map(|idx| (parent_tparams.len() + idx) as u32)
            })
    } else {
        None
    };

    let (is_effect_decl, eff_mods) = match &item.kind {
        OwnedItemKind::Effect(_, m) => (true, *m),
        _ => (
            pt.fcu
                .decls
                .meta(decl)
                .is_some_and(|m| matches!(m.kind, DeclKind::Effect | DeclKind::EffectOp)),
            crate::hir_repr::OwnedEffectModifiers::default(),
        ),
    };
    let is_direct_passing =
        eff_mods.is_direct_passing || attrs.contains(DeclAttrBits::DIRECT_PASSING);
    let item_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
    let sig_unit = AnalUnit::decl_sig(decl);

    if is_effect_decl && is_direct_passing {
        if eff_mods.is_async {
            return Err(sig_error(
                pt.fcu,
                sig_unit,
                item_file,
                item.span,
                "direct passing effects must be synchronous and have no parameters",
            ));
        }
        if !fn_sig.params.is_empty() {
            return Err(sig_error(
                pt.fcu,
                sig_unit,
                item_file,
                item.span,
                "direct passing effects must be synchronous and have no parameters",
            ));
        }
    }

    if attrs.contains(DeclAttrBits::ABI_C)
        && matches!(&item.kind, OwnedItemKind::FnDeclaration(_))
        && fn_sig
            .params
            .last()
            .is_some_and(|p| matches!(p.ty.kind, OwnedTyParamKind::Variadic(..)))
    {
        attrs |= DeclAttrBits::ABI_VARIADIC;
    }
    let is_c_variadic_decl = attrs.contains(DeclAttrBits::ABI_VARIADIC)
        || pt
            .fcu
            .decls
            .meta(decl)
            .is_some_and(|m| m.flags.contains(DeclFlags::C_VARIADIC));

    let mut catch_slot = None;
    for (source_idx, p) in fn_sig.params.iter().enumerate() {
        let idx = param_specs.len();
        if is_c_variadic_decl
            && source_idx + 1 == fn_sig.params.len()
            && matches!(p.ty.kind, OwnedTyParamKind::Variadic(..))
        {
            // Trailing C variadic sentinel (`...args: Any`) is represented by
            // `DeclFlags::C_VARIADIC` (`isVarArg = true`), not as a fixed ABI parameter.
            continue;
        }
        let (pty, sort) = elaborate_ty_param(exec, pt, file, &p.ty, &fn_scope)?;
        if !p.ty.is_catch()
            && let Some(ty_expr) = match &p.ty.kind {
                OwnedTyParamKind::Positional(e)
                | OwnedTyParamKind::PositionalDependencyCatched(_, e)
                | OwnedTyParamKind::Optional(_, e, _) => Some(*e),
                _ => None,
            }
            && let OwnedExprKind::RefinedType { requirement, .. } = &file.expr(ty_expr).kind
            && !matches!(pt.fcu.pool.view(pty), TermData::RefinedTrait { .. })
            && !expr_mentions_value_refinement_subject(file, *requirement)
        {
            pt.fcu
                .param_refinements
                .write()
                .insert((decl, idx), (item_file, requirement.0));
        }
        if fn_sig.modifiers.is_comptime {
            if matches!(p.ty.kind, OwnedTyParamKind::Itself { is_ref: true }) {
                return Err(sig_error(
                    pt.fcu,
                    sig_unit,
                    item_file,
                    p.span,
                    "comptime methods use value-reference self; pointer receiver `*self` is not allowed",
                ));
            }
            if matches!(pt.fcu.pool.view(pty), TermData::Pointer(_)) {
                return Err(sig_error(
                    pt.fcu,
                    sig_unit,
                    item_file,
                    p.span,
                    "comptime functions require an immutable value domain; pointer parameters are not allowed at comptime",
                ));
            }
        }
        if p.ty.is_catch() {
            if !is_effect_decl {
                return Err(sig_error(
                    pt.fcu,
                    sig_unit,
                    item_file,
                    p.span,
                    "`catch` continuation parameter is only allowed on effect declarations",
                ));
            }
            if eff_mods.is_async {
                return Err(sig_error(
                    pt.fcu,
                    sig_unit,
                    item_file,
                    p.span,
                    "async effects cannot declare a `catch` continuation parameter",
                ));
            }
            if is_direct_passing {
                return Err(sig_error(
                    pt.fcu,
                    sig_unit,
                    item_file,
                    p.span,
                    "direct passing effects cannot declare a `catch` continuation parameter",
                ));
            }
            if catch_slot.is_some() {
                return Err(sig_error(
                    pt.fcu,
                    sig_unit,
                    item_file,
                    p.span,
                    "an effect can declare only one `catch` continuation parameter",
                ));
            }
            if pty != TermId::CONTINUATION {
                return Err(sig_error(
                    pt.fcu,
                    sig_unit,
                    item_file,
                    p.span,
                    "`catch` parameter must have type `builtin.Continuation`",
                ));
            }
            // The control protocol supplies this slot to the handler. It
            // neither introduces a requester binder nor shifts later ones.
            catch_slot = Some(source_idx as u32);
            continue;
        }
        if matches!(p.ty.kind, OwnedTyParamKind::Optional(..)) {
            default_param_indices.push(idx as u32);
        }
        if matches!(p.ty.kind, OwnedTyParamKind::Variadic(..)) {
            collector_index = Some(idx as u32);
        }
        validate_is_type_term(pt, item_file, p.span, sig_unit, pty)?;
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
        fn_scope
            .params
            .push((p.name.clone(), None, param_term, pty, sort));
    }

    let request_sig = fn_sig.request_signature();
    let fn_sig = request_sig.as_ref();

    // Extract type-level `requires` clauses (`T :- Trait`, `A :- Allocator`, `T == U`, `T != U`)
    // AFTER ordinary parameters are elaborated so `where requires A :- Trait` can constrain
    // regular `comptime A: Type` parameters in addition to `where` clause parameters.
    // Clause params occupy indices `0..type_params.len()` at `depth = 0`, and regular `comptime`
    // parameters occupy sequential indices `type_params.len() + k` at `depth = 0` — matching
    // `UnitElab::clause_scope` in both unspecialized and specialized bodies!
    if !fn_sig.clause_constraints.is_empty() {
        let mut constraint_scope = scope.clone();
        // Runtime argument identities follow all comptime parameters. They are
        // available inside dependent types in a constraint, never as comptime values.
        let mut next_index = type_params.len() as u32;
        for runtime in [false, true] {
            for (p, ps) in fn_sig.params.iter().zip(&param_specs) {
                if (ps.sort == Sort::Runtime) != runtime {
                    continue;
                }
                let bound = pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::Bound {
                        depth: 0,
                        index: next_index,
                        sort: ps.sort,
                    },
                );
                next_index += 1;
                constraint_scope
                    .params
                    .push((p.name.clone(), None, bound, ps.ty, ps.sort));
            }
        }
        for c in &fn_sig.clause_constraints {
            if let OwnedClauseConstraintKind::Requires(expr_id) = c.kind {
                for expr_id in requires_conjuncts(file, expr_id) {
                    let before = capabilities.len();
                    extract_type_clauses(
                        exec,
                        pt,
                        file,
                        expr_id,
                        &mut constraint_scope,
                        &mut capabilities,
                    )?;
                    if capabilities.len() == before
                        && matches!(
                            file.expr(expr_id).kind,
                            OwnedExprKind::Binary(..)
                                | OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Not, _)
                        )
                    {
                        attrs |= DeclAttrBits::DEFERRED_PREDICATE;
                    }
                }
            }
        }
    }

    let result_ty = match fn_sig.return_ty {
        Some(ret_expr) => {
            let rt = eval_type_expr(exec, pt, file, ret_expr, &fn_scope)?;
            validate_is_type_term(pt, item_file, file.expr(ret_expr).span, sig_unit, rt)?;
            rt
        }
        None => TermId::VOID,
    };
    // A projected capability describes a particular interface's member.
    // Preserve that identity when matching method receivers in open bodies.
    for i in 0..capabilities.len() {
        if let ClauseItem::TraitBound { subject, .. } = capabilities[i] {
            let bound = projection_source(exec, pt, subject, &capabilities, 0)
                .map_err(|message| sig_error(pt.fcu, sig_unit, item_file, item.span, message))?;
            if let ClauseItem::TraitBound { subject, .. } = &mut capabilities[i] {
                *subject = bound;
            }
        }
    }
    for (i, spec) in param_specs.iter().enumerate() {
        check_signature_projections(exec, pt, spec.ty, &capabilities, 1).map_err(|message| {
            sig_error(pt.fcu, sig_unit, item_file, fn_sig.params[i].span, message)
        })?;
    }
    check_signature_projections(exec, pt, result_ty, &capabilities, 1)
        .map_err(|message| sig_error(pt.fcu, sig_unit, item_file, item.span, message))?;
    if pt.fcu.decls.meta(decl).is_some_and(|m| {
        attrs.function_flags(m.flags).intersects(
            DeclFlags::C_ABI
                | DeclFlags::SYSTEM_ABI
                | DeclFlags::WIN64_ABI
                | DeclFlags::SYSV64_ABI
                | DeclFlags::STDCALL_ABI,
        )
    }) {
        check_foreign_fn_signature(
            exec,
            pt,
            sig_unit,
            item_file,
            item.span,
            &type_params,
            &fn_sig.clause_params,
            &param_specs,
            &fn_sig.params,
            result_ty,
        )?;
    }
    if is_effect_decl && eff_mods.is_async && pt.fcu.requires_exact_use(result_ty, &[]) {
        let rt_str = crate::type_display::format_term(pt.fcu, result_ty);
        return Err(sig_error(
            pt.fcu,
            sig_unit,
            item_file,
            item.span,
            format!(
                "async effect cannot return `Linear` type `{rt_str}`: `AsyncHandle<T>` implements `Drop` and requires an affine (`Once`) result type"
            ),
        ));
    }

    if fn_sig.modifiers.is_normal_form_head && param_specs.is_empty() && !type_params.is_empty() {
        for pd in &type_params {
            param_specs.push(ParamSpec {
                ty: pd.domain,
                sort: pd.sort,
            });
        }
    }

    let base_fn = pt.fcu.pool.intern_term(
        pt.tid,
        &TermKey::Function {
            params: &param_specs,
            result: result_ty,
        },
    );

    let parent_is_trait = pt
        .fcu
        .decls
        .meta(decl)
        .and_then(|m| m.parent.get())
        .and_then(|p| pt.fcu.decls.meta(p))
        .is_some_and(|pm| pm.kind == DeclKind::Trait);
    let is_bodyless_extern = matches!(item.kind, OwnedItemKind::FnDeclaration(_))
        && !parent_is_trait
        && !fn_sig.modifiers.is_normal_form_head
        && !fn_sig.modifiers.is_function_template
        && !pt
            .fcu
            .decls
            .meta(decl)
            .is_some_and(|m| m.flags.contains(DeclFlags::HAS_CASE_BODY));
    if is_bodyless_extern && fn_sig.modifiers.is_pure {
        pt.fcu.diags.emit(
            sig_unit,
            item_file,
            fn_sig.span,
            Severity::Error,
            Some(2262),
            "external bodyless function declarations are unconditionally `unsafe` and cannot be declared `pure`",
        );
    }
    if is_bodyless_extern && fn_sig.modifiers.is_verified {
        pt.fcu.diags.emit(
            sig_unit,
            item_file,
            fn_sig.span,
            Severity::Error,
            Some(2262),
            "external bodyless function declarations are unconditionally `unsafe` and cannot be declared `verified`",
        );
    }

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
    if fn_sig.modifiers.is_pure && !is_bodyless_extern {
        sig_term = pt
            .fcu
            .pool
            .intern_term(pt.tid, &TermKey::PureFunction(sig_term));
        if fn_sig.modifiers.is_comptime {
            attrs |= DeclAttrBits::PURE_COMPTIME;
        }
    }
    if fn_sig.modifiers.is_unsafe || is_bodyless_extern {
        sig_term = pt
            .fcu
            .pool
            .intern_term(pt.tid, &TermKey::UnsafeFunction(sig_term));
    }

    if fn_sig.modifiers.is_verified && !is_bodyless_extern {
        attrs |= DeclAttrBits::VERIFIED;
    }
    if fn_sig.modifiers.is_test {
        attrs |= DeclAttrBits::TEST;
    }

    let safety_level = if fn_sig.modifiers.is_unsafe || is_bodyless_extern {
        SafetyLevel::Unsafe
    } else if fn_sig.modifiers.is_verified {
        SafetyLevel::Verified
    } else {
        SafetyLevel::Safe
    };

    // Encode `ContractData` and interface-boundary guarantees (`result_guarantees`) strictly from
    // declared signature clauses (NEVER inspecting callee bodies — preserving interface isolation!).
    // Only publish precise parameter accesses if we can represent the entire
    // outcome bound. Abstract or opaque specifications retain a conservative bound.
    let mut accesses = Some(Vec::<u32>::new());
    let mut pre_words = Vec::new();
    let mut post_words = Vec::new();
    let mut dec_words = Vec::new();
    let mut outcome_words = Vec::new();
    let mut guarantee_words: Vec<u32> = Vec::new();
    let param_names: SmallVec<[&str; 8]> = fn_sig.params.iter().map(|p| p.name.as_str()).collect();
    let parent_trait = pt
        .fcu
        .decls
        .meta(decl)
        .and_then(|m| m.parent.get())
        .filter(|&id| {
            file.decl_to_item.get(&id).is_some_and(|&idx| {
                matches!(file.items[idx as usize].kind, OwnedItemKind::Trait(_))
            })
        });
    let trait_members = parent_trait
        .and_then(|id| file.decl_to_item.get(&id))
        .and_then(|&idx| match &file.items[idx as usize].kind {
            OwnedItemKind::Trait(def) => Some(def.items.as_slice()),
            _ => None,
        })
        .unwrap_or_default();
    let root_env = SigSubstEnv::root(file, &param_names, &param_domains, &type_params);
    let mut collect_accesses = |pt: &mut PerThread<'_>, expr: OwnedExprId, unconditional: bool| {
        if let Some(words) = &mut accesses {
            let mut active = Vec::new();
            // Publish only effects guaranteed on every path. For a conditional
            // hook the ordinary conservative signature is required.
            let mut work = vec![expr];
            while let Some(e) = work.pop() {
                if unconditional && !e.is_none() {
                    if let OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::And, l, r) =
                        file.expr(e).kind
                    {
                        work.push(r);
                        work.push(l);
                        continue;
                    }
                    if let Some((bound, member, slots)) =
                        bound_trait_effect(exec, pt, &root_env, e, &capabilities)
                    {
                        SignatureGuarantee::BoundTraitEffect(bound, member, &slots).encode(words);
                        continue;
                    }
                }
                if collect_sig_accesses_env(
                    exec,
                    pt,
                    &root_env,
                    e,
                    trait_members,
                    parent_trait,
                    &mut active,
                    words,
                ) {
                    continue;
                }
                accesses = None;
                break;
            }
        }
    };
    let mut has_explicit_system = false;
    let mut has_explicit_empty = false;
    let mut has_explicit_kill = false;
    let mut has_explicit_connect = false;
    let mut has_explicit_call_outcomes = false;
    for (ci, c) in fn_sig.clause_constraints.iter().enumerate() {
        match &c.kind {
            OwnedClauseConstraintKind::Requires(e) => {
                pre_words.push(ci as u32);
                let mut active = Vec::new();
                if let Err(bad) = collect_sig_requires_guarantees_env(
                    exec,
                    pt,
                    &root_env,
                    *e,
                    &mut active,
                    &mut guarantee_words,
                ) {
                    if let OwnedExprKind::Application(head, args)
                    | OwnedExprKind::ExtendedApplication(head, args) = &file.expr(bad).kind
                        && let Some((name, arity)) = resolve_expr_to_decl(pt, file, *head)
                            .and_then(|decl| resource_predicate(pt.fcu, decl))
                        && args.len() != arity
                    {
                        return Err(sig_error(
                            pt.fcu,
                            sig_unit,
                            item_file,
                            file.expr(bad).span,
                            format!(
                                "invalid arguments to resource predicate `{name}`: expected {arity}, got {}",
                                args.len()
                            ),
                        ));
                    }
                    return Err(sig_error(
                        pt.fcu,
                        sig_unit,
                        item_file,
                        file.expr(bad).span,
                        "invalid resource predicate on a parameter. Use whole arguments for reachability/sub_view, pointer or Slice ghost.mutability == .read_only or .writable, or pointer ghost.alignment >= a power of two",
                    ));
                }
            }
            OwnedClauseConstraintKind::Ensures(_) => post_words.push(ci as u32),
            OwnedClauseConstraintKind::Decreases(_) => dec_words.push(ci as u32),
            OwnedClauseConstraintKind::OutcomeUnconditional(e) => {
                outcome_words.push(ci as u32);
                collect_accesses(pt, *e, true);
                let mut active = Vec::new();
                collect_sig_outcome_guarantees_env(
                    exec,
                    pt,
                    &root_env,
                    *e,
                    &mut active,
                    &mut guarantee_words,
                    &mut has_explicit_system,
                    &mut has_explicit_empty,
                    &mut has_explicit_kill,
                    &mut has_explicit_connect,
                    &mut has_explicit_call_outcomes,
                );
            }
            OwnedClauseConstraintKind::OutcomeCases(cases) => {
                outcome_words.push(ci as u32);
                for oc in cases {
                    collect_accesses(pt, oc.effect, false);
                    let mut active = Vec::new();
                    collect_sig_outcome_guarantees_env(
                        exec,
                        pt,
                        &root_env,
                        oc.effect,
                        &mut active,
                        &mut guarantee_words,
                        &mut has_explicit_system,
                        &mut has_explicit_empty,
                        &mut has_explicit_kill,
                        &mut has_explicit_connect,
                        &mut has_explicit_call_outcomes,
                    );
                }
            }
        }
    }
    let reach = if let Some(ret_e) = fn_sig.return_ty {
        collect_sig_return_reachability(
            exec,
            pt,
            file,
            ret_e,
            &param_names,
            &param_domains,
            &type_params,
            trait_members,
            parent_trait,
            &mut guarantee_words,
        )
    } else {
        ReturnReach::Implicit
    };
    if matches!(reach, ReturnReach::Parameter) {
        attrs |= DeclAttrBits::SOLE_PARAMETER_REACH;
    }
    for (pi, p) in fn_sig.params.iter().enumerate() {
        let param_ty_expr = match &p.ty.kind {
            OwnedTyParamKind::PositionalDependencyCatched(_, e)
            | OwnedTyParamKind::Positional(e)
            | OwnedTyParamKind::Optional(_, e, _)
            | OwnedTyParamKind::Variadic(_, e) => Some(*e),
            OwnedTyParamKind::Itself { .. } | OwnedTyParamKind::Case(_) => None,
        };
        if let Some(ty_e) = param_ty_expr {
            collect_callback_param_reach(file, ty_e, pi as u32, &mut guarantee_words);
        }
    }
    if let Some(ret_e) = fn_sig.return_ty {
        collect_callback_param_reach(file, ret_e, u32::MAX, &mut guarantee_words);
    }
    // Use the same resolved trait member for handwritten implementations and
    // deriver templates. Receiver input semantics cannot be added by an impl.
    if let Some(meta) = pt.fcu.decls.meta(decl)
        && let Some(parent) = meta.parent.get()
        && let Some(&p_idx) = file.decl_to_item.get(&parent)
        && let Some(tr_expr) = match &file.items[p_idx as usize].kind {
            OwnedItemKind::Impl(imp) => imp.trait_ref,
            OwnedItemKind::Deriver { trait_ref, .. } => Some(*trait_ref),
            _ => None,
        }
        && let Some(tr_decl) = resolve_expr_to_decl(pt, file, tr_expr)
    {
        if let OwnedItemKind::Impl(imp) = &file.items[p_idx as usize].kind
            && outcome_words.is_empty()
            && impl_method_inherits_trait_system_outcome(exec, pt, file, imp, tr_decl, meta.name)
        {
            has_explicit_system = true;
        }
        let is_reach = |g: SignatureGuarantee| {
            matches!(
                g,
                SignatureGuarantee::Reach(..)
                    | SignatureGuarantee::ReachDeref(..)
                    | SignatureGuarantee::ReachView(..)
                    | SignatureGuarantee::CallViewParam(..)
            )
        };
        let has_own_reach = SignatureGuarantee::decode(&guarantee_words)
            .any(|g| is_reach(g) || g == SignatureGuarantee::ReachEmpty);
        let has_own_trait_effect = SignatureGuarantee::decode(&guarantee_words)
            .any(|g| matches!(g, SignatureGuarantee::TraitEffect(_)));
        if let Ok(tr_hdr) = pt.ensure_trait_header(tr_decl, exec).copied() {
            for m_decl in fcu_tyres::decode_decl_slice(&pt.fcu.pool, tr_hdr.members) {
                if pt
                    .fcu
                    .decls
                    .meta(m_decl)
                    .is_some_and(|m| m.name == meta.name)
                    && let Ok(tr_sig) = pt.ensure_decl_sig(m_decl, exec).copied()
                {
                    if !fn_sig.modifiers.is_comptime {
                        attrs |= tr_sig.attrs & DeclAttrBits::VALUE_RECEIVER;
                    }
                    if !tr_sig.result_guarantees.is_empty() {
                        let words = pt.fcu.pool.extra_slice(tr_sig.result_guarantees);
                        if !has_own_reach {
                            if matches!(reach, ReturnReach::Implicit) {
                                attrs |= tr_sig.attrs & DeclAttrBits::SOLE_PARAMETER_REACH;
                            }
                            for g in SignatureGuarantee::decode(words).filter(|g| is_reach(*g)) {
                                g.encode(&mut guarantee_words);
                            }
                        }
                        if outcome_words.is_empty() && !has_own_trait_effect {
                            for g in SignatureGuarantee::decode(words).filter(|g| {
                                matches!(
                                    g,
                                    SignatureGuarantee::TraitEffect(_)
                                        | SignatureGuarantee::TraitEffectArgs(..)
                                )
                            }) {
                                g.encode(&mut guarantee_words);
                            }
                        }
                    }
                    break;
                }
            }
        }
    }
    if attrs.contains(DeclAttrBits::VALUE_RECEIVER) {
        if !fn_sig.modifiers.is_pure
            || fn_sig.modifiers.is_comptime
            || !fn_sig
                .params
                .first()
                .is_some_and(|p| matches!(p.ty.kind, OwnedTyParamKind::Itself { is_ref: true }))
        {
            return Err(sig_error(
                pt.fcu,
                sig_unit,
                item_file,
                item.span,
                "`^attrs.purity.value_receiver` requires a runtime `pure fn` with a leading `*self` receiver",
            ));
        }
        // Keep the physical read visible across package and call boundaries.
        SignatureGuarantee::Read(0, &[]).encode(&mut guarantee_words);
    }
    if has_explicit_system {
        SignatureGuarantee::System.encode(&mut guarantee_words);
    } else if has_explicit_empty
        && !has_explicit_kill
        && !has_explicit_connect
        && !has_explicit_call_outcomes
        && accesses.as_ref().is_some_and(Vec::is_empty)
    {
        SignatureGuarantee::Empty.encode(&mut guarantee_words);
    }
    if let Some(words) = accesses {
        guarantee_words.extend(words);
    }

    let boundary = pt
        .fcu
        .decls
        .meta(decl)
        .map_or(ContractBoundary::Private, |m| m.boundary);

    for (pi, p) in fn_sig.params.iter().enumerate() {
        let mut val_refs = Vec::new();
        collect_param_value_refinements(exec, pt, file, p, &mut val_refs);
        if !val_refs.is_empty() {
            for &vr in &val_refs {
                collect_refined_param_call_guarantees(
                    exec,
                    pt,
                    file,
                    vr,
                    pi as u32,
                    &mut guarantee_words,
                );
            }
            pre_words.push(u32::MAX - pi as u32);
        }
    }
    if let Some(ret_e) = fn_sig.return_ty {
        let mut ret_refs = Vec::new();
        collect_type_value_refinements(exec, pt, file, ret_e, &mut ret_refs);
        if !ret_refs.is_empty() {
            post_words.push(u32::MAX);
        }
    }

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

    attrs |= DeclAttrBits::HAS_SIG_SHAPE_BITS;
    if fn_sig
        .params
        .iter()
        .any(|p| matches!(p.ty.kind, crate::hir_repr::OwnedTyParamKind::Variadic(..)))
    {
        attrs |= DeclAttrBits::HAS_VARIADIC_PARAM;
    }
    if fn_sig.params.iter().any(|p| {
        matches!(p.ty.kind, crate::hir_repr::OwnedTyParamKind::Optional(..)) || p.ty.is_implicit()
    }) {
        attrs |= DeclAttrBits::HAS_OPTIONAL_OR_IMPLICIT_PARAM;
    }
    let has_expanded_variadic = pt.fcu.decls.expanded_clauses.get(decl.0).is_some_and(|ec| {
        ec.entries.iter().any(|e| {
            matches!(
                e,
                fcu::ExpandedClauseEntry::Open {
                    is_variadic: true,
                    ..
                }
            )
        })
    });
    if has_expanded_variadic
        || fn_sig
            .clause_params
            .iter()
            .any(|cp| matches!(cp.kind, crate::hir_repr::OwnedClauseParamKind::Variadic(_)))
    {
        attrs |= DeclAttrBits::HAS_VARIADIC_CLAUSE;
    }
    if fn_sig.modifiers.is_quote {
        attrs |= DeclAttrBits::IS_QUOTE_FN;
    }
    if matches!(
        item.kind,
        OwnedItemKind::Fn(_, b) | OwnedItemKind::Case(_, b) if !b.is_none()
    ) {
        attrs |= DeclAttrBits::HAS_HIR_BODY;
    }
    let param_domains_slice = pt.fcu.pool.alloc_term_slice(pt.tid, &param_domains);
    let capabilities_slice = encode_clauses(&pt.fcu.pool, pt.tid, &capabilities);
    let sig_data = DeclSigData {
        sig: sig_term,
        type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &type_params),
        normal_params: param_domains_slice,
        param_domains: param_domains_slice,
        capabilities: capabilities_slice,
        requirements: capabilities_slice,
        result_guarantees: if guarantee_words.is_empty() {
            ExtraSlice::EMPTY
        } else {
            pt.fcu.pool.alloc_extra(pt.tid, &guarantee_words)
        },
        defaults: pt.fcu.pool.alloc_extra(pt.tid, &default_param_indices),
        lexical_plan_id: 0,
        safety_level,
        attrs,
    };

    if let Some(index) = catch_slot {
        pt.fcu.decls.effect_catch_slots.publish(decl.0, index);
    }
    Ok((sig_data, contract_data))
}

/// Elaborate clause parameters (`where T, .A: Type = DefaultAllocator, quote .allocator: lift *A = ...`),
/// `where use` template expansions (`Proposal 0016`), and type-level constraints (`requires T :- Trait`,
/// `T == U`) into canonical `ParamDecl` + `ClauseItem` lists.
pub fn elaborate_clauses(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    owner_decl: DeclId,
    clause_params: &[OwnedClauseParam],
    clause_constraints: &[OwnedClauseConstraint],
    scope: &mut TypeEvalScope,
) -> ElabResult<(SmallVec<[ParamDecl; 4]>, SmallVec<[ClauseItem; 4]>)> {
    let where_uses = file
        .item_for_decl(owner_decl)
        .map(|it| it.where_uses.as_slice())
        .unwrap_or(&[]);
    if where_uses.is_empty() {
        return elaborate_clauses_direct(
            exec,
            pt,
            file,
            owner_decl,
            clause_params,
            clause_constraints,
            scope,
        );
    }
    let out = elaborate_clauses_with_uses(
        exec,
        pt,
        file,
        owner_decl,
        clause_params,
        clause_constraints,
        where_uses,
        scope,
        false,
    )?;
    if pt.fcu.decls.expanded_clauses.get(owner_decl.0).is_none() {
        pt.fcu.decls.expanded_clauses.publish(
            owner_decl.0,
            fcu::ExpandedHostClauses {
                entries: out.expanded_entries,
            },
        );
    }
    Ok((out.param_decls, out.clauses))
}

struct ExpandedClausesOut {
    param_decls: SmallVec<[ParamDecl; 4]>,
    clauses: SmallVec<[ClauseItem; 4]>,
    expanded_entries: Vec<fcu::ExpandedClauseEntry>,
    template_slots: Vec<fcu::WhereTemplateSlot>,
    referenced_templates: Vec<DeclId>,
}

fn elaborate_where_template_sig(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    decl: DeclId,
    item: &OwnedItem,
    clause_params: &[OwnedClauseParam],
    clause_constraints: &[OwnedClauseConstraint],
    attrs: DeclAttrBits,
) -> ElabResult<(DeclSigData, Option<ContractData>)> {
    let mut scope = TypeEvalScope::new();
    let out = elaborate_clauses_with_uses(
        exec,
        pt,
        file,
        decl,
        clause_params,
        clause_constraints,
        &item.where_uses,
        &mut scope,
        true,
    )?;
    let tp_slice = encode_param_decls(&pt.fcu.pool, pt.tid, &out.param_decls);
    let cap_slice = encode_clauses(&pt.fcu.pool, pt.tid, &out.clauses);
    pt.fcu.decls.where_templates.publish(
        decl.0,
        fcu::WhereTemplateData {
            decl,
            file: file.file_id,
            span: item.span,
            slots: out.template_slots,
            capabilities: cap_slice,
            referenced_templates: out.referenced_templates,
        },
    );
    Ok((
        DeclSigData {
            sig: TermId::VOID,
            type_params: tp_slice,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: cap_slice,
            requirements: cap_slice,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs,
        },
        None,
    ))
}

#[allow(clippy::too_many_arguments)]
fn elaborate_fn_template_instance_sig(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    decl: DeclId,
    template_expr: OwnedExprId,
    clause_bindings: &[((u32, u32), (u32, u32))],
    modifiers: crate::hir_repr::OwnedFnModifiers,
    span: SourceSpan,
    attrs: DeclAttrBits,
    scope: &mut TypeEvalScope,
) -> ElabResult<(DeclSigData, Option<ContractData>)> {
    let (head_expr, explicit_args) = match &file.expr(template_expr).kind {
        OwnedExprKind::NFApplication(h, args) => (*h, Some(args.as_slice())),
        _ => (template_expr, None),
    };
    let Some(tmpl_decl) = resolve_expr_to_decl(pt, file, head_expr) else {
        return Err(sig_error(
            pt.fcu,
            AnalUnit::decl_sig(decl),
            file.file_id,
            span,
            "cannot resolve `template fn` target",
        ));
    };
    let tmpl_meta = pt.fcu.decls.meta(tmpl_decl).copied();
    if tmpl_meta.is_some_and(|m| m.kind == DeclKind::WhereTemplate) {
        return Err(sig_error(
            pt.fcu,
            AnalUnit::decl_sig(decl),
            file.file_id,
            span,
            "`fn ... use` requires a `template fn` declaration, not a `template where`",
        ));
    }
    let tmpl_sig = *pt.ensure_decl_sig(tmpl_decl, exec)?;
    let pool = &pt.fcu.pool;
    let tid = pt.tid;
    let tmpl_tparams = fcu_tyres::decode_param_decls(pool, tmpl_sig.type_params);
    let tmpl_caps = fcu_tyres::decode_clauses(pool, tmpl_sig.capabilities);

    // Map formal DefId -> instance DefId from `clause_bindings`.
    let formal_to_inst: rustc_hash::FxHashMap<(u32, u32), (u32, u32)> =
        clause_bindings.iter().copied().collect();

    // Collect template's own clause entries (either from ExpandedHostClauses or HIR clause_params).
    let tmpl_entries: Vec<fcu::ExpandedClauseEntry> =
        if let Some(ec) = pt.fcu.decls.expanded_clauses.get(tmpl_decl.0) {
            ec.entries.clone()
        } else if let Some((_, tmpl_item)) = exec.load_decl_hir(pt.fcu, tmpl_decl) {
            let cps: &[OwnedClauseParam] = match &tmpl_item.kind {
                OwnedItemKind::Fn(s, _) | OwnedItemKind::FnDeclaration(s) => &s.clause_params,
                _ => &[],
            };
            cps.iter()
                .enumerate()
                .map(|(i, cp)| {
                    let pd = tmpl_tparams.get(i).copied().unwrap_or(ParamDecl::ty());
                    fcu::ExpandedClauseEntry::Open {
                        name: pool.intern_sym(tid, &cp.name),
                        def_id: cp.def_id,
                        open_index: i as u32,
                        domain: pd.domain,
                        sort: pd.sort,
                        is_quote: cp.is_quote,
                        is_variadic: matches!(cp.kind, OwnedClauseParamKind::Variadic(_)),
                    }
                })
                .collect()
        } else {
            tmpl_tparams
                .iter()
                .enumerate()
                .map(|(i, pd)| fcu::ExpandedClauseEntry::Open {
                    name: pd.name.get().unwrap_or_else(|| pool.intern_sym(tid, "_")),
                    def_id: None,
                    open_index: i as u32,
                    domain: pd.domain,
                    sort: pd.sort,
                    is_quote: pd.sort == Sort::Runtime,
                    is_variadic: false,
                })
                .collect()
        };

    let mut inst_entries = Vec::with_capacity(tmpl_entries.len());
    let (final_sig, final_param_domains, final_tparams, final_caps) = if let Some(raw_hir_args) =
        explicit_args
    {
        let mut raw_args = SmallVec::<[RawTypeArg; 8]>::with_capacity(raw_hir_args.len());
        for a in raw_hir_args {
            match a {
                OwnedArg::Named(name, e) => {
                    let sym = pool.intern_sym(tid, name);
                    let val = eval_type_expr(exec, pt, file, *e, scope)?;
                    raw_args.push(RawTypeArg::Named(sym, val, file.expr(*e).span));
                }
                OwnedArg::Expand(e) => {
                    let val = eval_type_expr(exec, pt, file, *e, scope)?;
                    raw_args.push(RawTypeArg::Expand(val, file.expr(*e).span));
                }
                OwnedArg::Positional(e)
                | OwnedArg::Implicit(e)
                | OwnedArg::PostLambda(e)
                | OwnedArg::Property(_, e) => {
                    let val = eval_type_expr(exec, pt, file, *e, scope)?;
                    raw_args.push(RawTypeArg::Positional(val, file.expr(*e).span));
                }
            }
        }
        let bound = bind_type_inputs_with_scope(
            exec,
            pt,
            &tmpl_tparams,
            &raw_args,
            Some(scope),
            file.file_id,
            span,
            tmpl_meta.map_or("template", |m| pool.sym_str(m.name)),
            DeclKind::Function,
        )?;
        for (i, pd) in tmpl_tparams.iter().enumerate() {
            let dom = semantic_pool::subst_term(pool, tid, pd.domain, 0, &bound[..i]);
            if pd.sort != Sort::Runtime {
                validate_term_matches_domain(
                    pt,
                    file.file_id,
                    span,
                    pt.active_unit,
                    bound[i],
                    dom,
                )?;
            } else if matches!(pool.view(bound[i]), TermData::RuntimeGlobal(_)) {
                let pname = pd
                    .name
                    .get()
                    .map(|s| pool.sym_str(s).to_string())
                    .unwrap_or_else(|| format!("#{i}"));
                check_global_quote(exec, pt, bound[i], dom, &pname)
                    .map_err(|msg| sig_error(pt.fcu, pt.active_unit, file.file_id, span, msg))?;
            }
        }
        // Check determined constraints immediately at instance definition time.
        let mut remaining_caps = SmallVec::<[ClauseItem; 4]>::new();
        for cap in &tmpl_caps {
            let sub = subst_clause_item(pool, tid, cap, &bound);
            if clause_item_is_determined(pool, &sub) {
                let cap_slice = encode_clauses(pool, tid, std::slice::from_ref(&sub));
                check_nominal_formation(exec, pt, cap_slice, &[])
                    .map_err(|msg| sig_error(pt.fcu, pt.active_unit, file.file_id, span, msg))?;
            } else {
                remaining_caps.push(sub);
            }
        }
        let inst_sig = semantic_pool::subst_term(pool, tid, tmpl_sig.sig, 0, &bound);
        let inst_sig = normalize_deferred_error_result(exec, pt, inst_sig);
        let old_pdoms = pool.term_slice(tmpl_sig.param_domains);
        let inst_pdoms: SmallVec<[TermId; 8]> = old_pdoms
            .iter()
            .map(|&d| {
                let s = semantic_pool::subst_term(pool, tid, d, 0, &bound);
                normalize_deferred_error_result(exec, pt, s)
            })
            .collect();
        for entry in &tmpl_entries {
            match entry {
                fcu::ExpandedClauseEntry::Open {
                    name,
                    def_id,
                    open_index,
                    domain,
                    sort,
                    is_quote,
                    ..
                } => {
                    let inst_def = def_id.and_then(|d| formal_to_inst.get(&d).copied());
                    let term = bound
                        .get(*open_index as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let dom = semantic_pool::subst_term(pool, tid, *domain, 0, &bound);
                    inst_entries.push(fcu::ExpandedClauseEntry::Fixed {
                        name: *name,
                        def_id: inst_def,
                        term,
                        domain: dom,
                        sort: *sort,
                        is_quote: *is_quote,
                    });
                }
                fcu::ExpandedClauseEntry::Fixed {
                    name,
                    def_id,
                    term,
                    domain,
                    sort,
                    is_quote,
                } => {
                    let inst_def = def_id.and_then(|d| formal_to_inst.get(&d).copied());
                    inst_entries.push(fcu::ExpandedClauseEntry::Fixed {
                        name: *name,
                        def_id: inst_def,
                        term: semantic_pool::subst_term(pool, tid, *term, 0, &bound),
                        domain: semantic_pool::subst_term(pool, tid, *domain, 0, &bound),
                        sort: *sort,
                        is_quote: *is_quote,
                    });
                }
            }
        }
        (
            inst_sig,
            pool.alloc_term_slice(tid, &inst_pdoms),
            ExtraSlice::EMPTY,
            encode_clauses(pool, tid, &remaining_caps),
        )
    } else {
        for entry in &tmpl_entries {
            match entry {
                fcu::ExpandedClauseEntry::Open {
                    name,
                    def_id,
                    open_index,
                    domain,
                    sort,
                    is_quote,
                    is_variadic,
                } => {
                    let inst_def = def_id.and_then(|d| formal_to_inst.get(&d).copied());
                    inst_entries.push(fcu::ExpandedClauseEntry::Open {
                        name: *name,
                        def_id: inst_def,
                        open_index: *open_index,
                        domain: *domain,
                        sort: *sort,
                        is_quote: *is_quote,
                        is_variadic: *is_variadic,
                    });
                }
                fcu::ExpandedClauseEntry::Fixed {
                    name,
                    def_id,
                    term,
                    domain,
                    sort,
                    is_quote,
                } => {
                    let inst_def = def_id.and_then(|d| formal_to_inst.get(&d).copied());
                    inst_entries.push(fcu::ExpandedClauseEntry::Fixed {
                        name: *name,
                        def_id: inst_def,
                        term: *term,
                        domain: *domain,
                        sort: *sort,
                        is_quote: *is_quote,
                    });
                }
            }
        }
        (
            tmpl_sig.sig,
            tmpl_sig.param_domains,
            tmpl_sig.type_params,
            tmpl_sig.capabilities,
        )
    };

    if !inst_entries.is_empty() && pt.fcu.decls.expanded_clauses.get(decl.0).is_none() {
        pt.fcu.decls.expanded_clauses.publish(
            decl.0,
            fcu::ExpandedHostClauses {
                entries: inst_entries,
            },
        );
    }
    let mut final_attrs = attrs | tmpl_sig.attrs | DeclAttrBits::HAS_HIR_BODY;
    if modifiers.is_quote {
        final_attrs |= DeclAttrBits::IS_QUOTE_FN;
    }
    let safety_level = if modifiers.is_unsafe {
        SafetyLevel::Unsafe
    } else if modifiers.is_verified {
        SafetyLevel::Verified
    } else {
        SafetyLevel::Safe
    };
    Ok((
        DeclSigData {
            sig: final_sig,
            type_params: final_tparams,
            normal_params: final_param_domains,
            param_domains: final_param_domains,
            capabilities: final_caps,
            requirements: final_caps,
            result_guarantees: tmpl_sig.result_guarantees,
            defaults: tmpl_sig.defaults,
            lexical_plan_id: 0,
            safety_level,
            attrs: final_attrs,
        },
        None,
    ))
}

fn subst_clause_item(
    pool: &semantic_pool::SemanticPool,
    tid: ThreadId,
    clause: &ClauseItem,
    args: &[TermId],
) -> ClauseItem {
    let sub = |t: TermId| semantic_pool::subst_term(pool, tid, t, 0, args);
    match clause {
        ClauseItem::TraitBound {
            subject,
            trait_id,
            trait_args,
        } => ClauseItem::TraitBound {
            subject: sub(*subject),
            trait_id: *trait_id,
            trait_args: trait_args.iter().map(|&a| sub(a)).collect(),
        },
        ClauseItem::NotTraitBound {
            subject,
            trait_id,
            trait_args,
        } => ClauseItem::NotTraitBound {
            subject: sub(*subject),
            trait_id: *trait_id,
            trait_args: trait_args.iter().map(|&a| sub(a)).collect(),
        },
        ClauseItem::TypeEq { left, right } => ClauseItem::TypeEq {
            left: sub(*left),
            right: sub(*right),
        },
        ClauseItem::TypeNeq { left, right } => ClauseItem::TypeNeq {
            left: sub(*left),
            right: sub(*right),
        },
        ClauseItem::TypePred {
            pred,
            subject,
            expected,
        } => ClauseItem::TypePred {
            pred: *pred,
            subject: sub(*subject),
            expected: *expected,
        },
        ClauseItem::ComptimePred { expr, expected } => ClauseItem::ComptimePred {
            expr: sub(*expr),
            expected: *expected,
        },
        other => other.clone(),
    }
}

fn clause_item_is_determined(pool: &semantic_pool::SemanticPool, clause: &ClauseItem) -> bool {
    let closed = |t: TermId| {
        t != TermId::ANY_TYPE
            && !term_contains_any_marker(pool, t, 0)
            && crate::exprs::is_closed_concrete_term_rec(pool, t, 0, false)
    };
    match clause {
        ClauseItem::TraitBound {
            subject,
            trait_args,
            ..
        }
        | ClauseItem::NotTraitBound {
            subject,
            trait_args,
            ..
        } => closed(*subject) && trait_args.iter().all(|&a| closed(a)),
        ClauseItem::TypeEq { left, right } | ClauseItem::TypeNeq { left, right } => {
            closed(*left) && closed(*right)
        }
        ClauseItem::TypePred { subject, .. } => closed(*subject),
        ClauseItem::ComptimePred { expr, .. } => closed(*expr),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn elaborate_clauses_with_uses(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    owner_decl: DeclId,
    clause_params: &[OwnedClauseParam],
    clause_constraints: &[OwnedClauseConstraint],
    where_uses: &[crate::hir_repr::OwnedWhereUse],
    scope: &mut TypeEvalScope,
    is_where_template: bool,
) -> ElabResult<ExpandedClausesOut> {
    let mut param_decls: SmallVec<[ParamDecl; 4]> = SmallVec::new();
    let mut clauses: SmallVec<[ClauseItem; 4]> = SmallVec::new();
    let mut expanded_entries: Vec<fcu::ExpandedClauseEntry> = Vec::new();
    let mut template_slots: Vec<fcu::WhereTemplateSlot> = Vec::new();
    let mut referenced_templates: Vec<DeclId> = Vec::new();
    let mut variadic_seen: Option<(String, SourceSpan)> = None;
    let base_open = scope
        .params
        .iter()
        .filter_map(|(_, _, t, _, _)| match pt.fcu.pool.view(*t) {
            TermData::Bound {
                depth: 0, index, ..
            } => Some(index as usize + 1),
            _ => None,
        })
        .max()
        .unwrap_or(0);

    enum ClauseEvent {
        Param(usize),
        Constraint(usize),
        Use(usize),
    }

    // Reconstruct exact source interleaving of direct params, constraints, and `where use`s.
    let mut events: Vec<ClauseEvent> =
        Vec::with_capacity(clause_params.len() + clause_constraints.len() + where_uses.len());
    let mut p_idx = 0usize;
    let mut c_idx = 0usize;
    let mut u_idx = 0usize;
    while p_idx < clause_params.len()
        || c_idx < clause_constraints.len()
        || u_idx < where_uses.len()
    {
        if u_idx < where_uses.len()
            && where_uses[u_idx].param_index as usize == p_idx
            && where_uses[u_idx].constraint_index as usize == c_idx
        {
            events.push(ClauseEvent::Use(u_idx));
            u_idx += 1;
            continue;
        }
        if u_idx < where_uses.len()
            && where_uses[u_idx].param_index as usize == p_idx
            && c_idx < where_uses[u_idx].constraint_index as usize
            && c_idx < clause_constraints.len()
        {
            events.push(ClauseEvent::Constraint(c_idx));
            c_idx += 1;
            continue;
        }
        if p_idx < clause_params.len() {
            events.push(ClauseEvent::Param(p_idx));
            p_idx += 1;
            continue;
        }
        if u_idx < where_uses.len()
            && c_idx < where_uses[u_idx].constraint_index as usize
            && c_idx < clause_constraints.len()
        {
            events.push(ClauseEvent::Constraint(c_idx));
            c_idx += 1;
            continue;
        }
        if u_idx < where_uses.len() {
            events.push(ClauseEvent::Use(u_idx));
            u_idx += 1;
            continue;
        }
        if c_idx < clause_constraints.len() {
            events.push(ClauseEvent::Constraint(c_idx));
            c_idx += 1;
        }
    }

    for ev in events {
        match ev {
            ClauseEvent::Param(pi) => {
                let cp = &clause_params[pi];
                let is_variadic = matches!(cp.kind, OwnedClauseParamKind::Variadic(_));
                let is_optional = matches!(cp.kind, OwnedClauseParamKind::Optional(..));
                if is_variadic {
                    if let Some((prev_name, _)) = &variadic_seen {
                        return Err(sig_error(
                            pt.fcu,
                            pt.active_unit,
                            file.file_id,
                            cp.span,
                            format!(
                                "conflicting variadic clause parameter `{}`: signature already declares variadic clause `{prev_name}`",
                                cp.name
                            ),
                        ));
                    }
                    variadic_seen = Some((cp.name.clone(), cp.span));
                } else if !is_optional && let Some((prev_name, _)) = &variadic_seen {
                    return Err(sig_error(
                        pt.fcu,
                        pt.active_unit,
                        file.file_id,
                        cp.span,
                        format!(
                            "positional clause parameter `{}` cannot follow variadic clause parameter `{prev_name}`",
                            cp.name
                        ),
                    ));
                }
                let open_index = (base_open + param_decls.len()) as u32;
                let (sort, domain) = if cp.is_quote {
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
                            let param_bound = pt.fcu.pool.intern_term(
                                pt.tid,
                                &TermKey::Bound {
                                    depth: 0,
                                    index: open_index,
                                    sort: Sort::Type,
                                },
                            );
                            collect_super_traits(
                                exec,
                                pt,
                                file,
                                *trait_expr,
                                param_bound,
                                scope,
                                &mut clauses,
                            )?;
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
                let default_val = match &cp.kind {
                    OwnedClauseParamKind::Optional(_, def_expr) => {
                        let prev_defer = scope.defer_default_calls;
                        if is_where_template {
                            scope.defer_default_calls = true;
                        }
                        let dv = eval_type_expr(exec, pt, file, *def_expr, scope)?;
                        scope.defer_default_calls = prev_defer;
                        if sort != Sort::Runtime
                            && dv != TermId::ANY_TYPE
                            && !matches!(pt.fcu.pool.view(dv), TermData::ComptimeCall { .. })
                            && crate::exprs::is_closed_concrete_term_rec(&pt.fcu.pool, dv, 0, false)
                            && crate::exprs::is_closed_concrete_term_rec(
                                &pt.fcu.pool,
                                domain,
                                0,
                                false,
                            )
                        {
                            validate_term_matches_domain(
                                pt,
                                file.file_id,
                                cp.span,
                                pt.active_unit,
                                dv,
                                domain,
                            )?;
                        } else if sort == Sort::Runtime
                            && matches!(pt.fcu.pool.view(dv), TermData::RuntimeGlobal(_))
                        {
                            check_global_quote(exec, pt, dv, domain, &cp.name).map_err(|msg| {
                                sig_error(pt.fcu, pt.active_unit, file.file_id, cp.span, msg)
                            })?;
                        }
                        dv
                    }
                    _ => TermId::ANY_TYPE,
                };
                let name_sym = pt.fcu.pool.intern_sym(pt.tid, &cp.name);
                let param_name = if cp.name.is_empty() {
                    fcu::OptSymId::NONE
                } else {
                    fcu::OptSymId::some(name_sym)
                };
                param_decls.push(ParamDecl {
                    sort,
                    domain,
                    default_val,
                    name: param_name,
                });
                let param_term = pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::Bound {
                        depth: 0,
                        index: open_index,
                        sort,
                    },
                );
                scope
                    .params
                    .push((cp.name.clone(), cp.def_id, param_term, domain, sort));
                expanded_entries.push(fcu::ExpandedClauseEntry::Open {
                    name: name_sym,
                    def_id: cp.def_id,
                    open_index,
                    domain,
                    sort,
                    is_quote: cp.is_quote,
                    is_variadic,
                });
                if is_where_template {
                    template_slots.push(fcu::WhereTemplateSlot::Open {
                        name: name_sym,
                        open_index,
                        sort,
                        domain,
                        default_val,
                        is_variadic,
                        is_quote: cp.is_quote,
                        span: cp.span,
                    });
                }
            }
            ClauseEvent::Constraint(ci) => {
                let c = &clause_constraints[ci];
                if let OwnedClauseConstraintKind::Requires(expr_id) = c.kind {
                    let before = clauses.len();
                    extract_type_clauses(exec, pt, file, expr_id, scope, &mut clauses)?;
                    // Check any newly extracted constraint that is already completely determined!
                    let mut keep_from = Vec::new();
                    for item in clauses.drain(before..) {
                        if clause_item_is_determined(&pt.fcu.pool, &item) {
                            let sl =
                                encode_clauses(&pt.fcu.pool, pt.tid, std::slice::from_ref(&item));
                            check_nominal_formation(exec, pt, sl, &[]).map_err(|msg| {
                                sig_error(pt.fcu, pt.active_unit, file.file_id, c.span, msg)
                            })?;
                        } else {
                            keep_from.push(item);
                        }
                    }
                    clauses.extend(keep_from);
                }
            }
            ClauseEvent::Use(ui) => {
                let wu = &where_uses[ui];
                let Some(target_def) = wu.target_def else {
                    return Err(sig_error(
                        pt.fcu,
                        pt.active_unit,
                        file.file_id,
                        wu.span,
                        format!("unresolved `where use` target `{}`", wu.path_text),
                    ));
                };
                let Some(target_decl) = file.resolve_def(target_def.0, target_def.1) else {
                    return Err(sig_error(
                        pt.fcu,
                        pt.active_unit,
                        file.file_id,
                        wu.span,
                        format!("cannot resolve `template where` `{}`", wu.path_text),
                    ));
                };
                if pt
                    .fcu
                    .decls
                    .meta(target_decl)
                    .is_none_or(|m| m.kind != DeclKind::WhereTemplate)
                {
                    return Err(sig_error(
                        pt.fcu,
                        pt.active_unit,
                        file.file_id,
                        wu.span,
                        format!(
                            "`where use` requires a `template where` declaration; `{}` is not a `template where`",
                            wu.path_text
                        ),
                    ));
                }
                referenced_templates.push(target_decl);
                // Ensure the target `template where` is elaborated (records DepGraph edge & cycle detection!).
                let _ = pt.ensure_decl_sig(target_decl, exec)?;
                let Some(wt_data) = pt.fcu.decls.where_templates.get(target_decl.0).cloned() else {
                    return Err(sig_error(
                        pt.fcu,
                        pt.active_unit,
                        file.file_id,
                        wu.span,
                        format!(
                            "missing elaborated `template where` data for `{}`",
                            wu.path_text
                        ),
                    ));
                };

                // Map original export name -> (final_name, fresh_def_id) allocated by `resolve`.
                let mut introduced_map: rustc_hash::FxHashMap<&str, (&str, (u32, u32))> =
                    rustc_hash::FxHashMap::default();
                for b in &wu.introduced {
                    introduced_map
                        .insert(b.original_name.as_str(), (b.final_name.as_str(), b.def_id));
                }
                let mut rename_map: rustc_hash::FxHashMap<&str, &str> =
                    rustc_hash::FxHashMap::default();
                for r in &wu.renames {
                    rename_map.insert(r.from.as_str(), r.to.as_str());
                }

                let target_caps = fcu_tyres::decode_clauses(&pt.fcu.pool, wt_data.capabilities);
                let target_open_params: SmallVec<[ParamDecl; 4]> = wt_data
                    .slots
                    .iter()
                    .filter_map(|s| match s {
                        fcu::WhereTemplateSlot::Open {
                            name,
                            sort,
                            domain,
                            default_val,
                            ..
                        } => Some(ParamDecl {
                            sort: *sort,
                            domain: *domain,
                            default_val: *default_val,
                            name: fcu::OptSymId::some(*name),
                        }),
                        _ => None,
                    })
                    .collect();

                if let Some(raw_hir_args) = &wu.explicit_args {
                    // Explicit specialization (`use p<...>` or `use p<>`):
                    // 1. Evaluate explicit arguments once each in source order using original labels.
                    let mut raw_args =
                        SmallVec::<[RawTypeArg; 8]>::with_capacity(raw_hir_args.len());
                    for a in raw_hir_args {
                        match a {
                            OwnedArg::Named(name, e) => {
                                let sym = pt.fcu.pool.intern_sym(pt.tid, name);
                                let val = eval_type_expr(exec, pt, file, *e, scope)?;
                                raw_args.push(RawTypeArg::Named(sym, val, file.expr(*e).span));
                            }
                            OwnedArg::Expand(e) => {
                                let val = eval_type_expr(exec, pt, file, *e, scope)?;
                                raw_args.push(RawTypeArg::Expand(val, file.expr(*e).span));
                            }
                            OwnedArg::Positional(e)
                            | OwnedArg::Implicit(e)
                            | OwnedArg::PostLambda(e)
                            | OwnedArg::Property(_, e) => {
                                let val = eval_type_expr(exec, pt, file, *e, scope)?;
                                raw_args.push(RawTypeArg::Positional(val, file.expr(*e).span));
                            }
                        }
                    }
                    // 2. Bind args + infer omitted earlier type params from later quote args + complete defaults.
                    let mut bound = bind_type_inputs_with_scope(
                        exec,
                        pt,
                        &target_open_params,
                        &raw_args,
                        Some(scope),
                        file.file_id,
                        wu.span,
                        &wu.path_text,
                        DeclKind::WhereTemplate,
                    )?;
                    // Normalize any deferred ComptimeCall defaults ONLY for slots that used defaults!
                    for (i, pd) in target_open_params.iter().enumerate() {
                        if matches!(pt.fcu.pool.view(bound[i]), TermData::ComptimeCall { .. }) {
                            bound[i] = eval_deferred_default_term(
                                exec,
                                pt,
                                bound[i],
                                file.file_id,
                                wu.span,
                            )?;
                        }
                        let dom = semantic_pool::subst_term(
                            &pt.fcu.pool,
                            pt.tid,
                            pd.domain,
                            0,
                            &bound[..i],
                        );
                        if pd.sort != Sort::Runtime {
                            validate_term_matches_domain(
                                pt,
                                file.file_id,
                                wu.span,
                                pt.active_unit,
                                bound[i],
                                dom,
                            )?;
                        } else if matches!(pt.fcu.pool.view(bound[i]), TermData::RuntimeGlobal(_)) {
                            let pname = pd
                                .name
                                .get()
                                .map(|s| pt.fcu.pool.sym_str(s).to_string())
                                .unwrap_or_else(|| format!("#{i}"));
                            check_global_quote(exec, pt, bound[i], dom, &pname).map_err(|msg| {
                                sig_error(
                                    pt.fcu,
                                    pt.active_unit,
                                    file.file_id,
                                    wu.span,
                                    format!("{msg} (in `where use {}`)", wu.path_text),
                                )
                            })?;
                        }
                    }
                    // 3. Check determined requirements immediately; keep open ones on the signature.
                    for cap in &target_caps {
                        let sub = subst_clause_item(&pt.fcu.pool, pt.tid, cap, &bound);
                        if clause_item_is_determined(&pt.fcu.pool, &sub) {
                            let sl =
                                encode_clauses(&pt.fcu.pool, pt.tid, std::slice::from_ref(&sub));
                            check_nominal_formation(exec, pt, sl, &[]).map_err(|msg| {
                                sig_error(
                                    pt.fcu,
                                    pt.active_unit,
                                    file.file_id,
                                    wu.span,
                                    format!(
                                        "{msg} (in specialization `where use {}`)",
                                        wu.path_text
                                    ),
                                )
                            })?;
                        } else {
                            clauses.push(sub);
                        }
                    }
                    // 4. Introduce fixed bindings into host scope (visible to host, NOT caller-suppliable).
                    for slot in &wt_data.slots {
                        let (orig_sym, fixed_term, fixed_dom, sort, is_quote, slot_span) =
                            match slot {
                                fcu::WhereTemplateSlot::Open {
                                    name,
                                    open_index,
                                    sort,
                                    domain,
                                    is_quote,
                                    span,
                                    ..
                                } => (
                                    *name,
                                    bound[*open_index as usize],
                                    semantic_pool::subst_term(
                                        &pt.fcu.pool,
                                        pt.tid,
                                        *domain,
                                        0,
                                        &bound,
                                    ),
                                    *sort,
                                    *is_quote,
                                    *span,
                                ),
                                fcu::WhereTemplateSlot::Fixed {
                                    name,
                                    term,
                                    domain,
                                    sort,
                                    is_quote,
                                    span,
                                } => (
                                    *name,
                                    semantic_pool::subst_term(
                                        &pt.fcu.pool,
                                        pt.tid,
                                        *term,
                                        0,
                                        &bound,
                                    ),
                                    semantic_pool::subst_term(
                                        &pt.fcu.pool,
                                        pt.tid,
                                        *domain,
                                        0,
                                        &bound,
                                    ),
                                    *sort,
                                    *is_quote,
                                    *span,
                                ),
                            };
                        let orig_str = pt.fcu.pool.sym_str(orig_sym).to_string();
                        let (final_name, fresh_def) = introduced_map
                            .get(orig_str.as_str())
                            .map(|&(fnm, did)| (fnm.to_string(), Some(did)))
                            .unwrap_or_else(|| {
                                let mapped = rename_map
                                    .get(orig_str.as_str())
                                    .copied()
                                    .unwrap_or(orig_str.as_str());
                                (mapped.to_string(), None)
                            });
                        let final_sym = pt.fcu.pool.intern_sym(pt.tid, &final_name);
                        scope.params.push((
                            final_name.clone(),
                            fresh_def,
                            fixed_term,
                            fixed_dom,
                            sort,
                        ));
                        expanded_entries.push(fcu::ExpandedClauseEntry::Fixed {
                            name: final_sym,
                            def_id: fresh_def,
                            term: fixed_term,
                            domain: fixed_dom,
                            sort,
                            is_quote,
                        });
                        if is_where_template {
                            template_slots.push(fcu::WhereTemplateSlot::Fixed {
                                name: final_sym,
                                term: fixed_term,
                                domain: fixed_dom,
                                sort,
                                is_quote,
                                span: slot_span,
                            });
                        }
                    }
                } else {
                    // Unapplied `use p` (no angle brackets): keep open slots open with fresh identities & renamings!
                    let mut subst_open = SmallVec::<[TermId; 8]>::new();
                    for slot in &wt_data.slots {
                        match slot {
                            fcu::WhereTemplateSlot::Open {
                                name,
                                sort,
                                domain,
                                default_val,
                                is_variadic,
                                is_quote,
                                span,
                                ..
                            } => {
                                let orig_str = pt.fcu.pool.sym_str(*name).to_string();
                                let (final_name, fresh_def) = introduced_map
                                    .get(orig_str.as_str())
                                    .map(|&(fnm, did)| (fnm.to_string(), Some(did)))
                                    .unwrap_or_else(|| {
                                        let mapped = rename_map
                                            .get(orig_str.as_str())
                                            .copied()
                                            .unwrap_or(orig_str.as_str());
                                        (mapped.to_string(), None)
                                    });
                                if *is_variadic {
                                    if let Some((prev_name, _)) = &variadic_seen {
                                        return Err(sig_error(
                                            pt.fcu,
                                            pt.active_unit,
                                            file.file_id,
                                            wu.span,
                                            format!(
                                                "conflicting variadic clause parameter `{final_name}` imported from `where use {}`: signature already declares variadic clause `{prev_name}`",
                                                wu.path_text
                                            ),
                                        ));
                                    }
                                    variadic_seen = Some((final_name.clone(), wu.span));
                                } else if *default_val == TermId::ANY_TYPE
                                    && let Some((prev_name, _)) = &variadic_seen
                                {
                                    return Err(sig_error(
                                        pt.fcu,
                                        pt.active_unit,
                                        file.file_id,
                                        wu.span,
                                        format!(
                                            "positional clause parameter `{final_name}` imported from `where use {}` cannot follow variadic clause parameter `{prev_name}`",
                                            wu.path_text
                                        ),
                                    ));
                                }
                                let host_dom = if subst_open.is_empty() {
                                    *domain
                                } else {
                                    semantic_pool::subst_term(
                                        &pt.fcu.pool,
                                        pt.tid,
                                        *domain,
                                        0,
                                        &subst_open,
                                    )
                                };
                                let host_def = if *default_val == TermId::ANY_TYPE {
                                    TermId::ANY_TYPE
                                } else if subst_open.is_empty() {
                                    *default_val
                                } else {
                                    semantic_pool::subst_term(
                                        &pt.fcu.pool,
                                        pt.tid,
                                        *default_val,
                                        0,
                                        &subst_open,
                                    )
                                };
                                let new_open_idx = (base_open + param_decls.len()) as u32;
                                let final_sym = pt.fcu.pool.intern_sym(pt.tid, &final_name);
                                let new_bound = pt.fcu.pool.intern_term(
                                    pt.tid,
                                    &TermKey::Bound {
                                        depth: 0,
                                        index: new_open_idx,
                                        sort: *sort,
                                    },
                                );
                                subst_open.push(new_bound);
                                param_decls.push(ParamDecl {
                                    sort: *sort,
                                    domain: host_dom,
                                    default_val: host_def,
                                    name: fcu::OptSymId::some(final_sym),
                                });
                                scope
                                    .params
                                    .push((final_name, fresh_def, new_bound, host_dom, *sort));
                                expanded_entries.push(fcu::ExpandedClauseEntry::Open {
                                    name: final_sym,
                                    def_id: fresh_def,
                                    open_index: new_open_idx,
                                    domain: host_dom,
                                    sort: *sort,
                                    is_quote: *is_quote,
                                    is_variadic: *is_variadic,
                                });
                                if is_where_template {
                                    template_slots.push(fcu::WhereTemplateSlot::Open {
                                        name: final_sym,
                                        open_index: new_open_idx,
                                        sort: *sort,
                                        domain: host_dom,
                                        default_val: host_def,
                                        is_variadic: *is_variadic,
                                        is_quote: *is_quote,
                                        span: *span,
                                    });
                                }
                            }
                            fcu::WhereTemplateSlot::Fixed {
                                name,
                                term,
                                domain,
                                sort,
                                is_quote,
                                span,
                            } => {
                                let orig_str = pt.fcu.pool.sym_str(*name).to_string();
                                let (final_name, fresh_def) = introduced_map
                                    .get(orig_str.as_str())
                                    .map(|&(fnm, did)| (fnm.to_string(), Some(did)))
                                    .unwrap_or_else(|| {
                                        let mapped = rename_map
                                            .get(orig_str.as_str())
                                            .copied()
                                            .unwrap_or(orig_str.as_str());
                                        (mapped.to_string(), None)
                                    });
                                let host_term = if subst_open.is_empty() {
                                    *term
                                } else {
                                    semantic_pool::subst_term(
                                        &pt.fcu.pool,
                                        pt.tid,
                                        *term,
                                        0,
                                        &subst_open,
                                    )
                                };
                                let host_dom = if subst_open.is_empty() {
                                    *domain
                                } else {
                                    semantic_pool::subst_term(
                                        &pt.fcu.pool,
                                        pt.tid,
                                        *domain,
                                        0,
                                        &subst_open,
                                    )
                                };
                                let final_sym = pt.fcu.pool.intern_sym(pt.tid, &final_name);
                                scope
                                    .params
                                    .push((final_name, fresh_def, host_term, host_dom, *sort));
                                expanded_entries.push(fcu::ExpandedClauseEntry::Fixed {
                                    name: final_sym,
                                    def_id: fresh_def,
                                    term: host_term,
                                    domain: host_dom,
                                    sort: *sort,
                                    is_quote: *is_quote,
                                });
                                if is_where_template {
                                    template_slots.push(fcu::WhereTemplateSlot::Fixed {
                                        name: final_sym,
                                        term: host_term,
                                        domain: host_dom,
                                        sort: *sort,
                                        is_quote: *is_quote,
                                        span: *span,
                                    });
                                }
                            }
                        }
                    }
                    for cap in &target_caps {
                        let sub = subst_clause_item(&pt.fcu.pool, pt.tid, cap, &subst_open);
                        if clause_item_is_determined(&pt.fcu.pool, &sub) {
                            let sl =
                                encode_clauses(&pt.fcu.pool, pt.tid, std::slice::from_ref(&sub));
                            check_nominal_formation(exec, pt, sl, &[]).map_err(|msg| {
                                sig_error(
                                    pt.fcu,
                                    pt.active_unit,
                                    file.file_id,
                                    wu.span,
                                    format!("{msg} (in `where use {}`)", wu.path_text),
                                )
                            })?;
                        } else {
                            clauses.push(sub);
                        }
                    }
                }
            }
        }
    }

    let _ = owner_decl;
    Ok(ExpandedClausesOut {
        param_decls,
        clauses,
        expanded_entries,
        template_slots,
        referenced_templates,
    })
}

fn elaborate_clauses_direct(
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
    let base_idx = scope
        .params
        .iter()
        .filter_map(|(_, _, t, _, _)| match pt.fcu.pool.view(*t) {
            TermData::Bound {
                depth: 0, index, ..
            } => Some(index as usize + 1),
            _ => None,
        })
        .max()
        .unwrap_or(0);

    for (idx, cp) in clause_params.iter().enumerate() {
        let param_index = (base_idx + idx) as u32;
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
                    // `T :- Trait` (or `T :- Copy + Eq`) introduces a Type parameter PLUS
                    // `TraitBound` capabilities!
                    let param_bound = pt.fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::Bound {
                            depth: 0,
                            index: param_index,
                            sort: Sort::Type,
                        },
                    );
                    collect_super_traits(
                        exec,
                        pt,
                        file,
                        *trait_expr,
                        param_bound,
                        scope,
                        &mut clauses,
                    )?;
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

        let default_val = match &cp.kind {
            OwnedClauseParamKind::Optional(_, def_expr) => {
                eval_type_expr(exec, pt, file, *def_expr, scope)?
            }
            _ => TermId::ANY_TYPE,
        };
        let param_name = if cp.name.is_empty() {
            fcu::OptSymId::NONE
        } else {
            fcu::OptSymId::some(pt.fcu.pool.intern_sym(pt.tid, &cp.name))
        };
        let decl_param = ParamDecl {
            sort,
            domain,
            default_val,
            name: param_name,
        };
        param_decls.push(decl_param);

        // Bind a canonical rigid/bound parameter into lexical scope for subsequent clauses & body.
        let param_term = pt.fcu.pool.intern_term(
            pt.tid,
            &TermKey::Bound {
                depth: 0,
                index: param_index,
                sort,
            },
        );
        scope
            .params
            .push((cp.name.clone(), cp.def_id, param_term, domain, sort));
    }

    // Extract type-level `requires` clauses (`T :- Trait`, `T :- A + B`, `T == U`, `T != U`).
    let _ = owner_decl;
    for c in clause_constraints {
        if let OwnedClauseConstraintKind::Requires(expr_id) = c.kind {
            extract_type_clauses(exec, pt, file, expr_id, scope, &mut clauses)?;
        }
    }

    Ok((param_decls, clauses))
}

/// Split conjunctions before encoding capability facts. A solved trait
/// bound must not hide a still-symbolic value predicate in the other arm.
pub(crate) fn requires_conjuncts(
    file: &OwnedFileHir,
    root: OwnedExprId,
) -> SmallVec<[OwnedExprId; 4]> {
    let mut pending = SmallVec::<[OwnedExprId; 4]>::new();
    let mut result = SmallVec::new();
    pending.push(root);
    while let Some(expr) = pending.pop() {
        if expr.is_none() {
            continue;
        }
        if let OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::And, l, r) = file.expr(expr).kind
        {
            pending.push(r);
            pending.push(l);
        } else {
            result.push(expr);
        }
    }
    result
}

fn extract_type_clauses(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    scope: &mut TypeEvalScope,
    out: &mut SmallVec<[ClauseItem; 4]>,
) -> ElabResult<()> {
    if expr_id.is_none() {
        return Ok(());
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::Binary(_, l, _) if ghost_projection(file, *l).is_some() => {}
        OwnedExprKind::TraitBound(subj_expr, trait_expr) => {
            let subject = eval_type_expr(exec, pt, file, *subj_expr, scope)?;
            collect_super_traits(exec, pt, file, *trait_expr, subject, scope, out)?;
        }
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::Eq, l, r) => {
            let left = eval_type_expr(exec, pt, file, *l, scope)?;
            let right = eval_type_expr(exec, pt, file, *r, scope)?;
            if left != TermId::ANY_TYPE
                && right != TermId::ANY_TYPE
                && pt.fcu.pool.sort(left) != Sort::Runtime
                && pt.fcu.pool.sort(right) != Sort::Runtime
            {
                out.push(ClauseItem::TypeEq { left, right });
            }
        }
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::Ne, l, r) => {
            let left = eval_type_expr(exec, pt, file, *l, scope)?;
            let right = eval_type_expr(exec, pt, file, *r, scope)?;
            if left != TermId::ANY_TYPE
                && right != TermId::ANY_TYPE
                && pt.fcu.pool.sort(left) != Sort::Runtime
                && pt.fcu.pool.sort(right) != Sort::Runtime
            {
                out.push(ClauseItem::TypeNeq { left, right });
            }
        }
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::And, l, r) => {
            extract_type_clauses(exec, pt, file, *l, scope, out)?;
            extract_type_clauses(exec, pt, file, *r, scope, out)?;
        }
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::Or, _, _) => {
            if let Some(pred) = encode_symbolic_bool_clause(exec, pt, file, expr_id, scope)? {
                out.push(ClauseItem::ComptimePred {
                    expr: pred,
                    expected: true,
                });
            }
        }
        OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Not, inner) => {
            match &file.expr(*inner).kind {
                OwnedExprKind::TraitBound(subj_expr, trait_expr) => {
                    let subject = eval_type_expr(exec, pt, file, *subj_expr, scope)?;
                    let mut sub_scope = scope.clone();
                    sub_scope.self_ty = Some(subject);
                    if let Some((trait_id, trait_args)) =
                        eval_trait_application(exec, pt, file, *trait_expr, &sub_scope)?
                    {
                        out.push(ClauseItem::NotTraitBound {
                            subject,
                            trait_id,
                            trait_args,
                        });
                    }
                }
                OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::Eq, l, r) => {
                    let left = eval_type_expr(exec, pt, file, *l, scope)?;
                    let right = eval_type_expr(exec, pt, file, *r, scope)?;
                    if left != TermId::ANY_TYPE
                        && right != TermId::ANY_TYPE
                        && pt.fcu.pool.sort(left) != Sort::Runtime
                        && pt.fcu.pool.sort(right) != Sort::Runtime
                    {
                        out.push(ClauseItem::TypeNeq { left, right });
                    }
                }
                OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::Ne, l, r) => {
                    let left = eval_type_expr(exec, pt, file, *l, scope)?;
                    let right = eval_type_expr(exec, pt, file, *r, scope)?;
                    if left != TermId::ANY_TYPE
                        && right != TermId::ANY_TYPE
                        && pt.fcu.pool.sort(left) != Sort::Runtime
                        && pt.fcu.pool.sort(right) != Sort::Runtime
                    {
                        out.push(ClauseItem::TypeEq { left, right });
                    }
                }
                _ => {
                    if let OwnedExprKind::Application(callee, args) = &file.expr(*inner).kind
                        && args.len() == 1
                        && let Some(pred_name) =
                            crate::ptc_bridge::resolve_type_predicate_callee_in_scope(
                                exec, pt, file, scope, *callee,
                            )
                    {
                        let arg_expr = match args[0] {
                            OwnedArg::Positional(e)
                            | OwnedArg::Named(_, e)
                            | OwnedArg::Property(_, e)
                            | OwnedArg::Implicit(e)
                            | OwnedArg::Expand(e)
                            | OwnedArg::PostLambda(e) => e,
                        };
                        let subj_term = eval_type_expr(exec, pt, file, arg_expr, scope)?;
                        if subj_term != TermId::ANY_TYPE
                            && !term_contains_any_marker(&pt.fcu.pool, subj_term, 0)
                        {
                            let pred_sym = pt.fcu.pool.intern_sym(pt.tid, pred_name);
                            out.push(ClauseItem::TypePred {
                                pred: pred_sym,
                                subject: subj_term,
                                expected: false,
                            });
                            return Ok(());
                        }
                    }
                    let pred = eval_type_expr(exec, pt, file, *inner, scope)?;
                    if !term_contains_any_marker(&pt.fcu.pool, pred, 0)
                        && matches!(
                            pt.fcu.pool.view(pred),
                            TermData::ComptimeCall { .. }
                                | TermData::Bound { .. }
                                | TermData::ValBool(_)
                        )
                    {
                        out.push(ClauseItem::ComptimePred {
                            expr: pred,
                            expected: false,
                        });
                    }
                }
            }
        }
        _ => {
            // Recognize canonical `Type.predicates.<pred>(T)` in `requires` clauses (Issue #0405)
            // and record `is_tuple(T)` head refinements directly from HIR.
            if let OwnedExprKind::Application(callee, args) = &file.expr(expr_id).kind
                && args.len() == 1
                && let Some(pred_name) = crate::ptc_bridge::resolve_type_predicate_callee_in_scope(
                    exec, pt, file, scope, *callee,
                )
            {
                let arg_expr = match args[0] {
                    OwnedArg::Positional(e)
                    | OwnedArg::Named(_, e)
                    | OwnedArg::Property(_, e)
                    | OwnedArg::Implicit(e)
                    | OwnedArg::Expand(e)
                    | OwnedArg::PostLambda(e) => e,
                };
                if let Ok(subj_term) = eval_type_expr(exec, pt, file, arg_expr, scope)
                    && subj_term != TermId::ANY_TYPE
                    && !term_contains_any_marker(&pt.fcu.pool, subj_term, 0)
                {
                    if pred_name == "is_tuple"
                        && let Some(tuple_decl) = lookup_builtin_tuple_decl(pt.fcu, pt.tid)
                    {
                        scope
                            .known_type_heads
                            .push((subj_term, fcu::TypeHeadKey::normal_form(tuple_decl)));
                    }
                    let pred_sym = pt.fcu.pool.intern_sym(pt.tid, pred_name);
                    out.push(ClauseItem::TypePred {
                        pred: pred_sym,
                        subject: subj_term,
                        expected: true,
                    });
                    return Ok(());
                }
            }
            let pred = eval_type_expr(exec, pt, file, expr_id, scope)?;
            if let TermData::ComptimeCall { decl, args, .. } = pt.fcu.pool.view(pred) {
                let mut args_it = args.into_iter();
                if let (Some(subj_term), None) = (args_it.next(), args_it.next()) {
                    let is_tuple_pred =
                        crate::ptc_bridge::is_builtin_package_decl(pt.fcu, decl)
                            && pt.fcu.decls.meta(decl).is_some_and(|m| {
                                pt.fcu.pool.try_sym_str(m.name) == Some("is_tuple")
                            });
                    if is_tuple_pred {
                        if let Some(tuple_decl) = lookup_builtin_tuple_decl(pt.fcu, pt.tid) {
                            scope
                                .known_type_heads
                                .push((subj_term, fcu::TypeHeadKey::normal_form(tuple_decl)));
                        }
                    }
                }
            }
            if !term_contains_any_marker(&pt.fcu.pool, pred, 0)
                && matches!(
                    pt.fcu.pool.view(pred),
                    TermData::ComptimeCall { .. } | TermData::Bound { .. } | TermData::ValBool(_)
                )
            {
                out.push(ClauseItem::ComptimePred {
                    expr: pred,
                    expected: true,
                });
            }
        }
    }
    Ok(())
}

fn encode_symbolic_bool_clause(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    scope: &mut TypeEvalScope,
) -> ElabResult<Option<TermId>> {
    if expr_id.is_none() {
        return Ok(None);
    }
    let intern_tag = |pt: &PerThread<'_>, name: &str| -> TermId {
        let sym = pt.fcu.pool.intern_sym(pt.tid, name);
        pt.fcu.pool.intern_term(pt.tid, &TermKey::ValSymbol(sym))
    };
    match &file.expr(expr_id).kind {
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::Or, l, r) => {
            let el = encode_symbolic_bool_clause(exec, pt, file, *l, scope)?;
            let er = encode_symbolic_bool_clause(exec, pt, file, *r, scope)?;
            match (el, er) {
                (Some(TermId::VAL_TRUE), _) | (_, Some(TermId::VAL_TRUE)) => {
                    Ok(Some(TermId::VAL_TRUE))
                }
                (Some(TermId::VAL_FALSE), other) | (other, Some(TermId::VAL_FALSE)) => Ok(other),
                (Some(lt), Some(rt)) => {
                    let tag = intern_tag(pt, "__flurry_pred_or");
                    Ok(Some(
                        pt.fcu
                            .pool
                            .intern_term(pt.tid, &TermKey::ValTuple(&[tag, lt, rt])),
                    ))
                }
                _ => Ok(None),
            }
        }
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::And, l, r) => {
            let el = encode_symbolic_bool_clause(exec, pt, file, *l, scope)?;
            let er = encode_symbolic_bool_clause(exec, pt, file, *r, scope)?;
            match (el, er) {
                (Some(TermId::VAL_FALSE), _) | (_, Some(TermId::VAL_FALSE)) => {
                    Ok(Some(TermId::VAL_FALSE))
                }
                (Some(TermId::VAL_TRUE), other) | (other, Some(TermId::VAL_TRUE)) => Ok(other),
                (Some(lt), Some(rt)) => {
                    let tag = intern_tag(pt, "__flurry_pred_and");
                    Ok(Some(
                        pt.fcu
                            .pool
                            .intern_term(pt.tid, &TermKey::ValTuple(&[tag, lt, rt])),
                    ))
                }
                _ => Ok(None),
            }
        }
        OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Not, inner) => {
            let ei = encode_symbolic_bool_clause(exec, pt, file, *inner, scope)?;
            match ei {
                Some(TermId::VAL_TRUE) => Ok(Some(TermId::VAL_FALSE)),
                Some(TermId::VAL_FALSE) => Ok(Some(TermId::VAL_TRUE)),
                Some(it) => {
                    let tag = intern_tag(pt, "__flurry_pred_not");
                    Ok(Some(
                        pt.fcu
                            .pool
                            .intern_term(pt.tid, &TermKey::ValTuple(&[tag, it])),
                    ))
                }
                None => Ok(None),
            }
        }
        OwnedExprKind::Binary(op @ (crate::hir_repr::OwnedBinOp::Eq | crate::hir_repr::OwnedBinOp::Ne), l, r) => {
            let left = eval_type_expr(exec, pt, file, *l, scope)?;
            let right = eval_type_expr(exec, pt, file, *r, scope)?;
            if left == TermId::ANY_TYPE
                || right == TermId::ANY_TYPE
                || pt.fcu.pool.sort(left) == Sort::Runtime
                || pt.fcu.pool.sort(right) == Sort::Runtime
            {
                return Ok(None);
            }
            let is_eq = matches!(op, crate::hir_repr::OwnedBinOp::Eq);
            if !term_contains_any_marker(&pt.fcu.pool, left, 0)
                && !term_contains_any_marker(&pt.fcu.pool, right, 0)
            {
                if terms_equal_comptime_value(&pt.fcu.pool, left, right) {
                    return Ok(Some(if is_eq {
                        TermId::VAL_TRUE
                    } else {
                        TermId::VAL_FALSE
                    }));
                }
                if crate::exprs::is_closed_concrete_term_rec(&pt.fcu.pool, left, 0, false)
                    && crate::exprs::is_closed_concrete_term_rec(&pt.fcu.pool, right, 0, false)
                {
                    return Ok(Some(if !is_eq {
                        TermId::VAL_TRUE
                    } else {
                        TermId::VAL_FALSE
                    }));
                }
            }
            let tag = intern_tag(pt, if is_eq { "__flurry_pred_eq" } else { "__flurry_pred_ne" });
            Ok(Some(
                pt.fcu
                    .pool
                    .intern_term(pt.tid, &TermKey::ValTuple(&[tag, left, right])),
            ))
        }
        OwnedExprKind::Application(callee, args)
            if args.len() == 1
                && crate::ptc_bridge::resolve_type_predicate_callee_in_scope(
                    exec, pt, file, scope, *callee,
                )
                .is_some() =>
        {
            let pred_name = crate::ptc_bridge::resolve_type_predicate_callee_in_scope(
                exec, pt, file, scope, *callee,
            )
            .unwrap();
            let arg_expr = match args[0] {
                OwnedArg::Positional(e)
                | OwnedArg::Named(_, e)
                | OwnedArg::Property(_, e)
                | OwnedArg::Implicit(e)
                | OwnedArg::Expand(e)
                | OwnedArg::PostLambda(e) => e,
            };
            let subj = eval_type_expr(exec, pt, file, arg_expr, scope)?;
            if subj == TermId::ANY_TYPE || term_contains_any_marker(&pt.fcu.pool, subj, 0) {
                return Ok(None);
            }
            if let Some(actual) = pt.fcu.eval_builtin_type_predicate(pred_name, subj) {
                return Ok(Some(if actual {
                    TermId::VAL_TRUE
                } else {
                    TermId::VAL_FALSE
                }));
            }
            let tag = intern_tag(pt, "__flurry_pred_type_pred");
            let pred_term = intern_tag(pt, pred_name);
            Ok(Some(
                pt.fcu
                    .pool
                    .intern_term(pt.tid, &TermKey::ValTuple(&[tag, pred_term, subj])),
            ))
        }
        _ => {
            let pred = eval_type_expr(exec, pt, file, expr_id, scope)?;
            if !term_contains_any_marker(&pt.fcu.pool, pred, 0)
                && matches!(
                    pt.fcu.pool.view(pred),
                    TermData::ComptimeCall { .. } | TermData::Bound { .. } | TermData::ValBool(_)
                )
            {
                Ok(Some(pred))
            } else {
                Ok(None)
            }
        }
    }
}

fn collect_trait_application_parts<'a>(
    pt: &mut PerThread<'_>,
    file: &'a OwnedFileHir,
    expr_id: OwnedExprId,
    raw_args: &mut SmallVec<[&'a OwnedArg; 4]>,
) -> Option<DeclId> {
    if expr_id.is_none() {
        return None;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::ResolvedDef { def_id, .. } => file.resolve_def(def_id.0, def_id.1),
        OwnedExprKind::Path { segments, res } => {
            let decl = res
                .and_then(|(p, i)| file.resolve_def(p, i))
                .or_else(|| resolve_path_in_fcu(pt, file, segments));
            if let Some(last) = segments.last() {
                for a in &last.args {
                    raw_args.push(a);
                }
            }
            decl
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            let sym = pt.fcu.pool.intern_sym(pt.tid, name);
            lookup_module_or_prelude_export(pt, file.module, file.pkg, sym)
        }
        OwnedExprKind::Application(head, call_args)
        | OwnedExprKind::ExtendedApplication(head, call_args)
        | OwnedExprKind::NFApplication(head, call_args) => {
            let decl = collect_trait_application_parts(pt, file, *head, raw_args)?;
            for a in call_args {
                raw_args.push(a);
            }
            Some(decl)
        }
        _ => None,
    }
}

fn replace_rigid_term(
    pool: &semantic_pool::SemanticPool,
    tid: ThreadId,
    term: TermId,
    from_rigid: TermId,
    to_term: TermId,
    depth: u32,
) -> TermId {
    if term == from_rigid {
        return to_term;
    }
    if depth > 24 {
        return term;
    }
    semantic_pool::runtime_env::map_term_children(pool, tid, term, |child, extra_binders| {
        let shifted_from = if extra_binders > 0 {
            semantic_pool::shift_bound(pool, tid, from_rigid, extra_binders as i32, 0)
        } else {
            from_rigid
        };
        let shifted_to = if extra_binders > 0 {
            semantic_pool::shift_bound(pool, tid, to_term, extra_binders as i32, 0)
        } else {
            to_term
        };
        replace_rigid_term(pool, tid, child, shifted_from, shifted_to, depth + 1)
    })
}

pub fn eval_trait_application(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    scope: &TypeEvalScope,
) -> ElabResult<Option<(DeclId, SmallVec<[TermId; 2]>)>> {
    eval_trait_application_for_subject(exec, pt, file, expr_id, scope, scope.self_ty)
}

/// Explicit arguments resolve in the caller's lexical scope. A default in
/// the trait declaration instead refers to the subject of this application.
pub(crate) fn eval_trait_application_for_subject(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    scope: &TypeEvalScope,
    subject: Option<TermId>,
) -> ElabResult<Option<(DeclId, SmallVec<[TermId; 2]>)>> {
    if expr_id.is_none() {
        return Ok(None);
    }
    let mut raw_args: SmallVec<[&OwnedArg; 4]> = SmallVec::new();
    let Some(trait_decl) = collect_trait_application_parts(pt, file, expr_id, &mut raw_args) else {
        return Ok(None);
    };

    // Canonicalize positional, named (`.Rhs = ...`, `.postfix = "..."`), and optional defaulted
    // trait arguments against the trait's declared parameter list.
    let is_trait = pt
        .fcu
        .decls
        .meta(trait_decl)
        .is_some_and(|m| m.kind == DeclKind::Trait);
    if is_trait && let Ok(tr_hdr) = pt.ensure_trait_header(trait_decl, exec).copied() {
        let tr_params = fcu_tyres::decode_param_decls(&pt.fcu.pool, tr_hdr.type_params);
        if !tr_params.is_empty() {
            let mut slots: SmallVec<[Option<TermId>; 4]> =
                smallvec::smallvec![None; tr_params.len()];
            let mut pos_idx = 0usize;
            for a in &raw_args {
                match a {
                    OwnedArg::Positional(ae) => {
                        let val = eval_type_expr(exec, pt, file, *ae, scope)?;
                        while pos_idx < slots.len() && slots[pos_idx].is_some() {
                            pos_idx += 1;
                        }
                        if pos_idx < slots.len() {
                            slots[pos_idx] = Some(val);
                            pos_idx += 1;
                        }
                    }
                    OwnedArg::Named(name, ae) => {
                        let val = eval_type_expr(exec, pt, file, *ae, scope)?;
                        let target_slot = tr_params.iter().position(|pd| {
                            pd.name
                                .get()
                                .is_some_and(|sym| pt.fcu.pool.sym_str(sym) == name.as_str())
                        });
                        if let Some(idx) = target_slot {
                            slots[idx] = Some(val);
                        } else {
                            while pos_idx < slots.len() && slots[pos_idx].is_some() {
                                pos_idx += 1;
                            }
                            if pos_idx < slots.len() {
                                slots[pos_idx] = Some(val);
                                pos_idx += 1;
                            }
                        }
                    }
                    _ => {}
                }
            }
            // Fill omitted optional parameters from their declared defaults, substituting
            // `Self` (the trait's `self_param`) and earlier bound trait arguments.
            let mut bound_so_far: SmallVec<[TermId; 4]> = SmallVec::with_capacity(tr_params.len());
            for (i, pd) in tr_params.iter().enumerate() {
                if let Some(val) = slots[i] {
                    bound_so_far.push(val);
                } else if pd.default_val != TermId::ANY_TYPE {
                    let mut def_term = pd.default_val;
                    if let Some(subj) = subject {
                        def_term = replace_rigid_term(
                            &pt.fcu.pool,
                            pt.tid,
                            def_term,
                            tr_hdr.self_param,
                            subj,
                            0,
                        );
                    }
                    if !bound_so_far.is_empty() {
                        def_term = semantic_pool::subst_term(
                            &pt.fcu.pool,
                            pt.tid,
                            def_term,
                            0,
                            &bound_so_far,
                        );
                    }
                    def_term = normalize_deferred_error_result(exec, pt, def_term);
                    slots[i] = Some(def_term);
                    bound_so_far.push(def_term);
                } else {
                    bound_so_far.push(TermId::ANY_TYPE);
                }
            }
            let mut args: SmallVec<[TermId; 2]> = SmallVec::new();
            if let Some(last_some) = slots.iter().rposition(|s| s.is_some()) {
                for s in &slots[..=last_some] {
                    args.push(s.unwrap_or(TermId::ANY_TYPE));
                }
            }
            return Ok(Some((trait_decl, args)));
        }
    }

    let mut args = SmallVec::new();
    for a in raw_args {
        if let OwnedArg::Positional(ae) | OwnedArg::Named(_, ae) | OwnedArg::Property(_, ae) = a {
            args.push(eval_type_expr(exec, pt, file, *ae, scope)?);
        }
    }
    Ok(Some((trait_decl, args)))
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
    if let Some(&(_, _, term)) = scope
        .runtime_inputs
        .iter()
        .find(|&&(fid, id, _)| fid == file.file_id && id == expr_id)
    {
        return Ok(term);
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
        OwnedExprKind::SelfValue => Ok(scope
            .lookup_clause_param("self", None)
            .unwrap_or(TermId::ANY_TYPE)),
        OwnedExprKind::TyPlaceholder => Ok(TermId::ANY_TYPE),
        OwnedExprKind::Builtin(name) => {
            if let Some(prim) = builtin_name_to_primitive(name) {
                return Ok(pool.intern_term(tid, &TermKey::Primitive(prim)));
            }
            if let Some(attr_id) = fcu::BuiltinAttrId::from_builtin_sym(name) {
                let builtin_pkgs = &pt.fcu.protocols.builtin_implementation_packages;
                if builtin_pkgs.is_empty() || builtin_pkgs.contains(&file.pkg) {
                    return Ok(pool.intern_term(
                        tid,
                        &TermKey::ValBuiltinAttr {
                            id: attr_id,
                            payload: TermId::UNIT,
                        },
                    ));
                }
            }
            if matches!(
                name.as_str(),
                "Tuple" | "Pointer" | "Optional" | "ErrorQualified"
            ) {
                let sym = pool.intern_sym(tid, name);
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
        OwnedExprKind::Ref(inner) => {
            if let Some(d) = resolve_expr_to_decl(pt, file, *inner)
                && pt
                    .fcu
                    .decls
                    .meta(d)
                    .is_some_and(|m| m.kind == DeclKind::Static)
            {
                let gid = pt
                    .fcu
                    .runtime_origins
                    .get_or_intern(fcu::GlobalRuntimeOrigin::StaticAddr(d));
                return Ok(pool.intern_term(tid, &TermKey::RuntimeGlobal(gid)));
            }
            Ok(TermId::ANY_TYPE)
        }
        OwnedExprKind::TyClosure(ctx_e, sig_e) => {
            let context = eval_type_expr(exec, pt, file, *ctx_e, scope)?;
            if matches!(
                pool.view(context),
                TermData::Bound { .. } | TermData::Rigid { .. }
            ) && let Some((_, _, _, domain, sort)) =
                scope.params.iter().rev().find(|p| p.2 == context)
                && (*sort != Sort::ComptimeValue || !is_closure_domain(pool, *domain))
            {
                return Err(sig_error(
                    pt.fcu,
                    pt.active_unit,
                    file.file_id,
                    file.expr(*ctx_e).span,
                    "expected a closure environment parameter of domain `Type.vars.Closure`",
                ));
            }
            let signature = eval_type_expr(exec, pt, file, *sig_e, scope)?;
            Ok(pool.intern_term(tid, &TermKey::ContextualClosure { context, signature }))
        }
        OwnedExprKind::TyClosureEnvironment(bindings) => {
            if bindings.is_empty() {
                return Ok(TermId::VAL_EMPTY_CLOSURE_CTX);
            }
            let mut tys = SmallVec::<[TermId; 4]>::with_capacity(bindings.len());
            for (_, ty_e) in bindings {
                tys.push(eval_type_expr(exec, pt, file, *ty_e, scope)?);
            }
            Ok(pool.intern_term(tid, &TermKey::ClosureContextValue(&tys)))
        }
        OwnedExprKind::TyOptional(inner) => {
            let t = eval_type_expr(exec, pt, file, *inner, scope)?;
            Ok(pool.intern_term(tid, &TermKey::Optional(t)))
        }
        OwnedExprKind::LiftType(inner) => {
            let t = eval_type_expr(exec, pt, file, *inner, scope)?;
            Ok(pool.intern_term(tid, &TermKey::Lift(t)))
        }
        OwnedExprKind::Defer(inner) => eval_type_expr(exec, pt, file, *inner, scope),
        OwnedExprKind::TyTraitObject(inner) => {
            if let Some((iface, args)) = eval_trait_application(exec, pt, file, *inner, scope)?
                && pt
                    .fcu
                    .decls
                    .meta(iface)
                    .is_some_and(|m| m.kind == DeclKind::Trait)
            {
                Ok(pool.intern_term(
                    tid,
                    &TermKey::TraitObject {
                        interface: iface,
                        args: &args,
                    },
                ))
            } else {
                let got_str = eval_type_expr(exec, pt, file, *inner, scope)
                    .ok()
                    .filter(|&t| t != TermId::ANY_TYPE)
                    .map(|t| crate::type_display::format_term(pt.fcu, t))
                    .unwrap_or_else(|| "non-trait".to_string());
                Err(sig_error(
                    pt.fcu,
                    pt.active_unit,
                    file.file_id,
                    expr.span,
                    format!("expected a trait after `dyn`, found `{got_str}`"),
                ))
            }
        }
        OwnedExprKind::RefinedType { requirement, base } => {
            let base_ty = eval_type_expr(exec, pt, file, *base, scope)?;
            // Unwrap `{ Itself :- Trait }` block/paren wrapper around the refinement proposition.
            let mut req_id = *requirement;
            for _ in 0..4 {
                match &file.expr(req_id).kind {
                    OwnedExprKind::Block(blk) if blk.stmts.is_empty() => {
                        if let Some(tail) = blk.expr {
                            req_id = tail;
                        } else {
                            break;
                        }
                    }
                    _ => break,
                }
            }
            if let Some(guarantees) = parse_callback_refinement_guarantees(exec, pt, file, req_id) {
                let core = pool.callback_base(base_ty);
                let is_callable = matches!(
                    pool.view(core),
                    TermData::Function { .. }
                        | TermData::PureFunction(_)
                        | TermData::UnsafeFunction(_)
                        | TermData::ComptimeFunction(_)
                        | TermData::AbiFunction { .. }
                        | TermData::ContextualClosure { .. }
                        | TermData::Closure { .. }
                );
                if is_callable {
                    return Ok(pool.intern_term(
                        tid,
                        &TermKey::RefinedCallback {
                            base: base_ty,
                            guarantees,
                        },
                    ));
                }
            }
            let mut sub_scope = scope.clone();
            sub_scope.self_ty = Some(base_ty);
            if let OwnedExprKind::TraitBound(_, trait_expr) = &file.expr(req_id).kind
                && let Some((iface, args)) =
                    eval_trait_application(exec, pt, file, *trait_expr, &sub_scope)?
            {
                return Ok(pool.intern_term(
                    tid,
                    &TermKey::RefinedTrait {
                        base: base_ty,
                        interface: iface,
                        args: &args,
                    },
                ));
            }
            Ok(base_ty)
        }
        OwnedExprKind::ErrorQualifiedType(err_expr, res_expr) => {
            let res_ty = eval_type_expr(exec, pt, file, *res_expr, scope)?;
            let mut errors: SmallVec<[TermId; 4]> = SmallVec::new();
            collect_error_row_items(exec, pt, file, *err_expr, scope, &mut errors)?;
            if errors.len() == 1 && matches!(pool.view(errors[0]), TermData::ComptimeCall { .. }) {
                return Ok(pool.intern_term(
                    tid,
                    &TermKey::DeferredErrorResult {
                        errors: errors[0],
                        result: res_ty,
                    },
                ));
            }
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
            let mut fn_scope = scope.shifted_by(pool, tid, 1);
            let mut specs = SmallVec::<[ParamSpec; 8]>::with_capacity(params.len());
            let mut collector_idx = None;
            for (i, p) in params.iter().enumerate() {
                if matches!(p.kind, OwnedTyParamKind::Variadic(..)) {
                    collector_idx = Some(i as u32);
                }
                let (ty, mut sort) = elaborate_ty_param(exec, pt, file, p, &fn_scope)?;
                if (*is_nf || *is_comptime)
                    && !p.is_quote()
                    && !matches!(pool.view(ty), TermData::Lift(_))
                    && sort == Sort::Runtime
                {
                    sort = if ty == TermId::TYPE {
                        Sort::Type
                    } else {
                        Sort::ComptimeValue
                    };
                }
                specs.push(ParamSpec { ty, sort });
                let dep_name = match &p.kind {
                    OwnedTyParamKind::PositionalDependencyCatched(n, _)
                    | OwnedTyParamKind::Optional(n, _, _)
                    | OwnedTyParamKind::Variadic(n, _) => Some(n.as_str()),
                    _ => None,
                };
                if let Some(n) = dep_name {
                    let bterm = pool.intern_term(
                        tid,
                        &TermKey::Bound {
                            depth: 0,
                            index: i as u32,
                            sort,
                        },
                    );
                    fn_scope.params.push((n.to_string(), None, bterm, ty, sort));
                }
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
                        collector_index: collector_idx,
                    },
                );
            } else if *is_comptime {
                t = pool.intern_term(tid, &TermKey::ComptimeFunction(t));
            }
            if *is_pure {
                t = pool.intern_term(tid, &TermKey::PureFunction(t));
            }
            if *is_unsafe {
                t = pool.intern_term(tid, &TermKey::UnsafeFunction(t));
            }
            Ok(t)
        }
        OwnedExprKind::TyFnArrow(lhs, rhs) => {
            let mut fn_scope = scope.shifted_by(pool, tid, 1);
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
                    let (ty, mut sort) = elaborate_ty_param(exec, pt, file, p, &fn_scope)?;
                    if (*is_nf || *is_comptime)
                        && !p.is_quote()
                        && !matches!(pool.view(ty), TermData::Lift(_))
                        && sort == Sort::Runtime
                    {
                        sort = if ty == TermId::TYPE {
                            Sort::Type
                        } else {
                            Sort::ComptimeValue
                        };
                    }
                    specs.push(ParamSpec { ty, sort });
                    // Bind dependent parameter name (`comptime T: Type, values: List<T>`) into
                    // `fn_scope` at `depth = 0` so later param types and return type resolve `T`!
                    let dep_name = match &p.kind {
                        OwnedTyParamKind::PositionalDependencyCatched(n, _)
                        | OwnedTyParamKind::Optional(n, _, _)
                        | OwnedTyParamKind::Variadic(n, _) => Some(n.as_str()),
                        _ => None,
                    };
                    if let Some(n) = dep_name {
                        let bterm = pool.intern_term(
                            tid,
                            &TermKey::Bound {
                                depth: 0,
                                index: i as u32,
                                sort,
                            },
                        );
                        fn_scope.params.push((n.to_string(), None, bterm, ty, sort));
                    }
                }
                let ret = eval_type_expr(exec, pt, file, *rhs, &fn_scope)?;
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
                }
                if *is_unsafe {
                    t = pool.intern_term(tid, &TermKey::UnsafeFunction(t));
                }
                return Ok(t);
            }
            let ret = eval_type_expr(exec, pt, file, *rhs, &fn_scope)?;
            let arg = eval_type_expr(exec, pt, file, *lhs, &fn_scope)?;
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
        OwnedExprKind::Attributed(..) => {
            let (target, abi) =
                crate::attributes::attributed_target(exec, pt, file, expr_id, scope)?;
            if let Some(abi) = abi {
                eval_foreign_fn_type(exec, pt, file, target, scope, expr.span, abi)
            } else {
                eval_type_expr(exec, pt, file, target, scope)
            }
        }
        OwnedExprKind::ContextualExprType(ctx, result)
        | OwnedExprKind::UnsafeContextualExprType(ctx, result) => {
            let is_unsafe = matches!(
                file.expr(expr_id).kind,
                OwnedExprKind::UnsafeContextualExprType(..)
            );
            let mut pairs = SmallVec::<[(fcu::SymId, TermId); 4]>::with_capacity(ctx.len());
            for b in ctx {
                let bsym = pool.intern_sym(tid, &b.name);
                let bty = eval_type_expr(exec, pt, file, b.ty, scope)?;
                validate_cmtt_runtime_interface_type(exec, pt, bty, file.expr(b.ty).span)?;
                pairs.push((bsym, bty));
            }
            let res_ty = eval_type_expr(exec, pt, file, *result, scope)?;
            validate_cmtt_runtime_interface_type(exec, pt, res_ty, file.expr(*result).span)?;
            Ok(pool.intern_code_expr(tid, &pairs, res_ty, is_unsafe))
        }
        OwnedExprKind::ContextualPatternType(subj, ctx) => {
            let subj_ty = eval_type_expr(exec, pt, file, *subj, scope)?;
            validate_cmtt_runtime_interface_type(exec, pt, subj_ty, file.expr(*subj).span)?;
            let mut pairs = SmallVec::<[(fcu::SymId, TermId); 4]>::with_capacity(ctx.len());
            for b in ctx {
                let bsym = pool.intern_sym(tid, &b.name);
                let bty = eval_type_expr(exec, pt, file, b.ty, scope)?;
                validate_cmtt_runtime_interface_type(exec, pt, bty, file.expr(b.ty).span)?;
                pairs.push((bsym, bty));
            }
            Ok(pool.intern_term(
                tid,
                &TermKey::CodePattern {
                    subject: subj_ty,
                    context: &pairs,
                },
            ))
        }
        OwnedExprKind::Tuple(items) => {
            let mut ts = SmallVec::<[TermId; 8]>::with_capacity(items.len());
            for &it in items {
                ts.push(eval_type_expr(exec, pt, file, it, scope)?);
            }
            if ts.is_empty() {
                Ok(pool.intern_term(tid, &TermKey::Tuple(&[])))
            } else {
                // Parenthesized `(a, b)` is always a tuple value (`ValTuple`), never a tuple type
                // (`Tuple<A, B>`). Valid as a value argument (`Key<[bool], (true,)>`), rejected in
                // type position (`fn f(x: (u32, bool))`) by `validate_is_type_term`.
                Ok(pool.intern_term(tid, &TermKey::ValTuple(&ts)))
            }
        }
        OwnedExprKind::List(items) => {
            let mut vals = SmallVec::<[TermId; 8]>::with_capacity(items.len());
            for &it in items {
                vals.push(eval_type_expr(exec, pt, file, it, scope)?);
            }
            Ok(pool.intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: TermId::ANY_TYPE,
                    parts: &vals,
                },
            ))
        }
        OwnedExprKind::ResolvedClauseParam(name, did) => {
            if let Some(t) = scope.lookup_clause_param(name, Some(*did)) {
                return Ok(t);
            }
            Ok(TermId::ANY_TYPE)
        }
        OwnedExprKind::ResolvedLocal(name, _) | OwnedExprKind::ResolvedFnParam(name, _) => {
            if let Some(t) = scope.lookup_clause_param(name, None) {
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
                if let Some(t) = resolve_impl_assoc_type_in_scope(exec, pt, decl, scope)? {
                    return Ok(t);
                }
                return resolve_decl_as_type_in_scope(exec, pt, decl, &[], scope.self_ty);
            }
            Ok(TermId::ANY_TYPE)
        }
        OwnedExprKind::ResolvedDef { def_id, name, .. } => {
            if let Some(t) = scope.lookup_clause_param(name, Some(*def_id)) {
                return Ok(t);
            }
            if let Some(decl) = file.resolve_def(def_id.0, def_id.1) {
                if let Some(t) = resolve_impl_assoc_type_in_scope(exec, pt, decl, scope)? {
                    return Ok(t);
                }
                return resolve_decl_as_type_in_scope(exec, pt, decl, &[], scope.self_ty);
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
            let mut raw_args = SmallVec::<[RawTypeArg; 8]>::new();
            let mut has_explicit_app = false;
            for seg in segments {
                if !seg.args.is_empty() {
                    has_explicit_app = true;
                }
                for a in &seg.args {
                    match a {
                        OwnedArg::Property(_, e) => {
                            return Err(sig_error(
                                pt.fcu,
                                pt.active_unit,
                                file.file_id,
                                file.expr(*e).span,
                                "property cannot bind a type parameter".to_string(),
                            ));
                        }
                        OwnedArg::Positional(ae)
                        | OwnedArg::Implicit(ae)
                        | OwnedArg::PostLambda(ae) => {
                            let val = eval_type_expr(exec, pt, file, *ae, scope)?;
                            raw_args.push(RawTypeArg::Positional(val, file.expr(*ae).span));
                        }
                        OwnedArg::Named(name, ae) => {
                            let sym = pool.intern_sym(tid, name);
                            let val = eval_type_expr(exec, pt, file, *ae, scope)?;
                            raw_args.push(RawTypeArg::Named(sym, val, file.expr(*ae).span));
                        }
                        OwnedArg::Expand(ae) => {
                            let val = eval_type_expr(exec, pt, file, *ae, scope)?;
                            raw_args.push(RawTypeArg::Expand(val, file.expr(*ae).span));
                        }
                    }
                }
            }
            let decl = res
                .and_then(|(p, i)| file.resolve_def(p, i))
                .or_else(|| resolve_path_in_fcu(pt, file, segments));
            if let Some(d) = decl {
                if !has_explicit_app
                    && raw_args.is_empty()
                    && let Some(t) = resolve_impl_assoc_type_in_scope(exec, pt, d, scope)?
                {
                    return Ok(t);
                }
                return resolve_decl_as_type_with_raw_args_in_scope(
                    exec,
                    pt,
                    d,
                    &raw_args,
                    has_explicit_app,
                    scope.self_ty,
                    Some(scope),
                    file.file_id,
                    expr.span,
                );
            }
            Ok(TermId::ANY_TYPE)
        }
        // Brace expressions construct values. Their fields are elaborated in
        // the body and cannot be used as raw type parameters during probing.
        OwnedExprKind::ExtendedApplication(..) => Ok(TermId::ANY_TYPE),
        OwnedExprKind::Application(head, args) | OwnedExprKind::NFApplication(head, args) => {
            let mut raw_args = SmallVec::<[RawTypeArg; 8]>::with_capacity(args.len());
            let mut pos_args = SmallVec::<[TermId; 8]>::with_capacity(args.len());
            // When calling a parameterized comptime fn like `SoaTuple<f32, f32, u64>()` or
            // `StructOfTuple<f32, f32, u64>()`, the AST is `Application(NFApplication(head, nf_args), call_args)`.
            // Evaluate the `<...>` clause args FIRST so they are not dropped!
            let effective_head =
                if let OwnedExprKind::NFApplication(inner_head, nf_args) = &file.expr(*head).kind {
                    for a in nf_args {
                        match a {
                            OwnedArg::Property(_, e) => {
                                return Err(sig_error(
                                    pt.fcu,
                                    pt.active_unit,
                                    file.file_id,
                                    file.expr(*e).span,
                                    "property cannot bind a type parameter".to_string(),
                                ));
                            }
                            OwnedArg::Named(name, e) => {
                                let sym = pool.intern_sym(tid, name);
                                let val = eval_type_expr(exec, pt, file, *e, scope)?;
                                raw_args.push(RawTypeArg::Named(sym, val, file.expr(*e).span));
                            }
                            OwnedArg::Expand(e) => {
                                let val = eval_type_expr(exec, pt, file, *e, scope)?;
                                pos_args.push(val);
                                raw_args.push(RawTypeArg::Expand(val, file.expr(*e).span));
                            }
                            OwnedArg::Positional(e)
                            | OwnedArg::Implicit(e)
                            | OwnedArg::PostLambda(e) => {
                                let val = eval_type_expr(exec, pt, file, *e, scope)?;
                                pos_args.push(val);
                                raw_args.push(RawTypeArg::Positional(val, file.expr(*e).span));
                            }
                        }
                    }
                    *inner_head
                } else {
                    *head
                };
            let clause_count = raw_args.len();
            for a in args {
                match a {
                    OwnedArg::Property(_, e) => {
                        return Err(sig_error(
                            pt.fcu,
                            pt.active_unit,
                            file.file_id,
                            file.expr(*e).span,
                            "property cannot bind a type parameter".to_string(),
                        ));
                    }
                    OwnedArg::Named(name, e) => {
                        let sym = pool.intern_sym(tid, name);
                        let val = eval_type_expr(exec, pt, file, *e, scope)?;
                        raw_args.push(RawTypeArg::Named(sym, val, file.expr(*e).span));
                    }
                    OwnedArg::Expand(e) => {
                        let val = eval_type_expr(exec, pt, file, *e, scope)?;
                        pos_args.push(val);
                        raw_args.push(RawTypeArg::Expand(val, file.expr(*e).span));
                    }
                    OwnedArg::Positional(e) | OwnedArg::Implicit(e) | OwnedArg::PostLambda(e) => {
                        let val = eval_type_expr(exec, pt, file, *e, scope)?;
                        pos_args.push(val);
                        raw_args.push(RawTypeArg::Positional(val, file.expr(*e).span));
                    }
                }
            }
            // Direct `.BitVec'builtin<N>` primitive type constructor (used only in the
            // concentrated binding definition `pub typealias BitVec<n: Integer> = .BitVec'builtin<n>;`).
            // All user/library references (`BitVec<N>`) resolve via `resolve_expr_to_decl` ->
            // `fcu.decls.is_builtin_bitvec(decl)` with zero string-name special casing (`AGENTS.md` §5).
            if matches!(&file.expr(effective_head).kind, OwnedExprKind::Builtin(n) if n == "BitVec")
                && let Some(&width_term) = pos_args.first()
                && let TermData::ValInt(big) = pool.view(width_term)
                && let Some(w) = big.to_i32()
                && w >= 0
            {
                return Ok(pool.intern_term(tid, &TermKey::Primitive(Primitive::BitVec(w as u32))));
            }
            if matches!(
                &file.expr(effective_head).kind,
                OwnedExprKind::Builtin(n) if n == "ArbitraryWidthInteger"
            ) {
                let mut width_term = pos_args.first().copied();
                let mut signed_term: Option<TermId> = None;
                for arg in &raw_args {
                    if let RawTypeArg::Named(sym, val, _) = arg {
                        match pool.sym_str(*sym) {
                            "width" => width_term = Some(*val),
                            "signed" => signed_term = Some(*val),
                            _ => {}
                        }
                    }
                }
                if let Some(wt) = width_term
                    && let TermData::ValInt(big) = pool.view(wt)
                    && let Some(w) = big.to_i32()
                    && w > 0
                    && w <= u8::MAX as i32
                {
                    let signed = match signed_term.map(|s| pool.view(s)) {
                        None => Some(false),
                        Some(TermData::ValBool(b)) => Some(b),
                        _ => None,
                    };
                    if let Some(is_signed) = signed
                        && let Some(prim) = Primitive::fixed_integer(is_signed, w as u8)
                    {
                        return Ok(pool.intern_term(tid, &TermKey::Primitive(prim)));
                    }
                }
            }
            let resolved = resolve_expr_to_decl(pt, file, effective_head);
            // A leaf lookup can name an associated declaration, but only
            // the projected receiver determines the bound function value.
            let projected_call = matches!(expr.kind, OwnedExprKind::Application(..))
                && matches!(
                    file.expr(effective_head).kind,
                    OwnedExprKind::Projection(..)
                )
                && resolved.is_none_or(|id| {
                    pt.fcu.decls.meta(id).is_some_and(|m| {
                        matches!(m.kind, DeclKind::AssocType | DeclKind::AssocConst)
                    })
                });
            if projected_call {
                let head = eval_type_expr(exec, pt, file, effective_head, scope)?;
                if matches!(
                    pool.view(head),
                    TermData::FieldType { .. } | TermData::AssociatedType { .. }
                ) && !term_contains_symbolic(pool, head, 0)
                    && !term_contains_any_marker(pool, head, 0)
                    && let TermData::ValFunction { decl, args } =
                        pool.view(normalize_deferred_error_result(exec, pt, head))
                {
                    let bound: SmallVec<[_; 8]> = args
                        .into_iter()
                        .map(|t| RawTypeArg::Positional(t, expr.span))
                        .collect();
                    if let Some(result) = eval_applied_comptime_fn(
                        exec,
                        pt,
                        decl,
                        &bound,
                        &raw_args,
                        file.file_id,
                        expr.span,
                    )? {
                        return Ok(result);
                    }
                    let mut all = bound;
                    all.extend_from_slice(&raw_args);
                    return resolve_decl_as_type_with_raw_args_in_scope(
                        exec,
                        pt,
                        decl,
                        &all,
                        true,
                        scope.self_ty,
                        Some(scope),
                        file.file_id,
                        expr.span,
                    );
                }
            }
            if let Some(decl) = resolved {
                // Applying only the clause group to a comptime function that
                // takes ordinary inputs creates a function value. Preserve the
                // environment for substitution when projecting an assoc item.
                if matches!(expr.kind, OwnedExprKind::NFApplication(..))
                    && let Some(meta) = pt.fcu.decls.meta(decl).copied()
                    && meta.kind == DeclKind::Function
                    && meta.flags.contains(DeclFlags::IS_COMPTIME)
                    && let data = *pt.ensure_decl_sig(decl, exec)?
                    && !data.param_domains.is_empty()
                {
                    let params = fcu_tyres::decode_param_decls(pool, data.type_params);
                    let bound = bind_type_inputs(
                        pt,
                        &params,
                        &raw_args,
                        file.file_id,
                        expr.span,
                        pool.sym_str(meta.name),
                        meta.kind,
                    )?;
                    for (i, param) in params.iter().enumerate() {
                        let domain =
                            semantic_pool::subst_term(pool, tid, param.domain, 0, &bound[..i]);
                        validate_term_matches_domain(
                            pt,
                            file.file_id,
                            expr.span,
                            pt.active_unit,
                            bound[i],
                            domain,
                        )?;
                    }
                    return Ok(pool.intern_term(tid, &TermKey::ValFunction { decl, args: &bound }));
                }
                if matches!(expr.kind, OwnedExprKind::Application(..)) && !scope.defer_default_calls
                {
                    let (clauses, ordinary) = raw_args.split_at(clause_count);
                    check_symbolic_call_domains(exec, pt, scope, decl, ordinary, file.file_id)?;
                    if let Some(value) = eval_applied_comptime_fn(
                        exec,
                        pt,
                        decl,
                        clauses,
                        ordinary,
                        file.file_id,
                        expr.span,
                    )? {
                        return Ok(value);
                    }
                }
                return resolve_decl_as_type_with_raw_args_in_scope(
                    exec,
                    pt,
                    decl,
                    &raw_args,
                    true,
                    scope.self_ty,
                    Some(scope),
                    file.file_id,
                    expr.span,
                );
            }
            // Associated `comptime fn` method calls on a type in type/clause position
            // (e.g. `Tuple<f32, f32, u64>.arity()` or `Tup.arity()` inside `requires`).
            if let OwnedExprKind::Projection(base_expr, method_name) =
                &file.expr(effective_head).kind
            {
                let base_ty = eval_type_expr(exec, pt, file, *base_expr, scope)?;
                let method_sym = pt.fcu.pool.intern_sym(pt.tid, method_name);
                let base_concrete = base_ty != TermId::ANY_TYPE
                    && !term_contains_any_marker(&pt.fcu.pool, base_ty, 0)
                    && !term_contains_symbolic(&pt.fcu.pool, base_ty, 0);
                let args_concrete = pos_args.iter().all(|&a| {
                    a != TermId::ANY_TYPE
                        && !term_contains_any_marker(&pt.fcu.pool, a, 0)
                        && !term_contains_symbolic(&pt.fcu.pool, a, 0)
                });
                let receiver_name = match &file.expr(*base_expr).kind {
                    OwnedExprKind::SelfValue => Some("self"),
                    OwnedExprKind::ResolvedClauseParam(name, _)
                    | OwnedExprKind::ResolvedFnParam(name, _)
                    | OwnedExprKind::ResolvedLocal(name, _)
                    | OwnedExprKind::UnresolvedIdent(name) => Some(name.as_str()),
                    _ => sig_expr_head_name(file, *base_expr),
                };
                if base_concrete && args_concrete {
                    // A clause input may be a value with an inherent
                    // comptime method. Resolve the impl on its declared
                    // domain and pass the value as its receiver.
                    if let Some((_, _, _, domain, _)) =
                        scope.params.iter().rev().find(|(name, _, term, _, _)| {
                            Some(name.as_str()) == receiver_name && *term == base_ty
                        })
                        && *domain != TermId::TYPE
                        && *domain != TermId::ANY_TYPE
                    {
                        let mut values = SmallVec::<[TermId; 4]>::new();
                        values.push(base_ty);
                        values.extend_from_slice(&pos_args);
                        if let Some(value) = eval_inherent_comptime_method_call(
                            exec, pt, *domain, method_sym, &values,
                        ) {
                            return Ok(value);
                        }
                    }
                    if let Some(val_domain) = infer_comptime_val_domain(&pt.fcu.pool, base_ty) {
                        let mut values = SmallVec::<[TermId; 4]>::new();
                        values.push(base_ty);
                        values.extend_from_slice(&pos_args);
                        if let Some(value) = eval_inherent_comptime_method_call(
                            exec, pt, val_domain, method_sym, &values,
                        ) {
                            return Ok(value);
                        }
                    }
                    if let Some(val) =
                        eval_inherent_comptime_method_call(exec, pt, base_ty, method_sym, &pos_args)
                    {
                        return Ok(val);
                    }
                }
                if base_ty == TermId::ANY_TYPE {
                    return Ok(TermId::ANY_TYPE);
                }
                // Residual inherent `comptime fn` method call on a `Bound`/`Rigid` comptime
                // value parameter (e.g. `comptime self` inside `impl FieldOf<S>` calling
                // `self.Type()`, or `comptime f: FieldOf<S>` calling `f.Type()`). Resolve on
                // its declared value `domain` BEFORE falling through to `TermKey::FieldType`.
                if let Some((_, _, _, domain, _)) =
                    scope.params.iter().rev().find(|(name, _, term, _, _)| {
                        Some(name.as_str()) == receiver_name && *term == base_ty
                    })
                    && *domain != TermId::TYPE
                    && *domain != TermId::ANY_TYPE
                {
                    let mut dom_head_key =
                        pt.fcu
                            .canonicalize_type_head(fcu_tyres::type_head_key_of_term(
                                &pt.fcu.pool,
                                *domain,
                            ));
                    if dom_head_key.kind == fcu::TypeHeadKind::Any {
                        if let Some(&(_, known_head)) = scope
                            .known_type_heads
                            .iter()
                            .rev()
                            .find(|(t, _)| *t == *domain)
                        {
                            dom_head_key = known_head;
                        }
                    }
                    if dom_head_key.kind != fcu::TypeHeadKind::Any {
                        let cands =
                            lookup_inherent_for_head(pt.fcu, pt.tid, dom_head_key, method_sym);
                        if let Some(m_decl) = cands.into_iter().find(|&d| {
                            pt.fcu.decls.meta(d).is_some_and(|m| {
                                matches!(m.kind, DeclKind::Function | DeclKind::Method)
                                    && m.flags.contains(DeclFlags::IS_COMPTIME)
                            })
                        }) {
                            let fn_ret_ty = pt
                                .ensure_decl_sig(m_decl, exec)
                                .ok()
                                .map(|s| extract_fn_ret_ty(&pt.fcu.pool, s.sig))
                                .unwrap_or(TermId::TYPE);
                            let mut call_args = SmallVec::<[TermId; 4]>::new();
                            call_args.push(base_ty);
                            call_args.extend_from_slice(&pos_args);
                            return Ok(pt.fcu.pool.intern_term(
                                pt.tid,
                                &TermKey::ComptimeCall {
                                    decl: m_decl,
                                    ty: fn_ret_ty,
                                    type_args: &[*domain],
                                    args: &call_args,
                                },
                            ));
                        }
                    }
                }
                if let TermData::Nominal {
                    decl: parent_decl, ..
                } = pt.fcu.pool.view(base_ty)
                    && pt
                        .fcu
                        .decls
                        .meta(parent_decl)
                        .is_some_and(|m| matches!(m.kind, DeclKind::Enum | DeclKind::SyntheticEnum))
                    && let Ok(nhdr) = pt.ensure_nominal_header(parent_decl, exec).copied()
                {
                    let variants =
                        comptime_vm::decode_nominal_variants(&pt.fcu.pool, nhdr.variants);
                    if let Some((vidx, _)) = variants
                        .iter()
                        .enumerate()
                        .find(|(_, v)| v.name == method_sym && v.fields.len() == pos_args.len())
                    {
                        return Ok(pt.fcu.pool.intern_term(
                            pt.tid,
                            &TermKey::ValNominal {
                                ty: base_ty,
                                variant: Some(vidx as u32),
                                fields: &pos_args,
                            },
                        ));
                    }
                }
                if pos_args.is_empty() {
                    let sym_term = pt
                        .fcu
                        .pool
                        .intern_term(pt.tid, &TermKey::ValSymbol(method_sym));
                    return Ok(pt.fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::FieldType {
                            subject: base_ty,
                            field: sym_term,
                        },
                    ));
                }
                // Residual parameterized inherent `comptime fn` call (e.g. `Tup.ElementType(index)`).
                let mut head_key = pt
                    .fcu
                    .canonicalize_type_head(fcu_tyres::type_head_key_of_term(
                        &pt.fcu.pool,
                        base_ty,
                    ));
                if head_key.kind == fcu::TypeHeadKind::Any {
                    if let Some(&(_, known_head)) = scope
                        .known_type_heads
                        .iter()
                        .rev()
                        .find(|(t, _)| *t == base_ty)
                    {
                        head_key = known_head;
                    }
                }
                if head_key.kind != fcu::TypeHeadKind::Any {
                    let cands = lookup_inherent_for_head(pt.fcu, pt.tid, head_key, method_sym);
                    if let Some(m_decl) = cands.into_iter().find(|&d| {
                        pt.fcu.decls.meta(d).is_some_and(|m| {
                            matches!(m.kind, DeclKind::Function | DeclKind::Method)
                                && m.flags.contains(DeclFlags::IS_COMPTIME)
                        })
                    }) {
                        let fn_ret_ty = pt
                            .ensure_decl_sig(m_decl, exec)
                            .ok()
                            .map(|s| extract_fn_ret_ty(&pt.fcu.pool, s.sig))
                            .unwrap_or(TermId::TYPE);
                        return Ok(pt.fcu.pool.intern_term(
                            pt.tid,
                            &TermKey::ComptimeCall {
                                decl: m_decl,
                                ty: fn_ret_ty,
                                type_args: &[base_ty],
                                args: &pos_args,
                            },
                        ));
                    }
                }
            }
            let head_term = eval_type_expr(exec, pt, file, effective_head, scope)?;
            Ok(head_term)
        }
        OwnedExprKind::Lit(lit) => eval_type_level_lit(pt, file.file_id, expr.span, lit),
        OwnedExprKind::Range {
            start,
            end,
            inclusive,
        } => {
            let mut fields: SmallVec<[TermId; 3]> = SmallVec::new();
            if let Some(s_id) = start {
                fields.push(eval_type_expr(exec, pt, file, *s_id, scope)?);
            }
            if let Some(e_id) = end {
                fields.push(eval_type_expr(exec, pt, file, *e_id, scope)?);
            }
            if *inclusive && start.is_some() && end.is_some() {
                fields.push(pool.intern_term(tid, &TermKey::ValBool(false)));
            }
            let range_decl =
                lookup_builtin_range_decl(pt.fcu, tid, start.is_some(), end.is_some(), *inclusive);
            if let Some(decl) = range_decl {
                let range_ty = if fields.is_empty() {
                    pool.intern_term(tid, &TermKey::Nominal { decl, args: &[] })
                } else {
                    pool.intern_term(
                        tid,
                        &TermKey::Nominal {
                            decl,
                            args: &[TermId::INTEGER],
                        },
                    )
                };
                Ok(pool.intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty: range_ty,
                        variant: None,
                        fields: &fields,
                    },
                ))
            } else {
                Ok(pool.intern_term(tid, &TermKey::ValTuple(&fields)))
            }
        }
        OwnedExprKind::LiteralConversion { literal, suffix } => {
            if let Some(prim) = crate::ingest::builtin_name_to_primitive(suffix)
                && matches!(
                    prim,
                    Primitive::F16 | Primitive::Bf16 | Primitive::F32 | Primitive::F64
                )
            {
                match &file.expr(*literal).kind {
                    OwnedExprKind::Lit(OwnedLit::Float(s))
                    | OwnedExprKind::Lit(OwnedLit::Integer(s)) => {
                        let target_ty = pool.intern_term(tid, &TermKey::Primitive(prim));
                        if let Some(t) =
                            crate::exprs::intern_float_term_for_ty(pool, tid, s, false, target_ty)
                        {
                            return Ok(t);
                        }
                    }
                    _ => {}
                }
            }
            eval_type_expr(exec, pt, file, *literal, scope)
        }
        OwnedExprKind::TakeBitVec(inner) => {
            let eff = match &file.expr(*inner).kind {
                OwnedExprKind::LiteralConversion { literal, .. } => *literal,
                _ => *inner,
            };
            if let OwnedExprKind::Lit(OwnedLit::Integer(s)) = &file.expr(eff).kind
                && let Some(val) = crate::patterns::parse_int_pattern_literal(s)
                && val >= 0
            {
                let lit_width = crate::nominals::bitvec_literal_bit_width(s).unwrap_or_else(|| {
                    let u = val as u128;
                    if u == 0 { 1 } else { 128 - u.leading_zeros() }
                });
                let u = val as u128;
                let nwords = ((lit_width as usize) + 31) / 32;
                let mut words = SmallVec::<[u32; 4]>::new();
                for wi in 0..nwords.max(1) {
                    words.push(if wi < 4 {
                        ((u >> (wi * 32)) & 0xFFFF_FFFF) as u32
                    } else {
                        0
                    });
                }
                return Ok(pool.intern_term(
                    tid,
                    &TermKey::ValBitVec {
                        width: lit_width,
                        words: &words,
                    },
                ));
            }
            eval_type_expr(exec, pt, file, eff, scope)
        }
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
            // Unwrap trait-view syntax `I.as(Trait).Item` or `Tup.as(TupleCol<ARITY, IDX>).Elem`:
            // - When `Trait` carries explicit trait arguments (`TupleCol<ARITY, IDX>`), preserve them
            //   in `TermKey::AssociatedType { interface, member, subject, args }` so parameterized
            //   impl selection (`TupleCol<3, 0>` vs `TupleCol<3, 2>`) resolves unambiguously!
            // - Otherwise emit `TermKey::FieldType { subject: I, field: "Item" }`.
            let (effective_base, trait_view_expr) = match &file.expr(*base).kind {
                OwnedExprKind::Cast(subj, tr_e) | OwnedExprKind::DynCast(subj, tr_e) => {
                    (*subj, Some(*tr_e))
                }
                OwnedExprKind::Application(as_head, as_args) => match &file.expr(*as_head).kind {
                    OwnedExprKind::Projection(subj, m) if m == "as" => {
                        let tr_e = as_args.first().and_then(|a| match a {
                            OwnedArg::Positional(e)
                            | OwnedArg::Named(_, e)
                            | OwnedArg::Property(_, e)
                            | OwnedArg::Implicit(e)
                            | OwnedArg::Expand(e)
                            | OwnedArg::PostLambda(e) => Some(*e),
                        });
                        (*subj, tr_e)
                    }
                    _ => (*base, None),
                },
                _ => (*base, None),
            };
            let base_ty = eval_type_expr(exec, pt, file, effective_base, scope)?;
            let sym = pool.intern_sym(tid, field_name);
            if let Some(tr_e) = trait_view_expr {
                let mut tr_scope = scope.clone();
                tr_scope.self_ty = Some(base_ty);
                let (tr_decl, tr_args): (Option<DeclId>, SmallVec<[TermId; 4]>) =
                    if let Some((interface, args)) =
                        eval_trait_application(exec, pt, file, tr_e, &tr_scope)?
                    {
                        (Some(interface), args.into_iter().collect())
                    } else {
                        let tr_term = eval_type_expr(exec, pt, file, tr_e, &tr_scope)?;
                        match pool.view(tr_term) {
                            TermData::TraitObject { interface, args } => {
                                (Some(interface), args.into_iter().collect())
                            }
                            TermData::Nominal { decl, args } => {
                                (Some(decl), args.into_iter().collect())
                            }
                            TermData::NormalForm { head, args, .. } => {
                                (Some(head), args.into_iter().collect())
                            }
                            _ => (None, SmallVec::new()),
                        }
                    };
                if let Some(interface) = tr_decl
                    && pt
                        .fcu
                        .decls
                        .meta(interface)
                        .is_some_and(|m| m.kind == DeclKind::Trait)
                {
                    let member = pt.ensure_trait_header(interface, exec).ok().and_then(|th| {
                        fcu_tyres::decode_decl_slice(pool, th.members)
                            .into_iter()
                            .find(|&m| {
                                pt.fcu.decls.meta(m).is_some_and(|meta| {
                                    meta.name == sym
                                        && matches!(
                                            meta.kind,
                                            DeclKind::AssocType | DeclKind::AssocConst
                                        )
                                })
                            })
                    });
                    if let Some(member) = member {
                        return Ok(pool.intern_term(
                            tid,
                            &TermKey::AssociatedType {
                                interface,
                                member,
                                subject: base_ty,
                                args: &tr_args,
                            },
                        ));
                    }
                }
            }
            // Canonicalize `Self.Assoc` inside a `trait` declaration (`base_ty == Rigid(Trait)`)
            // directly to `TermKey::AssociatedType` (avoiding `ensure_trait_header` cycles while
            // ensuring trait method return types like `fn make(*self) -> Self.Out` retain their
            // exact `AssociatedType` identity instead of degrading to wildcard `FieldType` — Issue 0138).
            if trait_view_expr.is_none()
                && let TermData::Rigid {
                    decl: interface, ..
                } = pool.view(base_ty)
                && pt
                    .fcu
                    .decls
                    .meta(interface)
                    .is_some_and(|m| m.kind == DeclKind::Trait)
            {
                let member = pt.fcu.decls.named_children(interface, sym).find(|&m| {
                    pt.fcu.decls.meta(m).is_some_and(|meta| {
                        meta.parent.get() == Some(interface)
                            && meta.name == sym
                            && matches!(meta.kind, DeclKind::AssocType | DeclKind::AssocConst)
                    })
                });
                if let Some(member) = member {
                    return Ok(pool.intern_term(
                        tid,
                        &TermKey::AssociatedType {
                            interface,
                            member,
                            subject: base_ty,
                            args: &[],
                        },
                    ));
                }
            }
            if trait_view_expr.is_none()
                && let TermData::Nominal {
                    decl: parent_decl,
                    args: parent_args,
                } = pool.view(base_ty)
            {
                let pargs: SmallVec<[TermId; 8]> = parent_args.into_iter().collect();
                let nested_child = pt.fcu.decls.named_children(parent_decl, sym).find(|&cd| {
                    pt.fcu.decls.meta(cd).is_some_and(|m| {
                        m.parent.get() == Some(parent_decl)
                            && m.name == sym
                            && (matches!(
                                m.kind,
                                DeclKind::Struct
                                    | DeclKind::Enum
                                    | DeclKind::Newtype
                                    | DeclKind::TypeAlias
                            ) || (pargs.is_empty()
                                && m.kind == DeclKind::Const
                                && (m.flags.contains(DeclFlags::IS_PUBLIC)
                                    || m.module == file.module)))
                    })
                });
                if let Some(child_decl) = nested_child {
                    return resolve_decl_as_type_in_scope(
                        exec,
                        pt,
                        child_decl,
                        &pargs,
                        scope.self_ty,
                    );
                }
                // Unit enum variant constant in type/clause position (e.g. `Frame<seed, Phase.early>`,
                // issues/0373): construct `TermKey::ValNominal` instead of falling through to `FieldType`.
                if pt
                    .fcu
                    .decls
                    .meta(parent_decl)
                    .is_some_and(|m| matches!(m.kind, DeclKind::Enum | DeclKind::SyntheticEnum))
                    && let Ok(nhdr) = pt.ensure_nominal_header(parent_decl, exec).copied()
                {
                    let variants = comptime_vm::decode_nominal_variants(pool, nhdr.variants);
                    if let Some((vidx, _)) = variants
                        .iter()
                        .enumerate()
                        .find(|(_, v)| v.name == sym && v.fields.is_empty())
                    {
                        return Ok(pool.intern_term(
                            tid,
                            &TermKey::ValNominal {
                                ty: base_ty,
                                variant: Some(vidx as u32),
                                fields: &[],
                            },
                        ));
                    }
                }
            }
            // Inherent associated `const` on concrete types (e.g. `u32.MAX`, `i32.MIN`,
            // `MyType.SENTINEL`): evaluate directly in type/pattern-enum constant contexts.
            if base_ty != TermId::ANY_TYPE {
                let head_key = pt
                    .fcu
                    .canonicalize_type_head(fcu_tyres::type_head_key_of_term(pool, base_ty));
                if head_key.kind != fcu::TypeHeadKind::Any {
                    let cands = lookup_inherent_for_head(pt.fcu, tid, head_key, sym);
                    for c_decl in cands {
                        let Some(m) = pt.fcu.decls.meta(c_decl).copied() else {
                            continue;
                        };
                        if m.kind != DeclKind::Const
                            || (!m.flags.contains(DeclFlags::IS_PUBLIC) && m.module != file.module)
                        {
                            continue;
                        }
                        if let Some(impl_decl) = m.parent.get()
                            && let Ok(ihdr) = pt.ensure_impl_header(impl_decl, exec).copied()
                            && ihdr.subject != base_ty
                        {
                            continue;
                        }
                        if let Ok(cv) = pt.ensure_const_val(c_decl, exec)
                            && cv.val != TermId::ANY_TYPE
                        {
                            if let TermData::ValFunction { args: fn_args, .. } = pool.view(cv.val)
                                && let Some(&first_arg) = fn_args.first()
                                && let TermData::ValSymbol(bsym) = pool.view(first_arg)
                                && pool.sym_str(bsym) == "build_mode"
                            {
                                let inst = pt.fcu.build_instances.get(file.pkg);
                                pt.fcu.build_observations.record(
                                    file.pkg,
                                    Some(pt.active_unit),
                                    fcu::BuildObservation {
                                        owner_pkg_semantic_id: inst.pkg_semantic_id,
                                        kind: fcu::BuildObservationKind::Mode {
                                            observed_mode: inst.mode.clone(),
                                        },
                                    },
                                );
                                let msym = pool.intern_sym(tid, &inst.mode);
                                return Ok(pool.intern_term(tid, &TermKey::ValSymbol(msym)));
                            }
                            return Ok(cv.val);
                        }
                    }
                }
            }
            if base_ty == TermId::ANY_TYPE {
                return Ok(TermId::ANY_TYPE);
            }
            let sym_term = pool.intern_term(tid, &TermKey::ValSymbol(sym));
            Ok(pool.intern_term(
                tid,
                &TermKey::FieldType {
                    subject: base_ty,
                    field: sym_term,
                },
            ))
        }
        OwnedExprKind::Unary(op, inner) => {
            let v = eval_type_expr(exec, pt, file, *inner, scope)?;
            match (op, pool.view(v)) {
                (crate::hir_repr::OwnedUnOp::Neg, TermData::ValInt(bi)) => Ok(pool.intern_term(
                    tid,
                    &TermKey::ValIntBig {
                        negative: !bi.negative,
                        limbs: &bi.limbs,
                    },
                )),
                (crate::hir_repr::OwnedUnOp::Not, TermData::ValBool(b)) => Ok(if !b {
                    TermId::VAL_TRUE
                } else {
                    TermId::VAL_FALSE
                }),
                _ => Ok(TermId::ANY_TYPE),
            }
        }
        OwnedExprKind::Binary(op, lhs, rhs) => {
            let lv = eval_type_expr(exec, pt, file, *lhs, scope)?;
            let rv = eval_type_expr(exec, pt, file, *rhs, scope)?;
            use crate::hir_repr::OwnedBinOp as B;
            // Nested type equalities in disjunctions are not independent
            // clause items. Fold only closed identities, preserving open
            // terms (including runtime holes) for constraint solving.
            if matches!(op, B::Eq | B::Ne)
                && pool.sort(lv) == Sort::Type
                && pool.sort(rv) == Sort::Type
                && crate::exprs::is_closed_concrete_term_rec(pool, lv, 0, false)
                && crate::exprs::is_closed_concrete_term_rec(pool, rv, 0, false)
            {
                return Ok(if (lv == rv) == matches!(op, B::Eq) {
                    TermId::VAL_TRUE
                } else {
                    TermId::VAL_FALSE
                });
            }
            match (pool.view(lv), pool.view(rv)) {
                (TermData::ValInt(lbi), TermData::ValInt(rbi)) => {
                    let to_i128 = |b: &semantic_pool::BigIntData| -> Option<i128> {
                        let mut end = b.limbs.len();
                        while end > 0 && b.limbs[end - 1] == 0 {
                            end -= 1;
                        }
                        if end == 0 {
                            return Some(0);
                        }
                        if end > 4 {
                            return None;
                        }
                        let mut mag = 0u128;
                        for (idx, &limb) in b.limbs[..end].iter().enumerate() {
                            mag |= (limb as u128) << (idx * 32);
                        }
                        if !b.negative {
                            i128::try_from(mag).ok()
                        } else if mag == (i128::MIN as u128) {
                            Some(i128::MIN)
                        } else {
                            i128::try_from(mag).ok().map(|v| -v)
                        }
                    };
                    if let (Some(a), Some(b)) = (to_i128(&lbi), to_i128(&rbi)) {
                        let int_res = match op {
                            B::Add(p) if p.is_empty() => Some(a.wrapping_add(b)),
                            B::Sub(p) if p.is_empty() => Some(a.wrapping_sub(b)),
                            B::Mul(p) if p.is_empty() => Some(a.wrapping_mul(b)),
                            B::Div(p) if p.is_empty() && b != 0 => Some(a / b),
                            B::Rem(p) if p.is_empty() && b != 0 => Some(a % b),
                            _ => None,
                        };
                        if let Some(res) = int_res {
                            if let Ok(i32_v) = i32::try_from(res) {
                                return Ok(pool.intern_term(tid, &TermKey::ValIntI32(i32_v)));
                            }
                            let big = semantic_pool::BigIntData::from_i128(res);
                            return Ok(pool.intern_term(
                                tid,
                                &TermKey::ValIntBig {
                                    negative: big.negative,
                                    limbs: &big.limbs,
                                },
                            ));
                        }
                        let bool_res = match op {
                            B::Eq => Some(a == b),
                            B::Ne => Some(a != b),
                            B::Lt(p) if p.is_empty() => Some(a < b),
                            B::Le => Some(a <= b),
                            B::Gt(p) if p.is_empty() => Some(a > b),
                            B::Ge => Some(a >= b),
                            _ => None,
                        };
                        if let Some(res) = bool_res {
                            return Ok(if res {
                                TermId::VAL_TRUE
                            } else {
                                TermId::VAL_FALSE
                            });
                        }
                    }
                    Ok(TermId::ANY_TYPE)
                }
                (TermData::ValBool(a), TermData::ValBool(b)) => {
                    let res = match op {
                        B::And => Some(a && b),
                        B::Or => Some(a || b),
                        B::Implies => Some(!a || b),
                        B::Eq => Some(a == b),
                        B::Ne => Some(a != b),
                        _ => None,
                    };
                    Ok(match res {
                        Some(true) => TermId::VAL_TRUE,
                        Some(false) => TermId::VAL_FALSE,
                        None => TermId::ANY_TYPE,
                    })
                }
                _ if matches!(op, B::Add(p) if p.as_str() == "+") => {
                    // Comptime list concatenation `lhs ++ rhs` in type/signature position
                    // (e.g. `Tuple<.Es = Es ++ [E]>`, `Tuple<.Es = Es ++ OtherEs>`).
                    let domain_of = |t: TermId| -> Option<TermId> {
                        if let TermData::ValListConcat { ty, .. } = pool.view(t) {
                            if ty != TermId::ANY_TYPE {
                                return Some(ty);
                            }
                        }
                        scope
                            .params
                            .iter()
                            .rev()
                            .find(|p| p.2 == t)
                            .map(|p| p.3)
                            .filter(|&d| extract_list_elem_domain(pt, d).is_some())
                    };
                    let l_is_list = matches!(pool.view(lv), TermData::ValListConcat { .. })
                        || domain_of(lv).is_some();
                    let r_is_list = matches!(pool.view(rv), TermData::ValListConcat { .. })
                        || domain_of(rv).is_some();
                    if l_is_list || r_is_list {
                        let list_ty = domain_of(lv)
                            .or_else(|| domain_of(rv))
                            .or_else(|| {
                                pt.fcu.protocols.list_nf_decl.map(|ld| {
                                    pool.intern_term(
                                        tid,
                                        &TermKey::NormalForm {
                                            head: ld,
                                            sort: Sort::Type,
                                            args: &[TermId::TYPE],
                                        },
                                    )
                                })
                            })
                            .unwrap_or(TermId::ANY_TYPE);
                        let mut parts: SmallVec<[TermId; 8]> = SmallVec::new();
                        match pool.view(lv) {
                            TermData::ValListConcat { parts: lp, .. } => {
                                parts.extend(lp.into_iter());
                            }
                            _ => parts.push(lv),
                        }
                        match pool.view(rv) {
                            TermData::ValListConcat { parts: rp, .. } => {
                                parts.extend(rp.into_iter());
                            }
                            _ => parts.push(rv),
                        }
                        Ok(pool.intern_term(
                            tid,
                            &TermKey::ValListConcat {
                                ty: list_ty,
                                parts: &parts,
                            },
                        ))
                    } else {
                        Ok(TermId::ANY_TYPE)
                    }
                }
                _ => Ok(TermId::ANY_TYPE),
            }
        }
        OwnedExprKind::Object(entries) => {
            let mut rec: SmallVec<[(fcu::SymId, TermId, TermId); 8]> =
                SmallVec::with_capacity(entries.len());
            for ent in entries {
                let (ksym, ve) = match ent {
                    crate::hir_repr::OwnedObjectEntry::Property(k, ve, span) => {
                        comptime_vm::reflection::check_object_write(k).map_err(|err| {
                            sig_error(
                                pt.fcu,
                                pt.active_unit,
                                file.file_id,
                                *span,
                                crate::type_display::format_vm_error(pt.fcu, &err),
                            )
                        })?;
                        (pt.fcu.pool.intern_sym(pt.tid, k), *ve)
                    }
                    crate::hir_repr::OwnedObjectEntry::Value(ve) => (fcu::SymId::EMPTY, *ve),
                };
                let v = eval_type_expr(exec, pt, file, ve, scope)?;
                let ety = if let OwnedExprKind::LiteralConversion { suffix, .. } =
                    &file.expr(ve).kind
                    && let Some(prim) = crate::ingest::builtin_name_to_primitive(suffix)
                {
                    pt.fcu.pool.intern_term(pt.tid, &TermKey::Primitive(prim))
                } else {
                    infer_comptime_val_domain(&pt.fcu.pool, v).unwrap_or(TermId::ANY_TYPE)
                };
                rec.push((ksym, ety, v));
            }
            Ok(pt
                .fcu
                .pool
                .intern_term(pt.tid, &TermKey::ValTypedRecord(&rec)))
        }
        OwnedExprKind::Cast(base_e, target_e) => {
            let base_v = eval_type_expr(exec, pt, file, *base_e, scope)?;
            let target_t = eval_type_expr(exec, pt, file, *target_e, scope)?;
            if base_v != TermId::ANY_TYPE
                && target_t != TermId::ANY_TYPE
                && !term_contains_symbolic(&pt.fcu.pool, base_v, 0)
                && !term_contains_any_marker(&pt.fcu.pool, base_v, 0)
                && matches!(pt.fcu.pool.view(target_t), TermData::Primitive(_))
            {
                let target = semantic_pool::TargetData::for_arch_os(
                    &pt.fcu.target_arch,
                    &pt.fcu.target_os,
                    pt.fcu.target_pointer_bits,
                )
                .unwrap_or_else(|_| semantic_pool::TargetData::x86_64());
                let mut budget = comptime_vm::VmBudget::default();
                let mut target_sensitive = false;
                if let Ok(converted) = comptime_vm::ops_kernel::eval_unary_conv(
                    &pt.fcu.pool,
                    pt.tid,
                    target,
                    &mut budget,
                    &mut target_sensitive,
                    body_ir::UnaryConvOp::PrimitiveConvert,
                    base_v,
                    target_t,
                ) {
                    return Ok(converted);
                }
            }
            Ok(TermId::ANY_TYPE)
        }
        OwnedExprKind::TakeAttribute(target) => {
            if let Some(td) = resolve_expr_to_decl(pt, file, *target) {
                pt.ensure_decl_attrs(td, exec)?;
                if let Some(&(local, _, _)) = pt.fcu.decls.attributes.get(td.0) {
                    return Ok(local);
                }
                if let Some(obj) = exec.comptime_services.decl_attr_object(td) {
                    return Ok(obj);
                }
            }
            Ok(pt.fcu.pool.intern_term(pt.tid, &TermKey::ValRecord(&[])))
        }
        _ => Ok(TermId::ANY_TYPE),
    }
}

/// Returns `true` when `decl` is a registered concentrated `.BitVec'builtin` typealias
/// (strictly by `DeclId`, with zero string-name special casing per `AGENTS.md` §5).
#[inline]
pub(crate) fn is_builtin_bitvec_typealias(fcu: &fcu::Fcu, decl: DeclId) -> bool {
    fcu.decls.is_builtin_bitvec(decl)
}

/// Returns `true` when `decl` is a registered concentrated `.ArbitraryWidthInteger'builtin` typealias.
#[inline]
pub(crate) fn is_builtin_arb_int_typealias(fcu: &fcu::Fcu, decl: DeclId) -> bool {
    fcu.decls.is_builtin_arb_int(decl)
}

fn infer_comptime_val_domain(pool: &semantic_pool::SemanticPool, val: TermId) -> Option<TermId> {
    match pool.view(val) {
        TermData::ValListConcat { ty, .. } if ty != TermId::ANY_TYPE => Some(ty),
        TermData::ValNominal { ty, .. } if ty != TermId::ANY_TYPE => Some(ty),
        TermData::ValString(_) => Some(TermId::STR),
        TermData::ValBool(_) => Some(TermId::BOOL),
        TermData::ValChar(_) => Some(TermId::CHAR),
        TermData::ValSymbol(_) => Some(TermId::SYMBOL),
        TermData::ValInt(_) => Some(TermId::INTEGER),
        _ => None,
    }
}

/// Reject concrete comptime value terms (e.g. `3`, `true`, `"hi"`) when used in a type position.
pub(crate) fn validate_is_type_term(
    pt: &PerThread<'_>,
    file: fcu::FileId,
    span: SourceSpan,
    unit: AnalUnit,
    term: TermId,
) -> ElabResult<()> {
    let is_value_term = matches!(
        pt.fcu.pool.view(term),
        TermData::ValInt(_)
            | TermData::ValBool(_)
            | TermData::ValFloat16(_)
            | TermData::ValFloat32(_)
            | TermData::ValFloat64(_)
            | TermData::ValChar(_)
            | TermData::ValString(_)
            | TermData::ValSymbol(_)
            | TermData::ValTuple(_)
            | TermData::ValNominal { .. }
            | TermData::ValRecord(_)
            | TermData::ValListConcat { .. }
    );
    if is_value_term {
        let got = crate::type_display::format_term(pt.fcu, term);
        let diag = pt.fcu.diags.emit(
            unit,
            file,
            span,
            Severity::Error,
            Some(2202),
            format!("expected a type, found value `{got}`"),
        );
        return Err(ElabError::Failed(diag));
    }
    Ok(())
}

/// Validate a concrete comptime argument term against a declared parameter/clause domain type.
pub(crate) fn validate_term_matches_domain(
    pt: &PerThread<'_>,
    file: fcu::FileId,
    span: SourceSpan,
    unit: AnalUnit,
    arg: TermId,
    domain: TermId,
) -> ElabResult<()> {
    if arg == TermId::ANY_TYPE
        || domain == TermId::ANY_TYPE
        || matches!(
            pt.fcu.pool.view(domain),
            TermData::Bound { .. }
                | TermData::Rigid { .. }
                | TermData::Hole { .. }
                | TermData::ComptimeCall { .. }
                | TermData::AssociatedType { .. }
                | TermData::FieldType { .. }
        )
    {
        return Ok(());
    }
    match pt.fcu.pool.view(arg) {
        TermData::Hole { .. }
        | TermData::ComptimeCall { .. }
        | TermData::AssociatedType { .. }
        | TermData::FieldType { .. } => return Ok(()),
        TermData::Bound { sort, .. } | TermData::Rigid { sort, .. } => {
            if domain == TermId::TYPE || sort != Sort::Type {
                return Ok(());
            }
            let exp = crate::type_display::format_term(pt.fcu, domain);
            let got = crate::type_display::format_term(pt.fcu, arg);
            let diag = pt.fcu.diags.emit(
                unit,
                file,
                span,
                Severity::Error,
                Some(2202),
                format!("type mismatch in comptime argument: expected `{exp}`, found `{got}`"),
            );
            return Err(ElabError::Failed(diag));
        }
        _ => {}
    }
    if domain == TermId::TYPE {
        return validate_is_type_term(pt, file, span, unit, arg);
    }
    if let Some(elem_dom) = extract_list_elem_domain(pt, domain) {
        match pt.fcu.pool.view(arg) {
            TermData::ValListConcat { ty, .. } => {
                let ty_is_open_list = ty == TermId::ANY_TYPE
                    || term_contains_any_marker(&pt.fcu.pool, ty, 0)
                    || term_contains_symbolic(&pt.fcu.pool, ty, 0);
                if !ty_is_open_list && ty != domain {
                    let exp = crate::type_display::format_term(pt.fcu, domain);
                    let got = crate::type_display::format_term(pt.fcu, ty);
                    let diag = pt.fcu.diags.emit(
                        unit,
                        file,
                        span,
                        Severity::Error,
                        Some(2202),
                        format!(
                            "type mismatch in comptime argument: expected `{exp}`, found `{got}`"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
                let mut flat = SmallVec::<[TermId; 8]>::new();
                flatten_list_like_term(&pt.fcu.pool, arg, &mut flat, 0);
                for item in flat {
                    validate_term_matches_domain(pt, file, span, unit, item, elem_dom)?;
                }
                return Ok(());
            }
            TermData::ValNominal {
                ty,
                variant: None,
                fields,
            } => {
                let ty_is_open_list = ty == TermId::ANY_TYPE
                    || term_contains_any_marker(&pt.fcu.pool, ty, 0)
                    || term_contains_symbolic(&pt.fcu.pool, ty, 0);
                if !ty_is_open_list && ty != domain {
                    let exp = crate::type_display::format_term(pt.fcu, domain);
                    let got = crate::type_display::format_term(pt.fcu, ty);
                    let diag = pt.fcu.diags.emit(
                        unit,
                        file,
                        span,
                        Severity::Error,
                        Some(2202),
                        format!(
                            "type mismatch in comptime argument: expected `{exp}`, found `{got}`"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
                for item in fields {
                    validate_term_matches_domain(pt, file, span, unit, item, elem_dom)?;
                }
                return Ok(());
            }
            _ => {
                let exp = crate::type_display::format_term(pt.fcu, domain);
                let got = crate::type_display::format_term(pt.fcu, arg);
                let diag = pt.fcu.diags.emit(
                    unit,
                    file,
                    span,
                    Severity::Error,
                    Some(2202),
                    format!("type mismatch in comptime argument: expected `{exp}`, found `{got}`"),
                );
                return Err(ElabError::Failed(diag));
            }
        }
    }
    let mismatch = match pt.fcu.pool.view(domain) {
        TermData::Primitive(Primitive::Bool) => {
            !matches!(pt.fcu.pool.view(arg), TermData::ValBool(_))
        }
        TermData::Primitive(Primitive::Integer) => {
            !matches!(pt.fcu.pool.view(arg), TermData::ValInt(_))
        }
        TermData::Primitive(p)
            if p.fixed_integer_layout().is_some()
                || matches!(p, Primitive::Isize | Primitive::Usize) =>
        {
            let (signed, width) = p
                .fixed_integer_layout()
                .unwrap_or((p == Primitive::Isize, pt.fcu.target_pointer_bits));
            !matches!(pt.fcu.pool.view(arg), TermData::ValInt(n) if n.fits_integer(signed, width))
        }
        TermData::Primitive(Primitive::Str) => {
            !matches!(pt.fcu.pool.view(arg), TermData::ValString(_))
        }
        TermData::Primitive(Primitive::Char) => {
            !matches!(pt.fcu.pool.view(arg), TermData::ValChar(_))
        }
        TermData::Primitive(Primitive::Symbol) => {
            !matches!(pt.fcu.pool.view(arg), TermData::ValSymbol(_))
        }
        TermData::Primitive(
            Primitive::F16 | Primitive::Bf16 | Primitive::F32 | Primitive::F64 | Primitive::Float,
        ) => !matches!(
            pt.fcu.pool.view(arg),
            TermData::ValFloat16(_)
                | TermData::ValFloat32(_)
                | TermData::ValFloat64(_)
                | TermData::ValInt(_)
        ),
        _ => false,
    };
    if mismatch {
        let exp = crate::type_display::format_term(pt.fcu, domain);
        let got = crate::type_display::format_term(pt.fcu, arg);
        let diag = pt.fcu.diags.emit(
            unit,
            file,
            span,
            Severity::Error,
            Some(2202),
            format!("type mismatch in comptime argument: expected `{exp}`, found `{got}`"),
        );
        return Err(ElabError::Failed(diag));
    }
    Ok(())
}

/// Extract formal `ParamDecl` metadata from a `const` declaration whose type is a
/// `pure comptime fn<...> -> ...` (`NormalFormFunction`), so builtin `const` NF heads
/// (like `Tuple`, `List`, `Array`) share the exact same `DeclSigData::type_params`
/// representation as user `pure comptime fn Name<...> -> Type` declarations.
fn extract_nf_const_param_decls(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    ty_expr: OwnedExprId,
    scope: &TypeEvalScope,
) -> ElabResult<SmallVec<[ParamDecl; 4]>> {
    if ty_expr.is_none() {
        return Ok(SmallVec::new());
    }
    let nf_params = match &file.expr(ty_expr).kind {
        OwnedExprKind::TyFnArrow(lhs, _) => match &file.expr(*lhs).kind {
            OwnedExprKind::TyFn {
                is_nf: true,
                params,
                ..
            } => Some(params.as_slice()),
            _ => None,
        },
        OwnedExprKind::TyFn {
            is_nf: true,
            params,
            ..
        } => Some(params.as_slice()),
        _ => None,
    };
    let Some(params) = nf_params else {
        return Ok(SmallVec::new());
    };
    let mut fn_scope = scope.shifted_by(&pt.fcu.pool, pt.tid, 1);
    let mut out = SmallVec::<[ParamDecl; 4]>::with_capacity(params.len());
    for (i, p) in params.iter().enumerate() {
        let (dom, mut sort) = elaborate_ty_param(exec, pt, file, p, &fn_scope)?;
        if !p.is_quote()
            && !matches!(pt.fcu.pool.view(dom), TermData::Lift(_))
            && sort == Sort::Runtime
        {
            sort = if dom == TermId::TYPE {
                Sort::Type
            } else {
                Sort::ComptimeValue
            };
        }
        let (name_str, default_val) = match &p.kind {
            OwnedTyParamKind::PositionalDependencyCatched(n, _) => {
                (Some(n.as_str()), TermId::ANY_TYPE)
            }
            OwnedTyParamKind::Variadic(n, _) => (Some(n.as_str()), TermId::ANY_TYPE),
            OwnedTyParamKind::Optional(n, _, def_e) => {
                let dv = eval_type_expr(exec, pt, file, *def_e, &fn_scope)?;
                (Some(n.as_str()), dv)
            }
            _ => (None, TermId::ANY_TYPE),
        };
        let name = match name_str {
            Some(n) if !n.is_empty() => OptSymId::some(pt.fcu.pool.intern_sym(pt.tid, n)),
            _ => OptSymId::NONE,
        };
        out.push(ParamDecl {
            sort,
            domain: dom,
            default_val,
            name,
        });
        if let Some(n) = name_str {
            let bterm = pt.fcu.pool.intern_term(
                pt.tid,
                &TermKey::Bound {
                    depth: 0,
                    index: i as u32,
                    sort,
                },
            );
            fn_scope
                .params
                .push((n.to_string(), None, bterm, dom, sort));
        }
    }
    Ok(out)
}

/// Ordered argument to a type-level application preserving positional, named, and spread kinds
/// alongside per-argument source spans for diagnostics.
#[derive(Clone, Copy, Debug)]
pub(crate) enum RawTypeArg {
    Positional(TermId, SourceSpan),
    Named(semantic_pool::SymId, TermId, SourceSpan),
    Expand(TermId, SourceSpan),
}

/// Uniform formal parameter signature for any normal-form head (both user `DeclKind::NormalFormHead`
/// and builtin/user `DeclKind::Const` with a `NormalFormFunction` type).
#[derive(Clone, Debug)]
pub(crate) struct NfHeadSig {
    pub(crate) params: SmallVec<[ParamDecl; 4]>,
    pub(crate) collector_index: Option<usize>,
}

/// Extract the formal parameter list and optional variadic collector index of any normal-form head.
pub(crate) fn extract_nf_head_sig(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> Option<NfHeadSig> {
    let sig_unit = AnalUnit::decl_sig(decl);
    let sig_in_progress = pt.active_unit == sig_unit
        || pt.fcu.units.lookup(sig_unit).is_some_and(|idx| {
            matches!(
                pt.fcu.units.slot(idx).load_decoded(),
                fcu::DecodedState::InProgress { owner_tid, .. } if owner_tid == pt.tid
            )
        });
    if sig_in_progress {
        return None;
    }
    let sig_data = pt.ensure_decl_sig(decl, exec).ok()?;
    let pool = &pt.fcu.pool;
    let mut cur = sig_data.sig;
    let mut nf_inner: Option<TermId> = None;
    let mut collector_index: Option<usize> = None;
    for _ in 0..4 {
        match pool.view(cur) {
            TermData::PureFunction(i)
            | TermData::UnsafeFunction(i)
            | TermData::ComptimeFunction(i)
            | TermData::AbiFunction { inner: i, .. } => cur = i,
            TermData::NormalFormFunction {
                inner,
                collector_index: ci,
            } => {
                nf_inner = Some(inner);
                collector_index = ci.map(|c| c as usize);
                break;
            }
            _ => break,
        }
    }
    let is_nf_decl = pt
        .fcu
        .decls
        .meta(decl)
        .is_some_and(|m| m.kind == DeclKind::NormalFormHead);
    if nf_inner.is_none() && !is_nf_decl {
        return None;
    }
    let mut params = fcu_tyres::decode_param_decls(pool, sig_data.type_params);
    if params.is_empty()
        && let Some(inner) = nf_inner
        && let TermData::Function {
            params: fn_params, ..
        } = pool.view(inner)
    {
        for p in fn_params {
            params.push(ParamDecl {
                sort: p.sort,
                domain: p.ty,
                default_val: TermId::ANY_TYPE,
                name: OptSymId::NONE,
            });
        }
    }
    Some(NfHeadSig {
        params,
        collector_index,
    })
}

/// Extract the element domain `E` when `domain` is a comptime `List<E>` type (`NormalFormRole::List`).
pub(crate) fn extract_list_elem_domain(pt: &PerThread<'_>, domain: TermId) -> Option<TermId> {
    let pool = &pt.fcu.pool;
    match pool.view(domain) {
        TermData::NormalForm { head, args, .. } => {
            let is_list = pt.fcu.decls.meta(head).is_some_and(|m| {
                pool.sym_str(m.name) == "List"
                    && pt
                        .fcu
                        .protocols
                        .builtin_implementation_packages
                        .contains(&m.pkg)
            });
            if is_list && args.len() == 1 {
                args.into_iter().next()
            } else {
                None
            }
        }
        TermData::Nominal { decl, args } => {
            let is_list = pt.fcu.decls.meta(decl).is_some_and(|m| {
                pool.sym_str(m.name) == "List"
                    && pt
                        .fcu
                        .protocols
                        .builtin_implementation_packages
                        .contains(&m.pkg)
            });
            if is_list && args.len() == 1 {
                args.into_iter().next()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Bind, validate, and canonicalize type-level arguments to any normal-form head according to its
/// declared signature (`params` + optional `collector_index`). Produces one canonical slot per
/// formal parameter, with variadic collector values normalized to flat `ValListConcat { ty, parts }`.
pub(crate) fn bind_and_canonicalize_nf_args(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    raw_args: &[RawTypeArg],
    file: fcu::FileId,
    app_span: SourceSpan,
) -> ElabResult<TermId> {
    let pool = &pt.fcu.pool;
    let tid = pt.tid;
    let head_name = pt
        .fcu
        .decls
        .meta(decl)
        .map(|m| pool.sym_str(m.name).to_string())
        .unwrap_or_else(|| format!("decl#{}", decl.0));
    let Some(nf_sig) = extract_nf_head_sig(exec, pt, decl) else {
        let flat: SmallVec<[TermId; 8]> = raw_args
            .iter()
            .map(|a| match *a {
                RawTypeArg::Positional(t, _)
                | RawTypeArg::Named(_, t, _)
                | RawTypeArg::Expand(t, _) => t,
            })
            .collect();
        return Ok(pool.intern_term(
            tid,
            &TermKey::NormalForm {
                head: decl,
                sort: Sort::Type,
                args: &flat,
            },
        ));
    };

    let tparams = &nf_sig.params;
    let collector_idx = nf_sig.collector_index;
    let mut slots: SmallVec<[Option<(TermId, SourceSpan)>; 8]> =
        smallvec::smallvec![None; tparams.len()];
    let mut collector_direct: Option<(TermId, SourceSpan)> = None;
    let mut collector_items: SmallVec<[(TermId, SourceSpan); 8]> = SmallVec::new();
    let mut collector_collecting = false;
    let mut pos_cursor = 0usize;

    let next_fixed_slot = |cursor: &mut usize,
                           slots: &[Option<(TermId, SourceSpan)>],
                           tparams: &[ParamDecl],
                           collector_idx: Option<usize>|
     -> Option<usize> {
        while *cursor < tparams.len() {
            let i = *cursor;
            *cursor += 1;
            if Some(i) == collector_idx {
                continue;
            }
            if tparams[i].default_val != TermId::ANY_TYPE {
                continue;
            }
            if slots[i].is_none() {
                return Some(i);
            }
        }
        None
    };

    for &arg in raw_args {
        match arg {
            RawTypeArg::Named(sym, val, arg_span) => {
                let arg_name = pool.sym_str(sym).to_string();
                let Some(idx) = tparams.iter().position(|pd| pd.name == OptSymId::some(sym)) else {
                    let diag = pt.fcu.diags.emit(
                        pt.active_unit,
                        file,
                        arg_span,
                        Severity::Error,
                        Some(2266),
                        format!(
                            "unknown named parameter `.{arg_name}` in normal-form application `{head_name}`"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                };
                if Some(idx) == collector_idx {
                    if collector_direct.is_some() {
                        let diag = pt.fcu.diags.emit(
                            pt.active_unit,
                            file,
                            arg_span,
                            Severity::Error,
                            Some(2266),
                            format!(
                                "duplicate argument for parameter `.{arg_name}` in normal-form application `{head_name}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    if collector_collecting {
                        let diag = pt.fcu.diags.emit(
                            pt.active_unit,
                            file,
                            arg_span,
                            Severity::Error,
                            Some(2266),
                            format!(
                                "cannot mix positional variadic arguments with explicit named argument `.{arg_name}` in `{head_name}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    collector_direct = Some((val, arg_span));
                } else {
                    if slots[idx].is_some() {
                        let diag = pt.fcu.diags.emit(
                            pt.active_unit,
                            file,
                            arg_span,
                            Severity::Error,
                            Some(2266),
                            format!(
                                "duplicate argument for parameter `.{arg_name}` in normal-form application `{head_name}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    slots[idx] = Some((val, arg_span));
                }
            }
            RawTypeArg::Positional(val, arg_span) => {
                if let Some(slot_idx) =
                    next_fixed_slot(&mut pos_cursor, &slots, tparams, collector_idx)
                {
                    slots[slot_idx] = Some((val, arg_span));
                } else if let Some(ci) = collector_idx {
                    if collector_direct.is_some() {
                        let cname = tparams[ci]
                            .name
                            .get()
                            .map(|s| pool.sym_str(s).to_string())
                            .unwrap_or_else(|| format!("#{ci}"));
                        let diag = pt.fcu.diags.emit(
                            pt.active_unit,
                            file,
                            arg_span,
                            Severity::Error,
                            Some(2266),
                            format!(
                                "cannot pass positional variadic arguments when `.{cname}` is already supplied by name in `{head_name}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    collector_collecting = true;
                    collector_items.push((val, arg_span));
                } else {
                    let fixed_count = tparams
                        .iter()
                        .filter(|pd| pd.default_val == TermId::ANY_TYPE)
                        .count();
                    let diag = pt.fcu.diags.emit(
                        pt.active_unit,
                        file,
                        arg_span,
                        Severity::Error,
                        Some(2267),
                        format!(
                            "too many positional arguments in normal-form application `{head_name}`: expected {fixed_count}"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
            RawTypeArg::Expand(val, arg_span) => {
                // Check whether any fixed positional prefix slots remain unfilled.
                let mut probe = pos_cursor;
                let has_unfilled_fixed =
                    next_fixed_slot(&mut probe, &slots, tparams, collector_idx).is_some();
                if has_unfilled_fixed {
                    if let TermData::ValTuple(elems) = pool.view(val) {
                        for elem in elems {
                            if let Some(slot_idx) =
                                next_fixed_slot(&mut pos_cursor, &slots, tparams, collector_idx)
                            {
                                slots[slot_idx] = Some((elem, arg_span));
                            } else {
                                let diag = pt.fcu.diags.emit(
                                    pt.active_unit,
                                    file,
                                    arg_span,
                                    Severity::Error,
                                    Some(2267),
                                    format!(
                                        "tuple spread exceeds fixed prefix parameters of `{head_name}`"
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                        }
                    } else if matches!(
                        pool.view(val),
                        TermData::Tuple(es) if es.is_empty()
                    ) || val == TermId::VOID
                    {
                        // Empty tuple spread contributes 0 prefix items.
                    } else {
                        let got = crate::type_display::format_term(pt.fcu, val);
                        let diag = pt.fcu.diags.emit(
                            pt.active_unit,
                            file,
                            arg_span,
                            Severity::Error,
                            Some(2202),
                            format!(
                                "fixed prefix spread in `{head_name}` requires a tuple value, found `{got}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                } else if let Some(ci) = collector_idx {
                    if collector_direct.is_some() {
                        let cname = tparams[ci]
                            .name
                            .get()
                            .map(|s| pool.sym_str(s).to_string())
                            .unwrap_or_else(|| format!("#{ci}"));
                        let diag = pt.fcu.diags.emit(
                            pt.active_unit,
                            file,
                            arg_span,
                            Severity::Error,
                            Some(2266),
                            format!(
                                "cannot mix spread variadic arguments with explicit named argument `.{cname}` in `{head_name}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    collector_collecting = true;
                    match pool.view(val) {
                        TermData::ValListConcat { .. }
                        | TermData::ValNominal { variant: None, .. } => {
                            let mut flat = SmallVec::<[TermId; 8]>::new();
                            flatten_list_like_term(pool, val, &mut flat, 0);
                            for item in flat {
                                collector_items.push((item, arg_span));
                            }
                        }
                        TermData::Bound { sort, .. } | TermData::Rigid { sort, .. }
                            if sort != Sort::Type =>
                        {
                            if collector_items.is_empty() {
                                collector_direct = Some((val, arg_span));
                                collector_collecting = false;
                            } else {
                                collector_items.push((val, arg_span));
                            }
                        }
                        _ => {
                            let got = crate::type_display::format_term(pt.fcu, val);
                            let diag = pt.fcu.diags.emit(
                                pt.active_unit,
                                file,
                                arg_span,
                                Severity::Error,
                                Some(2202),
                                format!(
                                    "variadic spread in `{head_name}` requires a list value, found `{got}`"
                                ),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                    }
                } else {
                    let diag = pt.fcu.diags.emit(
                        pt.active_unit,
                        file,
                        arg_span,
                        Severity::Error,
                        Some(2267),
                        format!(
                            "unexpected spread argument in normal-form application `{head_name}`"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
        }
    }

    let mut final_args = SmallVec::<[TermId; 8]>::with_capacity(tparams.len());
    for (i, pd) in tparams.iter().enumerate() {
        let dom = if final_args.is_empty() {
            pd.domain
        } else {
            semantic_pool::subst_term(pool, tid, pd.domain, 0, &final_args)
        };
        if Some(i) == collector_idx {
            let elem_dom = extract_list_elem_domain(pt, dom);
            if let Some((direct_val, arg_span)) = collector_direct {
                validate_term_matches_domain(pt, file, arg_span, pt.active_unit, direct_val, dom)?;
                let canon_val = match pool.view(direct_val) {
                    TermData::ValListConcat { .. } | TermData::ValNominal { variant: None, .. } => {
                        let mut flat = SmallVec::<[TermId; 8]>::new();
                        flatten_list_like_term(pool, direct_val, &mut flat, 0);
                        pool.intern_term(
                            tid,
                            &TermKey::ValListConcat {
                                ty: dom,
                                parts: &flat,
                            },
                        )
                    }
                    _ => direct_val,
                };
                final_args.push(canon_val);
            } else {
                let mut flat = SmallVec::<[TermId; 8]>::with_capacity(collector_items.len());
                for &(item, item_span) in &collector_items {
                    if let Some(ed) = elem_dom {
                        validate_term_matches_domain(
                            pt,
                            file,
                            item_span,
                            pt.active_unit,
                            item,
                            ed,
                        )?;
                    }
                    flat.push(item);
                }
                let packed = pool.intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: dom,
                        parts: &flat,
                    },
                );
                final_args.push(packed);
            }
        } else if let Some((val, arg_span)) = slots[i] {
            if pd.sort != Sort::Runtime {
                validate_term_matches_domain(pt, file, arg_span, pt.active_unit, val, dom)?;
            }
            final_args.push(val);
        } else if pd.default_val != TermId::ANY_TYPE {
            let def_term = semantic_pool::subst_term(pool, tid, pd.default_val, 0, &final_args);
            let def_term = normalize_deferred_error_result(exec, pt, def_term);
            final_args.push(def_term);
        } else {
            let pname = pd
                .name
                .get()
                .map(|s| pool.sym_str(s).to_string())
                .unwrap_or_else(|| format!("#{i}"));
            let diag = pt.fcu.diags.emit(
                pt.active_unit,
                file,
                app_span,
                Severity::Error,
                Some(2267),
                format!(
                    "missing required argument for parameter `{pname}` in normal-form application `{head_name}`"
                ),
            );
            return Err(ElabError::Failed(diag));
        }
    }

    if pt.fcu.protocols.pointer_nf_decl == Some(decl) && final_args.len() == 1 {
        return Ok(pool.intern_term(tid, &TermKey::Pointer(final_args[0])));
    }
    if pt.fcu.protocols.optional_nf_decl == Some(decl) && final_args.len() == 1 {
        return Ok(pool.intern_term(tid, &TermKey::Optional(final_args[0])));
    }
    if pt.fcu.protocols.error_qualified_nf_decl == Some(decl) && final_args.len() == 2 {
        let errs_arg = final_args[0];
        let val_arg = final_args[1];
        if matches!(pool.view(errs_arg), TermData::ComptimeCall { .. }) {
            return Ok(pool.intern_term(
                tid,
                &TermKey::DeferredErrorResult {
                    errors: errs_arg,
                    result: val_arg,
                },
            ));
        }
        let mut flat: SmallVec<[TermId; 4]> = SmallVec::new();
        flatten_error_row_term(pool, errs_arg, &mut flat, 0);
        return Ok(pool.intern_term(
            tid,
            &TermKey::ErrorResult {
                errors: &flat,
                result: val_arg,
            },
        ));
    }

    Ok(pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head: decl,
            sort: Sort::Type,
            args: &final_args,
        },
    ))
}

/// Resolve a declaration `decl` applied to type/value `args` into its semantic `TermId`:
/// - `TypeAlias` -> ensures `AliasDef` and instantiates target (never unfolds `NormalFormHead`!).
/// - `NormalFormHead` -> `TermKey::NormalForm { head: decl, sort: Type, args }` (NEVER unfolds!).
/// - `Struct`/`Enum`/`Newtype` -> `TermKey::Nominal { decl, args }`.
/// - `Const` -> ensures `ConstVal` and returns its frozen `TermId`!
/// - `Function` (comptime type-returning fn) -> evaluates directly via `comptime_vm::ComptimeVm`!
/// Beta-reduce a higher-order associated type closure application such as
/// `assoc Tmp: for<S: Type> Type = |_s: Type| -> Type { i32 };` applied to `Tmp<Arg>`.
pub(crate) fn eval_assoc_type_closure_app(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    assoc_decl: DeclId,
    args: &[TermId],
    self_ty: Option<TermId>,
) -> ElabResult<Option<TermId>> {
    let Some((file, item)) = exec.load_decl_hir(pt.fcu, assoc_decl) else {
        return Ok(None);
    };
    let Some(parent_decl) = item.parent_decl else {
        return Ok(None);
    };
    let Some(parent_kind) = pt.fcu.decls.meta(parent_decl).map(|m| m.kind) else {
        return Ok(None);
    };
    match parent_kind {
        DeclKind::Impl | DeclKind::CodeGenerator => {}
        DeclKind::Trait => {
            // A trait's associated type default is overridable by `impl`s; never collapse it
            // eagerly while its arguments are still symbolic (`Bound`/`Rigid`/`Meta`) during
            // generic trait signature elaboration or impl conformance checking.
            let has_symbolic_arg = args.iter().any(|&arg| {
                arg == TermId::ANY_TYPE
                    || matches!(
                        pt.fcu.pool.view(arg),
                        TermData::Bound { .. } | TermData::Rigid { .. }
                    )
            });
            if has_symbolic_arg {
                return Ok(None);
            }
        }
        _ => return Ok(None),
    }
    let OwnedItemKind::Associated(a) = &item.kind else {
        return Ok(None);
    };
    let Some(def_e) = a.default else {
        return Ok(None);
    };
    let mut scope = TypeEvalScope::new();
    scope.self_ty = self_ty;
    if let Ok(imp) = pt.ensure_impl_header(parent_decl, exec) {
        if scope.self_ty.is_none() {
            scope.self_ty = Some(imp.subject);
        }
        let mut matched_bindings: SmallVec<[TermId; 8]> = SmallVec::new();
        let matched_ok = self_ty.is_some_and(|s| {
            match_impl_subject_pattern_sigs(pt.fcu, pt.tid, imp.subject, s, &mut matched_bindings)
        });
        let subj_args = if matched_ok {
            matched_bindings
        } else {
            self_ty
                .map(|s| extract_subject_clause_args(&pt.fcu.pool, s))
                .unwrap_or_default()
        };
        let tparams = fcu_tyres::decode_param_decls(&pt.fcu.pool, imp.type_params);
        if let Some((_, pitem)) = exec.load_decl_hir(pt.fcu, parent_decl) {
            if let OwnedItemKind::Impl(imp_def) = &pitem.kind {
                let (opens, fixeds) = collect_effective_clauses_for_decl(
                    pt.fcu,
                    parent_decl,
                    &imp_def.clause_params,
                    &tparams,
                    0,
                );
                let mut open_vals = SmallVec::<[TermId; 8]>::with_capacity(opens.len());
                for (idx, oc) in opens.iter().enumerate() {
                    let pd = tparams.get(idx).copied().unwrap_or(ParamDecl::ty());
                    let val = subj_args
                        .get(idx)
                        .copied()
                        .filter(|&v| v != TermId::ANY_TYPE)
                        .unwrap_or_else(|| {
                            pt.fcu.pool.intern_term(
                                pt.tid,
                                &TermKey::Bound {
                                    depth: 0,
                                    index: idx as u32,
                                    sort: pd.sort,
                                },
                            )
                        });
                    open_vals.push(val);
                    scope
                        .params
                        .push((oc.name.clone(), oc.def_id, val, pd.domain, pd.sort));
                }
                for fc in fixeds {
                    let val = if open_vals.is_empty() {
                        fc.term
                    } else {
                        semantic_pool::subst_term(&pt.fcu.pool, pt.tid, fc.term, 0, &open_vals)
                    };
                    let dom = if open_vals.is_empty() {
                        fc.domain
                    } else {
                        semantic_pool::subst_term(&pt.fcu.pool, pt.tid, fc.domain, 0, &open_vals)
                    };
                    scope.params.push((fc.name, fc.def_id, val, dom, fc.sort));
                }
            }
        }
    }
    let res = match &file.expr(def_e).kind {
        OwnedExprKind::Closure { params, body, .. } => {
            for (idx, cp) in params.iter().enumerate() {
                let Some(&arg_term) = args.get(idx) else {
                    continue;
                };
                let p_name = match &file.pat(cp.pat).kind {
                    crate::hir_repr::OwnedPatternKind::Binding { name, .. } => name.clone(),
                    _ => String::new(),
                };
                let sort = pt.fcu.pool.sort(arg_term);
                let domain = if sort == Sort::Type {
                    TermId::TYPE
                } else {
                    TermId::ANY_TYPE
                };
                scope.params.push((p_name, None, arg_term, domain, sort));
            }
            let raw_body_expr = file.body(*body).value;
            let body_expr = match &file.expr(raw_body_expr).kind {
                OwnedExprKind::Block(blk) if blk.stmts.is_empty() => match blk.expr {
                    Some(tail) => tail,
                    None => return Ok(Some(TermId::VOID)),
                },
                _ => raw_body_expr,
            };
            eval_type_expr(exec, pt, &file, body_expr, &scope)?
        }
        _ => {
            // Issue #0397: named or partially applied pure comptime function assigned to an
            // associated item (`assoc Out: pure comptime fn(w: Integer) -> Type = Width;`).
            let raw_fn = eval_type_expr(exec, pt, &file, def_e, &scope)?;
            let norm_fn = normalize_deferred_error_result(exec, pt, raw_fn);
            let span = file.expr(def_e).span;
            match pt.fcu.pool.view(norm_fn) {
                TermData::ValFunction {
                    decl: fn_decl,
                    args: bound_args,
                } => {
                    let bound: SmallVec<[RawTypeArg; 8]> = bound_args
                        .iter()
                        .copied()
                        .map(|t| RawTypeArg::Positional(t, span))
                        .collect();
                    let raw_call_args: SmallVec<[RawTypeArg; 8]> = args
                        .iter()
                        .copied()
                        .map(|t| RawTypeArg::Positional(t, span))
                        .collect();
                    let all_concrete = bound_args.iter().chain(args.iter()).all(|&t| {
                        t != TermId::ANY_TYPE && !term_contains_symbolic(&pt.fcu.pool, t, 0)
                    });
                    if let Some(result) = eval_applied_comptime_fn(
                        exec,
                        pt,
                        fn_decl,
                        &bound,
                        &raw_call_args,
                        file.file_id,
                        span,
                    )? {
                        result
                    } else if all_concrete {
                        let mut all = bound;
                        all.extend_from_slice(&raw_call_args);
                        resolve_decl_as_type_with_raw_args(
                            exec,
                            pt,
                            fn_decl,
                            &all,
                            true,
                            scope.self_ty,
                            file.file_id,
                            span,
                        )?
                    } else if let Some((fn_file, fn_item)) = exec.load_decl_hir(pt.fcu, fn_decl)
                        && let OwnedItemKind::Fn(fn_sig, fn_body) = &fn_item.kind
                        && !fn_body.is_none()
                    {
                        // Symbolically beta-reduce single-expression pure comptime helper bodies
                        // (e.g. `pure comptime fn hash_map_field_type(_p: Symbol) -> Type where V: Type { V }`).
                        let mut fn_scope = TypeEvalScope::new();
                        for (idx, cp) in fn_sig.clause_params.iter().enumerate() {
                            if let Some(&val) = bound_args.get(idx) {
                                let sort = pt.fcu.pool.sort(val);
                                let dom = if sort == Sort::Type {
                                    TermId::TYPE
                                } else {
                                    TermId::ANY_TYPE
                                };
                                fn_scope
                                    .params
                                    .push((cp.name.clone(), cp.def_id, val, dom, sort));
                            }
                        }
                        for (idx, p) in fn_sig.params.iter().enumerate() {
                            if let Some(&val) = args.get(idx) {
                                let sort = pt.fcu.pool.sort(val);
                                let dom = if sort == Sort::Type {
                                    TermId::TYPE
                                } else {
                                    TermId::ANY_TYPE
                                };
                                fn_scope.params.push((p.name.clone(), None, val, dom, sort));
                            }
                        }
                        let raw_b = fn_file.body(*fn_body).value;
                        let tail_b = match &fn_file.expr(raw_b).kind {
                            OwnedExprKind::Block(blk) if blk.stmts.is_empty() => blk.expr,
                            _ => Some(raw_b),
                        };
                        if let Some(te) = tail_b
                            && let Ok(reduced) = eval_type_expr(exec, pt, &fn_file, te, &fn_scope)
                            && reduced != TermId::ANY_TYPE
                            && !matches!(pt.fcu.pool.view(reduced), TermData::ComptimeCall { .. })
                        {
                            reduced
                        } else {
                            return Ok(None);
                        }
                    } else {
                        return Ok(None);
                    }
                }
                _ => return Ok(None),
            }
        }
    };
    if res != TermId::ANY_TYPE
        && !matches!(pt.fcu.pool.view(res), TermData::ComptimeCall { .. })
        && (parent_kind == DeclKind::Impl || !term_contains_symbolic(&pt.fcu.pool, res, 0))
    {
        Ok(Some(res))
    } else {
        Ok(None)
    }
}

/// Resolve an unqualified `DeclKind::AssocType` owned by a `DeclKind::Impl` (e.g. `Err` inside
/// `impl TryInto<Target> for Source { assoc Err = Target.as(TryFrom<Source>).Err; fn try_into(...) -> !Err Target }`)
/// using the caller's full `TypeEvalScope` so multi-parameter impls never degrade into trait-less
/// `FieldType` (Issue #0400).
fn resolve_impl_assoc_type_in_scope(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    scope: &TypeEvalScope,
) -> ElabResult<Option<TermId>> {
    let Some(meta) = pt.fcu.decls.meta(decl).copied() else {
        return Ok(None);
    };
    if meta.kind != DeclKind::AssocType {
        return Ok(None);
    }
    let Some(parent_impl) = meta.parent.get() else {
        return Ok(None);
    };
    if !pt
        .fcu
        .decls
        .meta(parent_impl)
        .is_some_and(|pm| pm.kind == DeclKind::Impl)
    {
        return Ok(None);
    }
    let Ok(imp) = pt.ensure_impl_header(parent_impl, exec).copied() else {
        return Ok(None);
    };
    let tparams = fcu_tyres::decode_param_decls(&pt.fcu.pool, imp.type_params);
    let subj_args = scope
        .self_ty
        .map(|s| extract_subject_clause_args(&pt.fcu.pool, s))
        .unwrap_or_default();
    let mut impl_vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(tparams.len());
    if let Some((_, pitem)) = exec.load_decl_hir(pt.fcu, parent_impl)
        && let OwnedItemKind::Impl(imp_def) = &pitem.kind
    {
        let (opens, _) = collect_effective_clauses_for_decl(
            pt.fcu,
            parent_impl,
            &imp_def.clause_params,
            &tparams,
            0,
        );
        for (idx, oc) in opens.iter().enumerate() {
            let pd = tparams.get(idx).copied().unwrap_or(ParamDecl::ty());
            let val = scope
                .lookup_clause_param(&oc.name, oc.def_id)
                .or_else(|| subj_args.get(idx).copied())
                .unwrap_or_else(|| {
                    pt.fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::Bound {
                            depth: 0,
                            index: idx as u32,
                            sort: pd.sort,
                        },
                    )
                });
            impl_vals.push(val);
        }
    }
    if let Ok(recipe) = pt.ensure_trait_assoc(decl, exec)
        && let Some(eq_term) = recipe.equation_term.get()
        && eq_term != TermId::ANY_TYPE
    {
        let inst = if impl_vals.is_empty() {
            eq_term
        } else {
            semantic_pool::subst_term(&pt.fcu.pool, pt.tid, eq_term, 0, &impl_vals)
        };
        return Ok(Some(normalize_error_result_rec(exec, pt, inst, 0)));
    }
    let Some(subj) = scope.self_ty else {
        return Ok(None);
    };
    let trait_member = pt
        .ensure_trait_header(imp.trait_decl, exec)
        .ok()
        .and_then(|th| {
            pt.fcu
                .pool
                .extra_slice(th.members)
                .iter()
                .copied()
                .map(DeclId)
                .find(|&m| pt.fcu.decls.meta(m).is_some_and(|mm| mm.name == meta.name))
        })
        .unwrap_or(decl);
    let clauses = fcu_tyres::decode_impl_clauses(&pt.fcu.pool, imp.clauses);
    let inst_trait_args: SmallVec<[TermId; 4]> = clauses
        .trait_args
        .iter()
        .map(|&ta| {
            if impl_vals.is_empty() {
                ta
            } else {
                semantic_pool::subst_term(&pt.fcu.pool, pt.tid, ta, 0, &impl_vals)
            }
        })
        .collect();
    let assoc = pt.fcu.pool.intern_term(
        pt.tid,
        &TermKey::AssociatedType {
            interface: imp.trait_decl,
            member: trait_member,
            subject: subj,
            args: &inst_trait_args,
        },
    );
    Ok(Some(normalize_error_result_rec(exec, pt, assoc, 0)))
}

pub fn resolve_decl_as_type(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    args: &[TermId],
) -> ElabResult<TermId> {
    resolve_decl_as_type_in_scope(exec, pt, decl, args, None)
}

pub fn resolve_decl_as_type_in_scope(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    args: &[TermId],
    self_ty: Option<TermId>,
) -> ElabResult<TermId> {
    resolve_decl_as_type_with_named_in_scope(exec, pt, decl, args, &[], self_ty)
}

pub fn resolve_decl_as_type_with_named_in_scope(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    pos_args: &[TermId],
    named_args: &[(semantic_pool::SymId, TermId)],
    self_ty: Option<TermId>,
) -> ElabResult<TermId> {
    let active_file = pt
        .fcu
        .decls
        .meta(DeclId(pt.active_unit.id))
        .map_or(fcu::FileId(0), |m| m.file);
    let mut raw_args =
        SmallVec::<[RawTypeArg; 8]>::with_capacity(pos_args.len() + named_args.len());
    for &v in pos_args {
        raw_args.push(RawTypeArg::Positional(v, SourceSpan::DUMMY));
    }
    for &(sym, v) in named_args {
        raw_args.push(RawTypeArg::Named(sym, v, SourceSpan::DUMMY));
    }
    let has_explicit_app = !raw_args.is_empty();
    resolve_decl_as_type_with_raw_args(
        exec,
        pt,
        decl,
        &raw_args,
        has_explicit_app,
        self_ty,
        active_file,
        SourceSpan::DUMMY,
    )
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(crate) struct EffectiveOpenClause {
    pub(crate) name: String,
    pub(crate) def_id: Option<(u32, u32)>,
    pub(crate) open_index: u32,
    pub(crate) domain: TermId,
    pub(crate) sort: Sort,
    pub(crate) is_quote: bool,
    pub(crate) is_variadic: bool,
    pub(crate) local_id: u32,
    pub(crate) span: SourceSpan,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(crate) struct EffectiveFixedClause {
    pub(crate) name: String,
    pub(crate) def_id: Option<(u32, u32)>,
    pub(crate) term: TermId,
    pub(crate) domain: TermId,
    pub(crate) sort: Sort,
    pub(crate) is_quote: bool,
}

/// Collect effective open and fixed clause entries for `decl`, preferring the
/// expanded clauses published during signature/header elaboration when present
/// (which include clauses imported/specialized/renamed via `where use`) and
/// falling back to the raw HIR `clause_params` otherwise.
pub(crate) fn collect_effective_clauses_for_decl(
    fcu: &fcu::Fcu,
    decl: DeclId,
    fallback_params: &[OwnedClauseParam],
    tparams: &[ParamDecl],
    base_open: usize,
) -> (Vec<EffectiveOpenClause>, Vec<EffectiveFixedClause>) {
    if let Some(ec) = fcu.decls.expanded_clauses.get(decl.0) {
        let mut opens = Vec::new();
        let mut fixeds = Vec::new();
        for entry in &ec.entries {
            match entry {
                fcu::ExpandedClauseEntry::Open {
                    name,
                    def_id,
                    open_index,
                    domain,
                    sort,
                    is_quote,
                    is_variadic,
                } => {
                    let name_str = fcu.pool.sym_str(*name).to_string();
                    let matched_hir = fallback_params.iter().find(|cp| {
                        (def_id.is_some() && cp.def_id == *def_id) || cp.name == name_str
                    });
                    opens.push(EffectiveOpenClause {
                        name: name_str,
                        def_id: *def_id,
                        open_index: *open_index,
                        domain: *domain,
                        sort: *sort,
                        is_quote: *is_quote,
                        is_variadic: *is_variadic,
                        local_id: matched_hir.map_or(u32::MAX, |cp| cp.local_id),
                        span: matched_hir.map_or(SourceSpan::DUMMY, |cp| cp.span),
                    });
                }
                fcu::ExpandedClauseEntry::Fixed {
                    name,
                    def_id,
                    term,
                    domain,
                    sort,
                    is_quote,
                } => {
                    fixeds.push(EffectiveFixedClause {
                        name: fcu.pool.sym_str(*name).to_string(),
                        def_id: *def_id,
                        term: *term,
                        domain: *domain,
                        sort: *sort,
                        is_quote: *is_quote,
                    });
                }
            }
        }
        return (opens, fixeds);
    }
    let opens = fallback_params
        .iter()
        .enumerate()
        .map(|(idx, cp)| {
            let open_idx = base_open + idx;
            let pd = tparams.get(open_idx).copied().unwrap_or(ParamDecl::ty());
            EffectiveOpenClause {
                name: cp.name.clone(),
                def_id: cp.def_id,
                open_index: open_idx as u32,
                domain: pd.domain,
                sort: pd.sort,
                is_quote: cp.is_quote,
                is_variadic: matches!(cp.kind, OwnedClauseParamKind::Variadic(_)),
                local_id: cp.local_id,
                span: cp.span,
            }
        })
        .collect();
    (opens, Vec::new())
}

pub(crate) fn eval_deferred_default_term(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    term: TermId,
    file: fcu::FileId,
    span: SourceSpan,
) -> ElabResult<TermId> {
    let TermData::ComptimeCall {
        decl,
        type_args,
        args,
        ..
    } = pt.fcu.pool.view(term)
    else {
        return Ok(normalize_deferred_error_result(exec, pt, term));
    };
    let raw_type_args: SmallVec<[TermId; 8]> = type_args.iter().copied().collect();
    let raw_args: SmallVec<[TermId; 8]> = args.iter().copied().collect();
    let mut eval_type_args: SmallVec<[TermId; 8]> = SmallVec::with_capacity(raw_type_args.len());
    for a in raw_type_args {
        eval_type_args.push(eval_deferred_default_term(exec, pt, a, file, span)?);
    }
    let mut eval_args: SmallVec<[TermId; 8]> = SmallVec::with_capacity(raw_args.len());
    for a in raw_args {
        eval_args.push(eval_deferred_default_term(exec, pt, a, file, span)?);
    }
    let pool = &pt.fcu.pool;
    let all_closed = eval_type_args.iter().chain(eval_args.iter()).all(|&a| {
        a != TermId::ANY_TYPE
            && !term_contains_any_marker(pool, a, 0)
            && !term_contains_symbolic(pool, a, 0)
    });
    if !all_closed {
        return Ok(term);
    }
    if eval_type_args.is_empty() {
        if let Some(v) = try_eval_mounted_allocator_error_row(pt, decl, &eval_args) {
            return Ok(v);
        }
        let vm_args: SmallVec<[comptime_vm::VmVal; 8]> = eval_args
            .iter()
            .map(|&t| comptime_vm::VmVal::term(t))
            .collect();
        return exec
            .eval_comptime_call(pt, decl, &vm_args)
            .map_err(|e| match e {
                ElabError::Failed(d) => ElabError::Failed(d),
                other => {
                    let _ = (file, span);
                    other
                }
            });
    }
    let Some(body) = exec.elaborate_specialized_fn_body(pt, decl, &eval_type_args, false)? else {
        return Ok(term);
    };
    let vm_args: SmallVec<[comptime_vm::VmVal; 8]> = eval_args
        .iter()
        .map(|&t| comptime_vm::VmVal::term(t))
        .collect();
    exec.eval_comptime_body(pt, decl, &body, &vm_args)
}

/// Proposal 0016 §4 general clause-type inference:
/// Match a formal clause parameter's domain (e.g. `lift *A` -> `*Bound(0, idx)`) against an
/// independently known argument carrier type (e.g. `*ArenaAllocator`) to solve omitted earlier
/// type parameters before filling defaults, or report a conflict against an explicit/fixed type.
pub(crate) fn match_domain_for_clause_inference(
    pool: &semantic_pool::SemanticPool,
    formal_domain: TermId,
    actual_ty: TermId,
    explicit_slots: &[Option<TermId>],
    inferred_slots: &mut [Option<TermId>],
    depth: u32,
) -> Result<(), (usize, TermId, TermId)> {
    if depth > 8 || formal_domain == TermId::ANY_TYPE || actual_ty == TermId::ANY_TYPE {
        return Ok(());
    }
    let formal = if depth == 0 {
        match pool.view(formal_domain) {
            TermData::Lift(inner) => inner,
            _ => formal_domain,
        }
    } else {
        formal_domain
    };
    let actual = match pool.view(actual_ty) {
        TermData::Lift(inner) => inner,
        _ => actual_ty,
    };
    match (pool.view(formal), pool.view(actual)) {
        (
            TermData::Bound {
                depth: 0,
                index,
                sort: Sort::Type,
            },
            _,
        ) if (index as usize) < explicit_slots.len() => {
            if term_contains_any_marker(pool, actual, 0) {
                return Ok(());
            }
            let idx = index as usize;
            if let Some(existing) = explicit_slots[idx] {
                if existing != TermId::ANY_TYPE
                    && !term_contains_any_marker(pool, existing, 0)
                    && existing != actual
                {
                    return Err((idx, existing, actual));
                }
            } else if let Some(prev) = inferred_slots[idx] {
                if prev != actual {
                    return Err((idx, prev, actual));
                }
            } else {
                inferred_slots[idx] = Some(actual);
            }
            Ok(())
        }
        (TermData::Pointer(fi), TermData::Pointer(ai))
        | (TermData::Optional(fi), TermData::Optional(ai)) => match_domain_for_clause_inference(
            pool,
            fi,
            ai,
            explicit_slots,
            inferred_slots,
            depth + 1,
        ),
        (TermData::Tuple(fs), TermData::Tuple(as_)) if fs.len() == as_.len() => {
            for (f, a) in fs.into_iter().zip(as_) {
                match_domain_for_clause_inference(
                    pool,
                    f,
                    a,
                    explicit_slots,
                    inferred_slots,
                    depth + 1,
                )?;
            }
            Ok(())
        }
        (TermData::Nominal { decl: fd, args: fa }, TermData::Nominal { decl: ad, args: aa })
            if fd == ad && fa.len() == aa.len() =>
        {
            for (f, a) in fa.into_iter().zip(aa) {
                match_domain_for_clause_inference(
                    pool,
                    f,
                    a,
                    explicit_slots,
                    inferred_slots,
                    depth + 1,
                )?;
            }
            Ok(())
        }
        (
            TermData::NormalForm {
                head: fh, args: fa, ..
            },
            TermData::NormalForm {
                head: ah, args: aa, ..
            },
        ) if fh == ah && fa.len() == aa.len() => {
            for (f, a) in fa.into_iter().zip(aa) {
                match_domain_for_clause_inference(
                    pool,
                    f,
                    a,
                    explicit_slots,
                    inferred_slots,
                    depth + 1,
                )?;
            }
            Ok(())
        }
        (TermData::Lift(fi), _) => match_domain_for_clause_inference(
            pool,
            fi,
            actual,
            explicit_slots,
            inferred_slots,
            depth + 1,
        ),
        _ => Ok(()),
    }
}

/// Structural equality on `TypeRef` that resolves `Hole`s through their respective `RuntimeEnvId`s
/// so `Tag<a.ref>` and `Tag<b.ref>` (same `core`, distinct `env` atoms) are never conflated.
#[allow(dead_code)]
pub(crate) fn type_refs_structurally_equal(
    pool: &semantic_pool::SemanticPool,
    a: fcu::TypeRef,
    b: fcu::TypeRef,
    depth: u32,
) -> bool {
    if depth > 16 {
        return a == b;
    }
    if a == b {
        return true;
    }
    if a.env == b.env {
        return a.core == b.core;
    }
    match (pool.view(a.core), pool.view(b.core)) {
        (
            TermData::Hole {
                index: i1,
                sort: s1,
            },
            TermData::Hole {
                index: i2,
                sort: s2,
            },
        ) => {
            s1 == s2
                && pool.env_atoms(a.env).get(i1 as usize) == pool.env_atoms(b.env).get(i2 as usize)
        }
        (TermData::Pointer(x), TermData::Pointer(y))
        | (TermData::Optional(x), TermData::Optional(y))
        | (TermData::Lift(x), TermData::Lift(y)) => type_refs_structurally_equal(
            pool,
            fcu::TypeRef::new(x, a.env),
            fcu::TypeRef::new(y, b.env),
            depth + 1,
        ),
        (TermData::Nominal { decl: d1, args: a1 }, TermData::Nominal { decl: d2, args: a2 }) => {
            d1 == d2
                && a1.len() == a2.len()
                && a1.into_iter().zip(a2).all(|(x, y)| {
                    type_refs_structurally_equal(
                        pool,
                        fcu::TypeRef::new(x, a.env),
                        fcu::TypeRef::new(y, b.env),
                        depth + 1,
                    )
                })
        }
        (TermData::Tuple(a1), TermData::Tuple(a2)) => {
            a1.len() == a2.len()
                && a1.into_iter().zip(a2).all(|(x, y)| {
                    type_refs_structurally_equal(
                        pool,
                        fcu::TypeRef::new(x, a.env),
                        fcu::TypeRef::new(y, b.env),
                        depth + 1,
                    )
                })
        }
        (
            TermData::NormalForm {
                head: h1,
                sort: s1,
                args: a1,
            },
            TermData::NormalForm {
                head: h2,
                sort: s2,
                args: a2,
            },
        ) => {
            h1 == h2
                && s1 == s2
                && a1.len() == a2.len()
                && a1.into_iter().zip(a2).all(|(x, y)| {
                    type_refs_structurally_equal(
                        pool,
                        fcu::TypeRef::new(x, a.env),
                        fcu::TypeRef::new(y, b.env),
                        depth + 1,
                    )
                })
        }
        (
            TermData::ErrorResult {
                errors: e1,
                result: r1,
            },
            TermData::ErrorResult {
                errors: e2,
                result: r2,
            },
        ) => {
            e1.len() == e2.len()
                && type_refs_structurally_equal(
                    pool,
                    fcu::TypeRef::new(r1, a.env),
                    fcu::TypeRef::new(r2, b.env),
                    depth + 1,
                )
                && e1.into_iter().zip(e2).all(|(x, y)| {
                    type_refs_structurally_equal(
                        pool,
                        fcu::TypeRef::new(x, a.env),
                        fcu::TypeRef::new(y, b.env),
                        depth + 1,
                    )
                })
        }
        _ => a.core == b.core,
    }
}

/// `TypeRef`-aware variant of [`match_domain_for_clause_inference`] that preserves `RuntimeEnvId`
/// when comparing explicit/inferred slots and inferring omitted type parameters.
#[allow(dead_code)]
pub(crate) fn match_domain_for_clause_inference_ref(
    pool: &semantic_pool::SemanticPool,
    formal_domain: TermId,
    actual_ty: fcu::TypeRef,
    explicit_slots: &[Option<fcu::TypeRef>],
    inferred_slots: &mut [Option<fcu::TypeRef>],
    depth: u32,
) -> Result<(), (usize, fcu::TypeRef, fcu::TypeRef)> {
    if depth > 8 || formal_domain == TermId::ANY_TYPE || actual_ty.core == TermId::ANY_TYPE {
        return Ok(());
    }
    let formal = if depth == 0 {
        match pool.view(formal_domain) {
            TermData::Lift(inner) => inner,
            _ => formal_domain,
        }
    } else {
        formal_domain
    };
    let actual_core = match pool.view(actual_ty.core) {
        TermData::Lift(inner) => inner,
        _ => actual_ty.core,
    };
    let actual = fcu::TypeRef::new(actual_core, actual_ty.env);
    match (pool.view(formal), pool.view(actual.core)) {
        (
            TermData::Bound {
                depth: 0,
                index,
                sort: Sort::Type,
            },
            _,
        ) if (index as usize) < explicit_slots.len() => {
            if term_contains_any_marker(pool, actual.core, 0) {
                return Ok(());
            }
            let idx = index as usize;
            if let Some(existing) = explicit_slots[idx] {
                if existing.core != TermId::ANY_TYPE
                    && !term_contains_any_marker(pool, existing.core, 0)
                    && !type_refs_structurally_equal(pool, existing, actual, 0)
                {
                    return Err((idx, existing, actual));
                }
            } else if let Some(prev) = inferred_slots[idx] {
                if !type_refs_structurally_equal(pool, prev, actual, 0) {
                    return Err((idx, prev, actual));
                }
            } else {
                inferred_slots[idx] = Some(actual);
            }
            Ok(())
        }
        (TermData::Pointer(fi), TermData::Pointer(ai))
        | (TermData::Optional(fi), TermData::Optional(ai)) => {
            match_domain_for_clause_inference_ref(
                pool,
                fi,
                fcu::TypeRef::new(ai, actual.env),
                explicit_slots,
                inferred_slots,
                depth + 1,
            )
        }
        (TermData::Tuple(fs), TermData::Tuple(as_)) if fs.len() == as_.len() => {
            for (f, a) in fs.into_iter().zip(as_) {
                match_domain_for_clause_inference_ref(
                    pool,
                    f,
                    fcu::TypeRef::new(a, actual.env),
                    explicit_slots,
                    inferred_slots,
                    depth + 1,
                )?;
            }
            Ok(())
        }
        (TermData::Nominal { decl: fd, args: fa }, TermData::Nominal { decl: ad, args: aa })
            if fd == ad && fa.len() == aa.len() =>
        {
            for (f, a) in fa.into_iter().zip(aa) {
                match_domain_for_clause_inference_ref(
                    pool,
                    f,
                    fcu::TypeRef::new(a, actual.env),
                    explicit_slots,
                    inferred_slots,
                    depth + 1,
                )?;
            }
            Ok(())
        }
        (
            TermData::NormalForm {
                head: fh, args: fa, ..
            },
            TermData::NormalForm {
                head: ah, args: aa, ..
            },
        ) if fh == ah && fa.len() == aa.len() => {
            for (f, a) in fa.into_iter().zip(aa) {
                match_domain_for_clause_inference_ref(
                    pool,
                    f,
                    fcu::TypeRef::new(a, actual.env),
                    explicit_slots,
                    inferred_slots,
                    depth + 1,
                )?;
            }
            Ok(())
        }
        (TermData::Lift(fi), _) => match_domain_for_clause_inference_ref(
            pool,
            fi,
            actual,
            explicit_slots,
            inferred_slots,
            depth + 1,
        ),
        _ => Ok(()),
    }
}

fn bind_type_inputs(
    pt: &PerThread<'_>,
    tparams: &[ParamDecl],
    raw_args: &[RawTypeArg],
    file: fcu::FileId,
    app_span: SourceSpan,
    name: &str,
    kind: DeclKind,
) -> ElabResult<SmallVec<[TermId; 8]>> {
    bind_type_inputs_in_frame(
        pt,
        tparams,
        raw_args,
        file,
        app_span,
        name,
        kind,
        SmallVec::new(),
    )
}

#[allow(clippy::too_many_arguments)]
fn bind_type_inputs_with_scope(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    tparams: &[ParamDecl],
    raw_args: &[RawTypeArg],
    scope: Option<&TypeEvalScope>,
    file: fcu::FileId,
    app_span: SourceSpan,
    name: &str,
    kind: DeclKind,
) -> ElabResult<SmallVec<[TermId; 8]>> {
    let pool = &pt.fcu.pool;
    let tid = pt.tid;
    let kind_str = match kind {
        DeclKind::AssocType => "associated type family",
        DeclKind::TypeAlias => "alias",
        DeclKind::Function => "comptime function",
        DeclKind::CodeGenerator => "derive strategy",
        DeclKind::WhereTemplate => "where template",
        _ => "nominal",
    };
    let mut slots: SmallVec<[Option<TermId>; 8]> = smallvec::smallvec![None; tparams.len()];
    let mut slot_spans: SmallVec<[SourceSpan; 8]> = smallvec::smallvec![app_span; tparams.len()];
    let mut cursor = 0usize;

    let reject = |pt: &PerThread<'_>, span, code, reason: String| {
        ElabError::Failed(pt.fcu.diags.emit(
            pt.active_unit,
            file,
            span,
            Severity::Error,
            Some(code),
            format!("{reason} in {kind_str} application `{name}`"),
        ))
    };
    for &arg in raw_args {
        let (idx, value, span) = match arg {
            RawTypeArg::Named(sym, value, span) => {
                let idx = tparams
                    .iter()
                    .position(|pd| pd.name.get() == Some(sym))
                    .ok_or_else(|| {
                        reject(
                            pt,
                            span,
                            2266,
                            format!("unknown named parameter `.{}`", pool.sym_str(sym)),
                        )
                    })?;
                (idx, value, span)
            }
            RawTypeArg::Positional(value, span) | RawTypeArg::Expand(value, span) => {
                while cursor < slots.len()
                    && (slots[cursor].is_some() || tparams[cursor].default_val != TermId::ANY_TYPE)
                {
                    cursor += 1;
                }
                if cursor == slots.len() {
                    return Err(reject(
                        pt,
                        span,
                        2267,
                        "too many positional arguments".into(),
                    ));
                }
                (cursor, value, span)
            }
        };
        if slots[idx].replace(value).is_some() {
            return Err(reject(pt, span, 2266, "duplicate argument".into()));
        }
        slot_spans[idx] = span;
    }

    // Proposal 0016 §4: Before filling defaults, infer omitted earlier type parameters from any
    // explicitly supplied later argument whose carrier type is independently known (e.g. `*B`
    // against formal domain `lift *A`), rejecting conflicts with explicit/fixed types.
    if let Some(sc) = scope {
        let mut inferred: SmallVec<[Option<TermId>; 8]> = smallvec::smallvec![None; tparams.len()];
        for (k, pd) in tparams.iter().enumerate() {
            let Some(val) = slots[k] else {
                continue;
            };
            let Some(known_ty) = sc.known_arg_type(exec, pt, val) else {
                continue;
            };
            if let Err((conflict_idx, existing, actual)) = match_domain_for_clause_inference(
                &pt.fcu.pool,
                pd.domain,
                known_ty,
                &slots,
                &mut inferred,
                0,
            ) {
                let param_name = tparams[conflict_idx]
                    .name
                    .get()
                    .map(|s| format!(".{}", pt.fcu.pool.sym_str(s)))
                    .unwrap_or_else(|| format!("#{conflict_idx}"));
                let src_name = pd
                    .name
                    .get()
                    .map(|s| format!(".{}", pt.fcu.pool.sym_str(s)))
                    .unwrap_or_else(|| format!("#{k}"));
                let exp_s = crate::type_display::format_term(pt.fcu, existing);
                let act_s = crate::type_display::format_term(pt.fcu, actual);
                return Err(reject(
                    pt,
                    slot_spans[k],
                    2202,
                    format!(
                        "conflicting type for parameter `{param_name}`: expected `{exp_s}`, but argument `{src_name}` requires `{act_s}`"
                    ),
                ));
            }
        }
        for (i, inf) in inferred.into_iter().enumerate() {
            if slots[i].is_none()
                && let Some(ty) = inf
            {
                slots[i] = Some(ty);
            }
        }
    }

    let mut full_args: SmallVec<[TermId; 8]> = SmallVec::with_capacity(tparams.len());
    for (idx, pd) in tparams.iter().enumerate() {
        if let Some(v) = slots[idx] {
            full_args.push(v);
        } else if pd.default_val != TermId::ANY_TYPE {
            let def_term =
                semantic_pool::subst_term(&pt.fcu.pool, tid, pd.default_val, 0, &full_args);
            let def_term = if matches!(pt.fcu.pool.view(def_term), TermData::ComptimeCall { .. }) {
                eval_deferred_default_term(exec, pt, def_term, file, app_span)?
            } else {
                def_term
            };
            full_args.push(def_term);
        } else {
            return Err(reject(
                pt,
                app_span,
                2267,
                "missing required argument".into(),
            ));
        }
    }
    Ok(full_args)
}

fn bind_type_inputs_in_frame(
    pt: &PerThread<'_>,
    tparams: &[ParamDecl],
    raw_args: &[RawTypeArg],
    file: fcu::FileId,
    app_span: SourceSpan,
    name: &str,
    kind: DeclKind,
    mut full_args: SmallVec<[TermId; 8]>,
) -> ElabResult<SmallVec<[TermId; 8]>> {
    let pool = &pt.fcu.pool;
    let tid = pt.tid;
    let kind = match kind {
        DeclKind::AssocType => "associated type family",
        DeclKind::TypeAlias => "alias",
        DeclKind::Function => "comptime function",
        DeclKind::CodeGenerator => "derive strategy",
        DeclKind::WhereTemplate => "where template",
        _ => "nominal",
    };
    // Bind in source order. A named input reserves its formal
    // slot before the next positional input is considered.
    let mut slots: SmallVec<[Option<TermId>; 8]> = smallvec::smallvec![None; tparams.len()];
    let mut cursor = 0usize;

    let reject = |span, code, reason: String| {
        ElabError::Failed(pt.fcu.diags.emit(
            pt.active_unit,
            file,
            span,
            Severity::Error,
            Some(code),
            format!("{reason} in {kind} application `{name}`"),
        ))
    };
    for &arg in raw_args {
        let (idx, value, span) = match arg {
            RawTypeArg::Named(sym, value, span) => {
                let idx = tparams
                    .iter()
                    .position(|pd| pd.name.get() == Some(sym))
                    .ok_or_else(|| {
                        reject(
                            span,
                            2266,
                            format!("unknown named parameter `.{}`", pool.sym_str(sym)),
                        )
                    })?;
                (idx, value, span)
            }
            RawTypeArg::Positional(value, span) | RawTypeArg::Expand(value, span) => {
                while cursor < slots.len()
                    && (slots[cursor].is_some() || tparams[cursor].default_val != TermId::ANY_TYPE)
                {
                    cursor += 1;
                }
                if cursor == slots.len() {
                    return Err(reject(span, 2267, "too many positional arguments".into()));
                }
                (cursor, value, span)
            }
        };
        if slots[idx].replace(value).is_some() {
            return Err(reject(span, 2266, "duplicate argument".into()));
        }
    }
    for (idx, pd) in tparams.iter().enumerate() {
        if let Some(v) = slots[idx] {
            full_args.push(v);
        } else if pd.default_val != TermId::ANY_TYPE {
            let def_term = semantic_pool::subst_term(pool, tid, pd.default_val, 0, &full_args);
            full_args.push(def_term);
        } else {
            return Err(reject(app_span, 2267, "missing required argument".into()));
        }
    }
    Ok(full_args)
}

// A suspended type computation still has to accept its lexical inputs.
// Check disjoint scalar domains now, leaving value-dependent range checks
// and unresolved projections for instantiation.
fn check_symbolic_call_domains(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    scope: &TypeEvalScope,
    decl: DeclId,
    args: &[RawTypeArg],
    file: fcu::FileId,
) -> ElabResult<()> {
    let pool = &pt.fcu.pool;
    if !pt.fcu.decls.meta(decl).is_some_and(|m| {
        matches!(m.kind, DeclKind::Function | DeclKind::Method)
            && m.flags.contains(DeclFlags::IS_COMPTIME)
    }) || !args.iter().any(|a| {
        matches!(*a, RawTypeArg::Positional(t, _) if matches!(pool.view(t), TermData::Bound { .. } | TermData::Rigid { .. }))
    }) {
        return Ok(());
    }
    let sig = *pt.ensure_decl_sig(decl, exec)?;
    if sig
        .attrs
        .intersects(DeclAttrBits::HAS_VARIADIC_PARAM | DeclAttrBits::HAS_OPTIONAL_OR_IMPLICIT_PARAM)
    {
        return Ok(());
    }
    let domains = pool.term_slice(sig.param_domains);
    for (arg, expected) in args.iter().zip(domains) {
        let RawTypeArg::Positional(term, span) = *arg else {
            break;
        };
        if !matches!(
            pool.view(term),
            TermData::Bound { .. } | TermData::Rigid { .. }
        ) {
            continue;
        }
        let Some(&(_, _, _, actual, _)) = scope.params.iter().rev().find(|p| p.2 == term) else {
            continue;
        };
        let (TermData::Primitive(want), TermData::Primitive(have)) =
            (pool.view(expected), pool.view(actual))
        else {
            continue;
        };
        let scalar = |p: Primitive| {
            matches!(
                p,
                Primitive::Bool | Primitive::Str | Primitive::Char | Primitive::Symbol
            )
        };
        let numeric = |p: Primitive| {
            p.fixed_integer_layout().is_some()
                || matches!(
                    p,
                    Primitive::Isize
                        | Primitive::Usize
                        | Primitive::Integer
                        | Primitive::Float
                        | Primitive::F16
                        | Primitive::Bf16
                        | Primitive::F32
                        | Primitive::F64
                )
        };
        if want != have
            && ((scalar(want) && (numeric(have) || scalar(have)))
                || (numeric(want) && scalar(have)))
        {
            let exp = crate::type_display::format_term(pt.fcu, expected);
            let got = crate::type_display::format_term(pt.fcu, actual);
            return Err(ElabError::Failed(pt.fcu.diags.emit(
                pt.active_unit,
                file,
                span,
                Severity::Error,
                Some(2202),
                format!("type mismatch in comptime argument: expected `{exp}`, found `{got}`"),
            )));
        }
    }
    Ok(())
}

// Type expressions retain two argument lists. A free comptime body with
// ordinary parameters receives its clause inputs by specialization, while
// a clause-only body exposes those inputs as VM parameters.
fn eval_applied_comptime_fn(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    clauses: &[RawTypeArg],
    ordinary: &[RawTypeArg],
    file: fcu::FileId,
    span: SourceSpan,
) -> ElabResult<Option<TermId>> {
    let Some(meta) = pt.fcu.decls.meta(decl).copied() else {
        return Ok(None);
    };
    if meta.kind != DeclKind::Function
        || !meta.flags.contains(DeclFlags::IS_COMPTIME)
        || meta.parent.get().is_some()
    {
        return Ok(None);
    }
    let Some((_, item)) = exec.load_decl_hir(pt.fcu, decl) else {
        return Ok(None);
    };
    let OwnedItemKind::Fn(sig, _) = &item.kind else {
        return Ok(None);
    };
    if sig.clause_params.is_empty()
        || sig
            .clause_params
            .iter()
            .any(|p| matches!(p.kind, crate::hir_repr::OwnedClauseParamKind::Variadic(_)))
    {
        return Ok(None);
    }
    let data = *pt.ensure_decl_sig(decl, exec)?;
    let pool = &pt.fcu.pool;
    let params = fcu_tyres::decode_param_decls(pool, data.type_params);
    let bound = bind_type_inputs(
        pt,
        &params,
        clauses,
        file,
        span,
        pool.sym_str(meta.name),
        meta.kind,
    )?;
    for (i, param) in params.iter().enumerate() {
        let domain = semantic_pool::subst_term(pool, pt.tid, param.domain, 0, &bound[..i]);
        validate_call_input(exec, pt, file, span, bound[i], domain, i)?;
    }
    let domains = pool.term_slice(data.param_domains);
    let formals: SmallVec<[ParamDecl; 8]> = sig
        .params
        .iter()
        .zip(domains)
        .map(|(p, domain)| ParamDecl {
            name: fcu::OptSymId::some(pool.intern_sym(pt.tid, &p.name)),
            domain,
            ..ParamDecl::ty()
        })
        .collect();
    let inputs = bind_type_inputs(
        pt,
        &formals,
        ordinary,
        file,
        span,
        pool.sym_str(meta.name),
        meta.kind,
    )?;
    for (i, p) in formals.iter().enumerate() {
        let domain = semantic_pool::subst_term(pool, pt.tid, p.domain, 1, &bound);
        let domain = semantic_pool::subst_term(pool, pt.tid, domain, 0, &inputs[..i]);
        validate_call_input(exec, pt, file, span, inputs[i], domain, i)?;
    }
    if bound
        .iter()
        .chain(&inputs)
        .any(|&arg| term_contains_any_marker(pool, arg, 0) || term_contains_symbolic(pool, arg, 0))
    {
        return Ok(None);
    }
    if !data.capabilities.is_empty() {
        let mut all = bound.clone();
        all.extend_from_slice(&inputs);
        check_nominal_formation(exec, pt, data.capabilities, &all)
            .map_err(|msg| sig_error(pt.fcu, pt.active_unit, file, span, msg))?;
    }
    let args = if inputs.is_empty() { &bound } else { &inputs };
    let vm_args: SmallVec<[_; 8]> = args.iter().copied().map(comptime_vm::VmVal::term).collect();
    if inputs.is_empty() {
        return exec.eval_comptime_call(pt, decl, &vm_args).map(Some);
    }
    let Some(body) = exec.elaborate_specialized_fn_body(pt, decl, &bound, false)? else {
        return Err(sig_error(
            pt.fcu,
            pt.active_unit,
            file,
            span,
            "missing specialized comptime body",
        ));
    };
    exec.eval_comptime_body(pt, decl, &body, &vm_args).map(Some)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_decl_as_type_with_raw_args(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    raw_args: &[RawTypeArg],
    has_explicit_app: bool,
    self_ty: Option<TermId>,
    file: fcu::FileId,
    app_span: SourceSpan,
) -> ElabResult<TermId> {
    resolve_decl_as_type_with_raw_args_in_scope(
        exec,
        pt,
        decl,
        raw_args,
        has_explicit_app,
        self_ty,
        None,
        file,
        app_span,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_decl_as_type_with_raw_args_in_scope(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    raw_args: &[RawTypeArg],
    has_explicit_app: bool,
    self_ty: Option<TermId>,
    scope: Option<&TypeEvalScope>,
    file: fcu::FileId,
    app_span: SourceSpan,
) -> ElabResult<TermId> {
    let flat_args: SmallVec<[TermId; 8]> = raw_args
        .iter()
        .map(|arg| match *arg {
            RawTypeArg::Positional(v, _)
            | RawTypeArg::Expand(v, _)
            | RawTypeArg::Named(_, v, _) => v,
        })
        .collect();
    let args: &[TermId] = &flat_args;
    let pool = &pt.fcu.pool;
    let tid = pt.tid;
    let Some(meta) = pt.fcu.decls.meta(decl).copied() else {
        return Ok(pool.intern_term(tid, &TermKey::Nominal { decl, args }));
    };

    if meta.kind == DeclKind::AssocType {
        // A family is applied against its public parameter list. The
        // closure's local binders can have entirely different names.
        let mut family_args = None;
        if has_explicit_app
            && let Some((source, item)) = exec.load_decl_hir(pt.fcu, decl)
            && let OwnedItemKind::Associated(assoc) = &item.kind
        {
            let mut scope = TypeEvalScope::new();
            scope.self_ty = self_ty;
            let params = extract_nf_const_param_decls(exec, pt, &source, assoc.ty, &scope)?;
            if !params.is_empty() {
                let bound = bind_type_inputs(
                    pt,
                    &params,
                    raw_args,
                    file,
                    app_span,
                    pool.sym_str(meta.name),
                    meta.kind,
                )?;
                for (i, param) in params.iter().enumerate() {
                    let domain = semantic_pool::subst_term(pool, tid, param.domain, 0, &bound[..i]);
                    validate_term_matches_domain(
                        pt,
                        file,
                        app_span,
                        pt.active_unit,
                        bound[i],
                        domain,
                    )?;
                }
                family_args = Some(bound);
            }
        }
        let args = family_args.as_deref().unwrap_or(args);
        if !args.is_empty() {
            if let Some(reduced) = eval_assoc_type_closure_app(exec, pt, decl, args, self_ty)? {
                return Ok(reduced);
            }
            return Ok(pool.intern_term(tid, &TermKey::Nominal { decl, args }));
        }
        if let Some(subj) = self_ty {
            if let Some(parent_trait) = meta.parent.get() {
                if let Ok(th) = pt.ensure_trait_header(parent_trait, exec) {
                    let tparams = fcu_tyres::decode_param_decls(pool, th.type_params);
                    if !tparams.is_empty() {
                        let mut bound_args: SmallVec<[TermId; 4]> =
                            SmallVec::with_capacity(tparams.len());
                        for (i, pd) in tparams.iter().enumerate() {
                            bound_args.push(pool.intern_term(
                                tid,
                                &TermKey::Bound {
                                    depth: 1,
                                    index: i as u32,
                                    sort: pd.sort,
                                },
                            ));
                        }
                        return Ok(pool.intern_term(
                            tid,
                            &TermKey::AssociatedType {
                                interface: parent_trait,
                                member: decl,
                                subject: subj,
                                args: &bound_args,
                            },
                        ));
                    }
                }
            }
            let sym_term = pool.intern_term(tid, &TermKey::ValSymbol(meta.name));
            let ft = pool.intern_term(
                tid,
                &TermKey::FieldType {
                    subject: subj,
                    field: sym_term,
                },
            );
            return Ok(normalize_assoc_field_type(exec, pt, ft));
        }
    }

    match meta.kind {
        DeclKind::WhereTemplate => {
            let tname = pool.sym_str(meta.name);
            return Err(ElabError::Failed(pt.fcu.diags.emit(
                pt.active_unit,
                file,
                app_span,
                Severity::Error,
                Some(2201),
                format!(
                    "`template where` `{tname}` cannot be used as a type; use it in a `where use` clause"
                ),
            )));
        }
        DeclKind::TypeAlias => {
            if is_builtin_bitvec_typealias(pt.fcu, decl) && raw_args.len() == 1 {
                let w_arg = match raw_args[0] {
                    RawTypeArg::Positional(t, _)
                    | RawTypeArg::Named(_, t, _)
                    | RawTypeArg::Expand(t, _) => t,
                };
                if let TermData::ValInt(big) = pool.view(w_arg)
                    && let Some(w) = big.to_i32()
                    && w >= 0
                {
                    return Ok(
                        pool.intern_term(tid, &TermKey::Primitive(Primitive::BitVec(w as u32)))
                    );
                }
                if w_arg != TermId::ANY_TYPE {
                    return Ok(pool.intern_term(
                        tid,
                        &TermKey::NormalForm {
                            head: decl,
                            sort: Sort::Type,
                            args: &[w_arg],
                        },
                    ));
                }
                return Ok(TermId::ANY_TYPE);
            }
            if is_builtin_arb_int_typealias(pt.fcu, decl) && !raw_args.is_empty() {
                let mut w_arg: Option<TermId> = None;
                let mut s_arg: Option<TermId> = None;
                let mut simple = true;
                for arg in raw_args {
                    match *arg {
                        RawTypeArg::Positional(t, _) => {
                            if w_arg.is_none() {
                                w_arg = Some(t);
                            } else {
                                simple = false;
                            }
                        }
                        RawTypeArg::Named(sym, t, _) => match pool.sym_str(sym) {
                            "width" if w_arg.is_none() => w_arg = Some(t),
                            "signed" if s_arg.is_none() => s_arg = Some(t),
                            _ => simple = false,
                        },
                        RawTypeArg::Expand(_, _) => simple = false,
                    }
                }
                let (w_arg, s_arg) = if simple && let Some(w) = w_arg {
                    (w, s_arg.unwrap_or(TermId::VAL_FALSE))
                } else {
                    let sig = *pt.ensure_decl_sig(decl, exec)?;
                    let params = fcu_tyres::decode_param_decls(pool, sig.type_params);
                    let bound = bind_type_inputs_with_scope(
                        exec,
                        pt,
                        &params,
                        raw_args,
                        scope,
                        file,
                        app_span,
                        pool.sym_str(meta.name),
                        meta.kind,
                    )?;
                    (
                        bound.first().copied().unwrap_or(TermId::ANY_TYPE),
                        bound.get(1).copied().unwrap_or(TermId::VAL_FALSE),
                    )
                };
                if let (TermData::ValInt(big), TermData::ValBool(is_signed)) =
                    (pool.view(w_arg), pool.view(s_arg))
                {
                    if let Some(w) = big.to_i32()
                        && w > 0
                        && w <= u8::MAX as i32
                        && let Some(prim) = Primitive::fixed_integer(is_signed, w as u8)
                    {
                        return Ok(pool.intern_term(tid, &TermKey::Primitive(prim)));
                    }
                    return Err(sig_error(
                        pt.fcu,
                        pt.active_unit,
                        file,
                        app_span,
                        format!("invalid ArbitraryWidthInteger width `{big:?}`"),
                    ));
                }
                if w_arg != TermId::ANY_TYPE && s_arg != TermId::ANY_TYPE {
                    return Ok(pool.intern_term(
                        tid,
                        &TermKey::NormalForm {
                            head: decl,
                            sort: Sort::Type,
                            args: &[w_arg, s_arg],
                        },
                    ));
                }
                return Ok(TermId::ANY_TYPE);
            }
            let alias = pt.ensure_alias_def(decl, exec)?;
            let substituted = if !has_explicit_app && raw_args.is_empty() {
                alias.target_ty
            } else {
                let sig = *pt.ensure_decl_sig(decl, exec)?;
                let params = fcu_tyres::decode_param_decls(pool, sig.type_params);
                let bound = bind_type_inputs_with_scope(
                    exec,
                    pt,
                    &params,
                    raw_args,
                    scope,
                    file,
                    app_span,
                    pool.sym_str(meta.name),
                    meta.kind,
                )?;
                for (i, param) in params.iter().enumerate() {
                    let domain = semantic_pool::subst_term(pool, tid, param.domain, 0, &bound[..i]);
                    if param.sort != Sort::Runtime {
                        validate_term_matches_domain(
                            pt,
                            file,
                            app_span,
                            pt.active_unit,
                            bound[i],
                            domain,
                        )?;
                    } else if matches!(pool.view(bound[i]), TermData::RuntimeGlobal(_)) {
                        let pname = param
                            .name
                            .get()
                            .map(|s| pool.sym_str(s).to_string())
                            .unwrap_or_else(|| format!("#{i}"));
                        check_global_quote(exec, pt, bound[i], domain, &pname).map_err(|msg| {
                            ElabError::Failed(pt.fcu.diags.emit(
                                pt.active_unit,
                                file,
                                app_span,
                                Severity::Error,
                                Some(2202),
                                msg,
                            ))
                        })?;
                    }
                }
                if !sig.capabilities.is_empty() && bound.len() == params.len() {
                    for cap in fcu_tyres::decode_clauses(pool, sig.capabilities) {
                        let sub = subst_clause_item(pool, tid, &cap, &bound);
                        if clause_item_is_determined(pool, &sub) {
                            let sl = encode_clauses(pool, tid, std::slice::from_ref(&sub));
                            check_nominal_formation(exec, pt, sl, &[]).map_err(|msg| {
                                ElabError::Failed(pt.fcu.diags.emit(
                                    pt.active_unit,
                                    file,
                                    app_span,
                                    Severity::Error,
                                    Some(2237),
                                    msg,
                                ))
                            })?;
                        }
                    }
                }
                semantic_pool::subst_term(pool, tid, alias.target_ty, 0, &bound)
            };
            Ok(normalize_deferred_error_result(exec, pt, substituted))
        }
        DeclKind::NormalFormHead => {
            // Normal-form head NEVER unfolds (`AGENTS.md` §5: `Identity<T> != T`)!
            if !has_explicit_app && raw_args.is_empty() {
                return Ok(pool.intern_term(
                    tid,
                    &TermKey::NormalForm {
                        head: decl,
                        sort: Sort::Type,
                        args: &[],
                    },
                ));
            }
            bind_and_canonicalize_nf_args(exec, pt, decl, raw_args, file, app_span)
        }
        DeclKind::Struct
        | DeclKind::Enum
        | DeclKind::Union
        | DeclKind::Newtype
        | DeclKind::SyntheticStruct
        | DeclKind::SyntheticEnum => {
            let mut full_args: SmallVec<[TermId; 8]> = SmallVec::from_slice(args);
            let sig_unit = AnalUnit::decl_sig(decl);
            let sig_in_progress = pt.active_unit == sig_unit
                || pt.fcu.units.lookup(sig_unit).is_some_and(|idx| {
                    matches!(
                        pt.fcu.units.slot(idx).load_decoded(),
                        fcu::DecodedState::InProgress { owner_tid, .. } if owner_tid == tid
                    )
                });
            if !sig_in_progress {
                if let Ok(sig_data) = pt.ensure_decl_sig(decl, exec).copied() {
                    let tparams = fcu_tyres::decode_param_decls(pool, sig_data.type_params);
                    // An explicit application (including <>) must bind every
                    // required input. A bare head can still await inference.
                    if has_explicit_app {
                        full_args = bind_type_inputs_with_scope(
                            exec,
                            pt,
                            &tparams,
                            raw_args,
                            scope,
                            file,
                            app_span,
                            pool.sym_str(meta.name),
                            meta.kind,
                        )?;
                    }
                    if full_args.len() < tparams.len() {
                        for pd in &tparams[full_args.len()..] {
                            if pd.default_val != TermId::ANY_TYPE {
                                let def_term = semantic_pool::subst_term(
                                    pool,
                                    tid,
                                    pd.default_val,
                                    0,
                                    &full_args,
                                );
                                let def_term =
                                    if matches!(pool.view(def_term), TermData::ComptimeCall { .. })
                                    {
                                        eval_deferred_default_term(
                                            exec, pt, def_term, file, app_span,
                                        )?
                                    } else {
                                        def_term
                                    };
                                full_args.push(def_term);
                            } else {
                                break;
                            }
                        }
                    }
                    let active_file = pt
                        .fcu
                        .decls
                        .meta(DeclId(pt.active_unit.id))
                        .map_or(fcu::FileId(0), |m| m.file);
                    let mut hole_idx = 0u16;
                    for (i, pd) in tparams.iter().enumerate() {
                        if let Some(&arg) = full_args.get(i) {
                            if pd.sort != Sort::Runtime {
                                validate_term_matches_domain(
                                    pt,
                                    active_file,
                                    SourceSpan::DUMMY,
                                    pt.active_unit,
                                    arg,
                                    pd.domain,
                                )?;
                            } else if matches!(pool.view(arg), TermData::RuntimeGlobal(_)) {
                                let domain = semantic_pool::subst_term(
                                    pool,
                                    tid,
                                    pd.domain,
                                    0,
                                    &full_args[..i],
                                );
                                let pname = pd
                                    .name
                                    .get()
                                    .map(|s| pool.sym_str(s).to_string())
                                    .unwrap_or_else(|| format!("#{i}"));
                                check_global_quote(exec, pt, arg, domain, &pname).map_err(
                                    |msg| {
                                        ElabError::Failed(pt.fcu.diags.emit(
                                            pt.active_unit,
                                            file,
                                            app_span,
                                            Severity::Error,
                                            Some(2202),
                                            msg,
                                        ))
                                    },
                                )?;
                            }
                        }
                        if pd.sort == Sort::Runtime {
                            if let Some(arg) = full_args.get_mut(i) {
                                if *arg == TermId::ANY_TYPE {
                                    *arg = pool.intern_term(
                                        tid,
                                        &TermKey::Hole {
                                            index: hole_idx,
                                            sort: Sort::Runtime,
                                        },
                                    );
                                    hole_idx += 1;
                                }
                            }
                        }
                    }
                    for arg in &mut full_args {
                        *arg = normalize_deferred_error_result(exec, pt, *arg);
                    }
                    // Check every determined formation requirement even when another
                    // parameter carries a runtime Hole (e.g. `Vec<u8, .allocator = bad.ref>`).
                    let capabilities = sig_data.capabilities;
                    if !capabilities.is_empty() && full_args.len() == tparams.len() {
                        for cap in fcu_tyres::decode_clauses(pool, capabilities) {
                            let sub = subst_clause_item(pool, tid, &cap, &full_args);
                            if clause_item_is_determined(pool, &sub) {
                                let sl = encode_clauses(pool, tid, std::slice::from_ref(&sub));
                                check_nominal_formation(exec, pt, sl, &[]).map_err(|msg| {
                                    ElabError::Failed(pt.fcu.diags.emit(
                                        pt.active_unit,
                                        file,
                                        app_span,
                                        Severity::Error,
                                        Some(2237),
                                        msg,
                                    ))
                                })?;
                            }
                        }
                    }
                }
            }
            Ok(pool.intern_term(
                tid,
                &TermKey::Nominal {
                    decl,
                    args: &full_args,
                },
            ))
        }
        DeclKind::Trait => Ok(pool.intern_term(
            tid,
            &TermKey::TraitObject {
                interface: decl,
                args,
            },
        )),
        DeclKind::Const => {
            // A `const` holding a normal-form / pure comptime type-level callable
            // (e.g. `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;`,
            // `Array`, `List`, or any user normal-form type constructor) preserves its unexpanded
            // `NormalForm` head when applied to type arguments (`AGENTS.md` §5), including 0-arg `Tuple<>`!
            if let Ok(sig) = pt.ensure_decl_sig(decl, exec) {
                let mut inner_sig = sig.sig;
                for _ in 0..4 {
                    match pool.view(inner_sig) {
                        TermData::PureFunction(i)
                        | TermData::UnsafeFunction(i)
                        | TermData::ComptimeFunction(i)
                        | TermData::AbiFunction { inner: i, .. } => inner_sig = i,
                        _ => break,
                    }
                }
                let is_nf_head =
                    matches!(pool.view(inner_sig), TermData::NormalFormFunction { .. });
                let is_callable =
                    is_nf_head || matches!(pool.view(inner_sig), TermData::Function { .. });
                if is_nf_head {
                    if !has_explicit_app && raw_args.is_empty() {
                        return Ok(pool.intern_term(
                            tid,
                            &TermKey::NormalForm {
                                head: decl,
                                sort: Sort::Type,
                                args: &[],
                            },
                        ));
                    }
                    return bind_and_canonicalize_nf_args(exec, pt, decl, raw_args, file, app_span);
                }
                if !args.is_empty() && is_callable {
                    return Ok(pool.intern_term(
                        tid,
                        &TermKey::NormalForm {
                            head: decl,
                            sort: Sort::Type,
                            args,
                        },
                    ));
                }
            }
            let cv = pt.ensure_const_val(decl, exec)?;
            Ok(cv.val)
        }
        DeclKind::Function | DeclKind::Method if meta.flags.contains(DeclFlags::IS_COMPTIME) => {
            // Never evaluate a comptime function on un-evaluable `DomainMarker(Any)` or symbolic
            // `Bound`/`Rigid` parameters; preserve a residual `ComptimeCall` for later instantiation.
            let has_any = args.iter().any(|&a| term_contains_any_marker(pool, a, 0));
            if has_any {
                return Ok(TermId::ANY_TYPE);
            }
            // A sibling trait method needs an implementation even if its
            // explicit arguments are closed. Preserve the member identity
            // until signature conformance supplies that implementation.
            let pending_member = meta.kind == DeclKind::Method
                && meta.parent.get().is_some_and(|parent| {
                    pt.fcu
                        .decls
                        .meta(parent)
                        .is_some_and(|p| p.kind == DeclKind::Trait)
                });
            let has_symbolic = args.iter().any(|&a| term_contains_symbolic(pool, a, 0));
            let defer_call = scope.is_some_and(|s| s.defer_default_calls);
            if pending_member || has_symbolic || defer_call {
                let fn_ret_ty = pt
                    .ensure_decl_sig(decl, exec)
                    .ok()
                    .map(|s| extract_fn_ret_ty(pool, s.sig))
                    .unwrap_or(TermId::TYPE);
                return Ok(pool.intern_term(
                    tid,
                    &TermKey::ComptimeCall {
                        decl,
                        ty: fn_ret_ty,
                        type_args: &[],
                        args,
                    },
                ));
            }
            if let Some(v) = try_eval_mounted_allocator_error_row(pt, decl, args) {
                return Ok(v);
            }
            // Validate concrete arguments against the comptime function's declared parameter domains
            // (e.g. `Wrap(3)` where `pure comptime fn Wrap(T: Type) -> Type` must be rejected!).
            if let Ok(callee_sig) = pt.ensure_decl_sig(decl, exec).copied() {
                let mut inner = callee_sig.sig;
                for _ in 0..4 {
                    match pool.view(inner) {
                        TermData::PureFunction(i)
                        | TermData::UnsafeFunction(i)
                        | TermData::ComptimeFunction(i)
                        | TermData::AbiFunction { inner: i, .. }
                        | TermData::NormalFormFunction { inner: i, .. } => inner = i,
                        _ => break,
                    }
                }
                if let TermData::Function { params, .. } = pool.view(inner) {
                    if args.is_empty() && !params.is_empty() {
                        return Ok(pool.intern_term(tid, &TermKey::ValFunction { decl, args: &[] }));
                    }
                    let active_file = pt
                        .fcu
                        .decls
                        .meta(DeclId(pt.active_unit.id))
                        .map_or(fcu::FileId(0), |m| m.file);
                    for (i, p) in params.iter().enumerate() {
                        if let Some(&arg) = args.get(i) {
                            validate_call_input(
                                exec,
                                pt,
                                active_file,
                                SourceSpan::DUMMY,
                                arg,
                                p.ty,
                                i,
                            )?;
                        }
                    }
                }
            }
            // Direct `ComptimeVm` evaluation of type-computing comptime fn (ZERO `nir::Package`!)
            // If the callee has a variadic clause parameter (e.g. `where ...Ts: meta.List<Type>`),
            // pack the variadic tail arguments into an ordinary `meta.List` (`ValListConcat`).
            let variadic_clause_idx = pt
                .fcu
                .decls
                .expanded_clauses
                .get(decl.0)
                .and_then(|ec| {
                    ec.entries.iter().find_map(|e| match e {
                        fcu::ExpandedClauseEntry::Open {
                            open_index,
                            is_variadic: true,
                            ..
                        } => Some(*open_index as usize),
                        _ => None,
                    })
                })
                .or_else(|| {
                    exec.load_decl_hir(pt.fcu, decl).and_then(|(_, item)| {
                        if let OwnedItemKind::Fn(sig, _) = &item.kind {
                            sig.clause_params.iter().position(|cp| {
                                matches!(
                                    cp.kind,
                                    crate::hir_repr::OwnedClauseParamKind::Variadic(_)
                                )
                            })
                        } else {
                            None
                        }
                    })
                });
            let vm_args: SmallVec<[comptime_vm::VmVal; 8]> = if let Some(vidx) = variadic_clause_idx
            {
                let mut packed = SmallVec::<[comptime_vm::VmVal; 8]>::new();
                for &t in args.iter().take(vidx) {
                    packed.push(comptime_vm::VmVal::term(t));
                }
                let tail = if vidx <= args.len() {
                    &args[vidx..]
                } else {
                    &[]
                };
                let already_list = tail.len() == 1
                    && matches!(
                        pool.view(tail[0]),
                        TermData::ValListConcat { .. } | TermData::ValNominal { .. }
                    );
                let list_term = if already_list {
                    tail[0]
                } else {
                    pool.intern_term(
                        tid,
                        &TermKey::ValListConcat {
                            ty: TermId::ANY_TYPE,
                            parts: tail,
                        },
                    )
                };
                packed.push(comptime_vm::VmVal::term(list_term));
                packed
            } else {
                args.iter().map(|&t| comptime_vm::VmVal::term(t)).collect()
            };
            let evaluated = exec.eval_comptime_call(pt, decl, &vm_args)?;
            if let TermData::ValListConcat { ty, parts } = pt.fcu.pool.view(evaluated) {
                let ty_is_open_list = ty == TermId::ANY_TYPE
                    || term_contains_any_marker(&pt.fcu.pool, ty, 0)
                    || term_contains_symbolic(&pt.fcu.pool, ty, 0);
                if ty_is_open_list && let Ok(callee_sig) = pt.ensure_decl_sig(decl, exec).copied() {
                    let ret_ty = extract_fn_ret_ty(&pt.fcu.pool, callee_sig.sig);
                    if extract_list_elem_domain(pt, ret_ty).is_some_and(|ed| ed != TermId::ANY_TYPE)
                        && !term_contains_symbolic(&pt.fcu.pool, ret_ty, 0)
                    {
                        let parts_vec: SmallVec<[TermId; 8]> = parts.into_iter().collect();
                        return Ok(pt.fcu.pool.intern_term(
                            tid,
                            &TermKey::ValListConcat {
                                ty: ret_ty,
                                parts: &parts_vec,
                            },
                        ));
                    }
                }
            }
            Ok(evaluated)
        }
        _ => Ok(pool.intern_term(tid, &TermKey::Nominal { decl, args })),
    }
}

// A domain may survive substitution as an unnormalized projection.
// Only a projection rooted at Type denotes the corresponding marker.
fn is_type_var(pool: &semantic_pool::SemanticPool, term: TermId, name: &str) -> bool {
    fn base(pool: &semantic_pool::SemanticPool, term: TermId, name: &str) -> Option<TermId> {
        let TermData::FieldType { subject, field } = pool.view(term) else {
            return None;
        };
        let TermData::ValSymbol(sym) = pool.view(field) else {
            return None;
        };
        (pool.sym_str(sym) == name).then_some(subject)
    }
    base(pool, term, name).and_then(|t| base(pool, t, "vars")) == Some(TermId::TYPE)
}

fn is_closure_domain(pool: &semantic_pool::SemanticPool, term: TermId) -> bool {
    term == TermId::CLOSURE_CONTEXT_TYPE || is_type_var(pool, term, "Closure")
}

pub(crate) fn is_any_domain(pool: &semantic_pool::SemanticPool, term: TermId) -> bool {
    term == TermId::ANY_TYPE || is_type_var(pool, term, "Any")
}

pub(crate) fn check_global_quote(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    value: TermId,
    domain: TermId,
    name: &str,
) -> Result<(), String> {
    let pool = &pt.fcu.pool;
    if let TermData::RuntimeGlobal(gid) = pool.view(value) {
        let expected = match pool.view(domain) {
            TermData::Lift(inner) => inner,
            _ => domain,
        };
        if !is_any_domain(pool, expected) && !term_contains_symbolic(pool, expected, 0) {
            let actual = match pt.fcu.runtime_origins.origin(gid) {
                Some(fcu::GlobalRuntimeOrigin::ConstAddr { ty, .. }) => ty,
                Some(fcu::GlobalRuntimeOrigin::StaticAddr(d)) => {
                    let ty = pt
                        .ensure_decl_sig(d, exec)
                        .map_err(|_| "cannot load static type")?
                        .sig;
                    pool.intern_term(pt.tid, &TermKey::Pointer(ty))
                }
                Some(fcu::GlobalRuntimeOrigin::DefaultAllocator) => {
                    let d = pt
                        .fcu
                        .protocols
                        .default_allocator_decl
                        .ok_or("missing default allocator binding")?;
                    let ty = resolve_decl_as_type(exec, pt, d, &[])
                        .map_err(|_| "cannot resolve default allocator type")?;
                    pool.intern_term(pt.tid, &TermKey::Pointer(ty))
                }
                None => return Err(format!("unknown runtime origin for `{name}`")),
            };
            if actual != expected {
                let expected = crate::type_display::format_term(pt.fcu, expected);
                let actual = crate::type_display::format_term(pt.fcu, actual);
                return Err(format!(
                    "quoted argument `{name}` expects `{expected}`, found `{actual}`"
                ));
            }
        }
    }
    Ok(())
}

fn validate_call_input(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: fcu::FileId,
    span: SourceSpan,
    value: TermId,
    domain: TermId,
    index: usize,
) -> ElabResult<()> {
    if matches!(pt.fcu.pool.view(value), TermData::RuntimeGlobal(_))
        && !term_contains_symbolic(&pt.fcu.pool, domain, 0)
    {
        check_global_quote(exec, pt, value, domain, &format!("#{index}")).map_err(|msg| {
            ElabError::Failed(pt.fcu.diags.emit(
                pt.active_unit,
                file,
                span,
                Severity::Error,
                Some(2202),
                msg,
            ))
        })?;
    }
    validate_term_matches_domain(pt, file, span, pt.active_unit, value, domain)
}

/// Finish a nominal application only after the VM has evaluated every explicit
/// input. A declaration default is scoped over earlier formal slots, never the
/// enclosing function's binder or the order of argument evaluation.
pub(crate) fn form_nominal_type(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    inputs: &[fcu::NominalInput],
) -> Result<TermId, String> {
    use fcu::UnitExecutor;
    let sig = *pt
        .ensure_decl_sig(decl, exec)
        .map_err(|_| "cannot load nominal signature")?;
    let pool = &pt.fcu.pool;
    let params = fcu_tyres::decode_param_decls(pool, sig.type_params);
    let mut slots = smallvec::SmallVec::<[Option<fcu::NominalInput>; 8]>::new();
    slots.resize(params.len(), None);
    for &input in inputs {
        let slot = slots
            .get_mut(input.slot as usize)
            .ok_or("too many nominal arguments")?;
        if slot.replace(input).is_some() {
            return Err("duplicate nominal argument".into());
        }
    }
    let mut args = SmallVec::<[TermId; 8]>::with_capacity(params.len());
    for (param, supplied) in params.iter().zip(slots) {
        let name = param.name.get().map(|s| pool.sym_str(s)).unwrap_or("_");
        let domain = semantic_pool::subst_term(pool, pt.tid, param.domain, 0, &args);
        let domain = exec.normalize_term(pt, domain);
        let value = if let Some(input) = supplied {
            if param.sort != Sort::Runtime
                && !is_any_domain(pool, domain)
                && input.domain != domain
                && input.domain != TermId::ANY_TYPE
            {
                let expected = crate::type_display::format_term(pt.fcu, domain);
                let actual = crate::type_display::format_term(pt.fcu, input.domain);
                return Err(format!(
                    "argument `{name}` expects `{expected}`, found `{actual}`"
                ));
            }
            input.value
        } else {
            if param.default_val == TermId::ANY_TYPE {
                return Err(format!("missing required nominal argument `{name}`"));
            }
            let default = semantic_pool::subst_term(pool, pt.tid, param.default_val, 0, &args);
            let normalized = exec.normalize_term(pt, default);
            if matches!(pool.view(normalized), TermData::ComptimeCall { .. }) {
                return Err(format!("cannot evaluate default for `{name}`"));
            }
            normalized
        };
        if pool.sort(value) != param.sort {
            return Err(format!("invalid argument for nominal parameter `{name}`"));
        }
        if param.sort == Sort::Runtime {
            check_global_quote(exec, pt, value, domain, &name)?;
        } else {
            let file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
            validate_term_matches_domain(
                pt,
                file,
                SourceSpan::DUMMY,
                pt.active_unit,
                value,
                domain,
            )
            .map_err(|_| format!("argument outside the domain of `{name}`"))?;
        }
        args.push(value);
    }
    if !sig.capabilities.is_empty() {
        check_nominal_formation(exec, pt, sig.capabilities, &args)?;
    }
    Ok(pool.intern_term(pt.tid, &TermKey::Nominal { decl, args: &args }))
}

fn check_nominal_formation(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    capabilities: ExtraSlice,
    args: &[TermId],
) -> Result<(), String> {
    use fcu_tyres::{CapabilityEnv, CapabilityOutcome, ImplQueryContext, QueryPhase};
    let local = fcu_tyres::LocalImplOverlay::new();
    let named = fcu_tyres::MountedNamedImpls::new();
    let qctx = ImplQueryContext::new(&local, &named);
    let env = CapabilityEnv::new();
    let inputs: SmallVec<[_; 8]> = args
        .iter()
        .copied()
        .map(fcu::TypeRef::from_closed)
        .collect();
    let stack = fcu_ptc::LocalPtcStack::new();
    let mut world = fcu_ptc::FcuPtcWorld::new(pt.fcu);
    let mut oracle = fcu_tyres::FcuPtcAdapter::new(&stack, &mut world, pt.tid);
    let mut budget = fcu_tyres::Budget::default();
    for clause in fcu_tyres::decode_clauses(&pt.fcu.pool, capabilities) {
        if let ClauseItem::ComptimePred { expr, expected } = clause {
            let expr = semantic_pool::subst_term(&pt.fcu.pool, pt.tid, expr, 0, args);
            let result = fcu::UnitExecutor::normalize_term(exec, pt, expr);
            if !matches!(pt.fcu.pool.view(result), TermData::ValBool(b) if b == expected) {
                return Err("nominal formation predicate not satisfied".into());
            }
            continue;
        }
        // Match the existing concrete negative-bound check. Never treat a
        // blocked or exhausted lookup as evidence of absence.
        let positive;
        let (goal, negated) = match &clause {
            ClauseItem::NotTraitBound {
                subject,
                trait_id,
                trait_args,
            } => {
                positive = ClauseItem::TraitBound {
                    subject: *subject,
                    trait_id: *trait_id,
                    trait_args: trait_args.clone(),
                };
                (&positive, true)
            }
            other => (other, false),
        };
        let mut phase = QueryPhase::Runtime;
        let description = if let ClauseItem::TraitBound {
            trait_id, subject, ..
        } = goal
        {
            if fcu_tyres::is_comptime_trait(pt, *trait_id) {
                phase = QueryPhase::Comptime;
            }
            let name = pt
                .fcu
                .decls
                .meta(*trait_id)
                .map(|m| pt.fcu.pool.sym_str(m.name))
                .unwrap_or("_");
            let subject = semantic_pool::subst_term(&pt.fcu.pool, pt.tid, *subject, 0, args);
            let ty = crate::type_display::format_term(pt.fcu, subject);
            format!("trait bound `{ty} :- {name}`")
        } else {
            "nominal formation constraint".into()
        };
        let result = fcu_tyres::discharge_clauses(
            pt,
            Some(exec),
            &qctx,
            &env,
            std::slice::from_ref(goal),
            &inputs,
            phase,
            &[],
            &mut oracle,
            &mut budget,
        );
        match result {
            Ok(_) if !negated => {}
            Err(CapabilityOutcome::Unsatisfied) if negated => {}
            Err(CapabilityOutcome::Unsatisfied) => {
                return Err(format!("{description} not satisfied"));
            }
            Ok(_) => return Err(format!("negated {description} violated")),
            Err(CapabilityOutcome::Pending(_)) => {
                return Err(format!("unresolved trait obligation for {description}"));
            }
            Err(CapabilityOutcome::Ambiguous { .. }) => {
                return Err(format!("ambiguous trait implementation for {description}"));
            }
            Err(CapabilityOutcome::Cycle) => {
                return Err(format!("cyclic trait obligation for {description}"));
            }
            Err(CapabilityOutcome::BudgetExhausted) => {
                return Err(format!(
                    "trait resolution budget exhausted for {description}"
                ));
            }
            Err(CapabilityOutcome::ElabError(err)) => {
                return Err(format!("failed to elaborate {description}: {err:?}"));
            }
            Err(CapabilityOutcome::Satisfied(_)) => unreachable!(),
        }
    }
    Ok(())
}

pub(crate) fn term_contains_any_marker(
    pool: &semantic_pool::SemanticPool,
    t: TermId,
    depth: u32,
) -> bool {
    if depth > 16 {
        return false;
    }
    match pool.view(t) {
        TermData::DomainMarker(_) => true,
        TermData::Optional(inner)
        | TermData::Pointer(inner)
        | TermData::Lift(inner)
        | TermData::ComptimeFunction(inner)
        | TermData::PureFunction(inner)
        | TermData::UnsafeFunction(inner)
        | TermData::AbiFunction { inner, .. } => term_contains_any_marker(pool, inner, depth + 1),
        TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => args
            .into_iter()
            .any(|a| term_contains_any_marker(pool, a, depth + 1)),
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems
            .into_iter()
            .any(|a| term_contains_any_marker(pool, a, depth + 1)),
        TermData::ValNominal { fields, .. } => fields
            .into_iter()
            .any(|a| term_contains_any_marker(pool, a, depth + 1)),
        TermData::FieldType { subject, field } => {
            term_contains_any_marker(pool, subject, depth + 1)
                || term_contains_any_marker(pool, field, depth + 1)
        }
        TermData::AssociatedType { subject, args, .. } => {
            term_contains_any_marker(pool, subject, depth + 1)
                || args
                    .into_iter()
                    .any(|a| term_contains_any_marker(pool, a, depth + 1))
        }
        TermData::ValListConcat { parts, .. } => parts
            .into_iter()
            .any(|a| term_contains_any_marker(pool, a, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            term_contains_any_marker(pool, result, depth + 1)
                || errors
                    .into_iter()
                    .any(|e| term_contains_any_marker(pool, e, depth + 1))
        }
        TermData::DeferredErrorResult { errors, result } => {
            term_contains_any_marker(pool, errors, depth + 1)
                || term_contains_any_marker(pool, result, depth + 1)
        }
        TermData::ComptimeCall {
            type_args, args, ..
        } => {
            type_args
                .into_iter()
                .any(|a| term_contains_any_marker(pool, a, depth + 1))
                || args
                    .into_iter()
                    .any(|a| term_contains_any_marker(pool, a, depth + 1))
        }
        _ => false,
    }
}

pub(crate) fn term_contains_symbolic(
    pool: &semantic_pool::SemanticPool,
    t: TermId,
    depth: u32,
) -> bool {
    if depth > 16 {
        return false;
    }
    match pool.view(t) {
        TermData::Bound { .. } | TermData::Rigid { .. } => true,
        TermData::Optional(inner)
        | TermData::Pointer(inner)
        | TermData::Lift(inner)
        | TermData::ComptimeFunction(inner)
        | TermData::PureFunction(inner)
        | TermData::UnsafeFunction(inner)
        | TermData::AbiFunction { inner, .. } => term_contains_symbolic(pool, inner, depth + 1),
        TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => args
            .into_iter()
            .any(|a| term_contains_symbolic(pool, a, depth + 1)),
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems
            .into_iter()
            .any(|a| term_contains_symbolic(pool, a, depth + 1)),
        TermData::ValNominal { fields, .. } => fields
            .into_iter()
            .any(|a| term_contains_symbolic(pool, a, depth + 1)),
        TermData::FieldType { subject, field } => {
            term_contains_symbolic(pool, subject, depth + 1)
                || term_contains_symbolic(pool, field, depth + 1)
        }
        TermData::AssociatedType { subject, args, .. } => {
            term_contains_symbolic(pool, subject, depth + 1)
                || args
                    .into_iter()
                    .any(|a| term_contains_symbolic(pool, a, depth + 1))
        }
        TermData::ValListConcat { parts, .. } => parts
            .into_iter()
            .any(|a| term_contains_symbolic(pool, a, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            term_contains_symbolic(pool, result, depth + 1)
                || errors
                    .into_iter()
                    .any(|e| term_contains_symbolic(pool, e, depth + 1))
        }
        TermData::DeferredErrorResult { errors, result } => {
            term_contains_symbolic(pool, errors, depth + 1)
                || term_contains_symbolic(pool, result, depth + 1)
        }
        TermData::ComptimeCall {
            type_args, args, ..
        } => {
            type_args
                .into_iter()
                .any(|a| term_contains_symbolic(pool, a, depth + 1))
                || args
                    .into_iter()
                    .any(|a| term_contains_symbolic(pool, a, depth + 1))
        }
        _ => false,
    }
}

fn extract_fn_ret_ty(pool: &semantic_pool::SemanticPool, sig: TermId) -> TermId {
    function_result(pool, sig).unwrap_or(TermId::TYPE)
}

/// HIR classifies associated declarations by their parameters. The domain
/// distinguishes value initializers from type equations and constructors.
pub(crate) fn is_assoc_value(pool: &semantic_pool::SemanticPool, sig: TermId) -> bool {
    !matches!(sig, TermId::TYPE | TermId::ANY_TYPE)
        && function_result(pool, sig) != Some(TermId::TYPE)
}

fn function_result(pool: &semantic_pool::SemanticPool, mut sig: TermId) -> Option<TermId> {
    loop {
        match pool.view(sig) {
            TermData::ComptimeFunction(i)
            | TermData::PureFunction(i)
            | TermData::UnsafeFunction(i)
            | TermData::AbiFunction { inner: i, .. }
            | TermData::NormalFormFunction { inner: i, .. } => sig = i,
            TermData::Function { result, .. } => return Some(result),
            _ => return None,
        }
    }
}

/// Fast reduction for a mounted upstream `.flimg` allocator error-row selector
/// (`DecideAllocErr(allocator)` -> `[]` for `DefaultAllocator.default`, `[AllocErr]` otherwise)
/// so warm runs never try to interpret a bodiless mounted `.flimg` function in `ComptimeVm`.
fn try_eval_mounted_allocator_error_row(
    pt: &mut PerThread<'_>,
    decl: DeclId,
    args: &[TermId],
) -> Option<TermId> {
    let meta = pt.fcu.decls.meta(decl)?;
    pt.fcu.packages.mounted_flimg(meta.pkg)?;
    if args.len() != 1 {
        return None;
    }
    let a0 = args[0];
    let is_default_alloc = match pt.fcu.pool.view(a0) {
        TermData::RuntimeGlobal(gid) => matches!(
            pt.fcu.runtime_origins.origin(gid),
            Some(fcu::GlobalRuntimeOrigin::DefaultAllocator)
        ),
        _ => false,
    };
    if is_default_alloc {
        return Some(TermId::TY_EMPTY_TUPLE);
    }
    if matches!(
        pt.fcu.pool.view(a0),
        TermData::RuntimeGlobal(_)
            | TermData::Hole {
                sort: Sort::Runtime,
                ..
            }
    ) {
        let alloc_err_sym = pt.fcu.pool.intern_sym(pt.tid, "AllocErr");
        for raw in 0..pt.fcu.decls.decl_count() {
            let cand = DeclId(raw);
            if let Some(cm) = pt.fcu.decls.meta(cand) {
                if cm.pkg == meta.pkg && cm.name == alloc_err_sym {
                    return Some(pt.fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::Nominal {
                            decl: cand,
                            args: &[],
                        },
                    ));
                }
            }
        }
    }
    None
}

pub(crate) fn normalize_deferred_error_result(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    ty: TermId,
) -> TermId {
    normalize_error_result_rec(exec, pt, ty, 0)
}

pub(crate) fn normalize_error_result_rec(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    ty: TermId,
    depth: u32,
) -> TermId {
    normalize_error_result_with_self(exec, pt, ty, None, depth)
}

pub(crate) fn normalize_error_result_with_self(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    ty: TermId,
    self_ty: Option<TermId>,
    depth: u32,
) -> TermId {
    if depth > 8 {
        return ty;
    }
    match pt.fcu.pool.view(ty) {
        TermData::ErrorResult { errors, result } => {
            let norm_res = normalize_error_result_with_self(exec, pt, result, self_ty, depth + 1);
            let mut changed = norm_res != result;
            let mut norm_errs: SmallVec<[TermId; 4]> = SmallVec::with_capacity(errors.len());
            for e in errors {
                let ne = normalize_error_result_with_self(exec, pt, e, self_ty, depth + 1);
                if ne != e {
                    changed = true;
                }
                flatten_error_row_term(&pt.fcu.pool, ne, &mut norm_errs, 0);
            }
            if !changed {
                return ty;
            }
            pt.fcu.pool.intern_term(
                pt.tid,
                &TermKey::ErrorResult {
                    errors: &norm_errs,
                    result: norm_res,
                },
            )
        }
        TermData::DeferredErrorResult { errors, result } => {
            let norm_res = normalize_error_result_rec(exec, pt, result, depth + 1);
            if matches!(
                pt.fcu.pool.view(errors),
                TermData::ValListConcat { .. } | TermData::ValNominal { variant: None, .. }
            ) {
                let mut err_items: SmallVec<[TermId; 4]> = SmallVec::new();
                flatten_error_row_term(&pt.fcu.pool, errors, &mut err_items, 0);
                return pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::ErrorResult {
                        errors: &err_items,
                        result: norm_res,
                    },
                );
            }
            let TermData::ComptimeCall { decl, args, .. } = pt.fcu.pool.view(errors) else {
                if norm_res != result {
                    return pt.fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::DeferredErrorResult {
                            errors,
                            result: norm_res,
                        },
                    );
                }
                return ty;
            };
            let args_vec: SmallVec<[TermId; 8]> = args.into_iter().collect();
            let evaled = if let Some(v) = try_eval_mounted_allocator_error_row(pt, decl, &args_vec)
            {
                v
            } else {
                if args_vec.iter().any(|&a| {
                    term_contains_any_marker(&pt.fcu.pool, a, 0)
                        || term_contains_symbolic(&pt.fcu.pool, a, 0)
                }) {
                    if norm_res != result {
                        return pt.fcu.pool.intern_term(
                            pt.tid,
                            &TermKey::DeferredErrorResult {
                                errors,
                                result: norm_res,
                            },
                        );
                    }
                    return ty;
                }
                let vm_args: SmallVec<[comptime_vm::VmVal; 8]> = args_vec
                    .iter()
                    .map(|&t| comptime_vm::VmVal::term(t))
                    .collect();
                let Ok(v) = exec.eval_comptime_call(pt, decl, &vm_args) else {
                    return ty;
                };
                v
            };
            let mut err_items: SmallVec<[TermId; 4]> = SmallVec::new();
            flatten_error_row_term(&pt.fcu.pool, evaled, &mut err_items, 0);
            if err_items.is_empty() {
                return norm_res;
            }
            if let TermData::ErrorResult {
                errors: inner_errs,
                result: inner_res,
            } = pt.fcu.pool.view(norm_res)
            {
                for ie in inner_errs {
                    if !err_items.contains(&ie) {
                        err_items.push(ie);
                    }
                }
                return pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::ErrorResult {
                        errors: &err_items,
                        result: inner_res,
                    },
                );
            }
            pt.fcu.pool.intern_term(
                pt.tid,
                &TermKey::ErrorResult {
                    errors: &err_items,
                    result: norm_res,
                },
            )
        }
        // Comptime aggregates can contain associated types, including
        // when carried as arguments of normal forms in effect rows.
        TermData::ValRecord(_)
        | TermData::ValNominal { .. }
        | TermData::ValListConcat { .. } => {
            let pool = &pt.fcu.pool;
            semantic_pool::runtime_env::map_term_children(pool, pt.tid, ty, |child, _| {
                normalize_error_result_rec(exec, pt, child, depth + 1)
            })
        }
        TermData::Computation { effects, result } => {
            let norm_res = normalize_error_result_rec(exec, pt, result, depth + 1);
            let mut mapped = effects.clone();
            for op in &mut mapped {
                for arg in &mut op.args {
                    *arg = normalize_error_result_rec(exec, pt, *arg, depth + 1);
                }
            }
            if mapped == effects && norm_res == result {
                ty
            } else {
                pt.fcu
                    .pool
                    .instantiate_effect_row(pt.tid, &effects, &mapped, norm_res)
            }
        }
        TermData::Tuple(elems) => {
            let mut new_elems: SmallVec<[TermId; 8]> = SmallVec::with_capacity(elems.len());
            let mut changed = false;
            for e in elems {
                let ne = normalize_error_result_rec(exec, pt, e, depth + 1);
                if ne != e {
                    changed = true;
                }
                new_elems.push(ne);
            }
            if changed {
                pt.fcu.pool.intern_term(pt.tid, &TermKey::Tuple(&new_elems))
            } else {
                ty
            }
        }
        TermData::NormalForm { head, sort, args } => {
            let mut new_args: SmallVec<[TermId; 8]> = SmallVec::with_capacity(args.len());
            let mut changed = false;
            for a in args {
                let na = normalize_error_result_rec(exec, pt, a, depth + 1);
                if na != a {
                    changed = true;
                }
                new_args.push(na);
            }
            if is_builtin_bitvec_typealias(pt.fcu, head)
                && new_args.len() == 1
                && let TermData::ValInt(big) = pt.fcu.pool.view(new_args[0])
                && let Some(w) = big.to_i32()
                && w >= 0
            {
                return pt
                    .fcu
                    .pool
                    .intern_term(pt.tid, &TermKey::Primitive(Primitive::BitVec(w as u32)));
            }
            if is_builtin_arb_int_typealias(pt.fcu, head)
                && new_args.len() == 2
                && let (TermData::ValInt(big), TermData::ValBool(is_signed)) =
                    (pt.fcu.pool.view(new_args[0]), pt.fcu.pool.view(new_args[1]))
                && let Some(w) = big.to_i32()
                && w > 0
                && w <= u8::MAX as i32
                && let Some(prim) = Primitive::fixed_integer(is_signed, w as u8)
            {
                return pt.fcu.pool.intern_term(pt.tid, &TermKey::Primitive(prim));
            }
            if changed {
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::NormalForm {
                        head,
                        sort,
                        args: &new_args,
                    },
                )
            } else {
                ty
            }
        }
        TermData::Optional(inner) => {
            let ni = normalize_error_result_with_self(exec, pt, inner, self_ty, depth + 1);
            if ni != inner {
                pt.fcu.pool.intern_term(pt.tid, &TermKey::Optional(ni))
            } else {
                ty
            }
        }
        TermData::Pointer(inner) => {
            let ni = normalize_error_result_with_self(exec, pt, inner, self_ty, depth + 1);
            if ni != inner {
                pt.fcu.pool.intern_term(pt.tid, &TermKey::Pointer(ni))
            } else {
                ty
            }
        }
        TermData::ComptimeFunction(inner) => {
            let ni = normalize_error_result_with_self(exec, pt, inner, self_ty, depth + 1);
            if ni != inner {
                pt.fcu
                    .pool
                    .intern_term(pt.tid, &TermKey::ComptimeFunction(ni))
            } else {
                ty
            }
        }
        TermData::UnsafeFunction(inner) => {
            let ni = normalize_error_result_with_self(exec, pt, inner, self_ty, depth + 1);
            if ni != inner {
                pt.fcu
                    .pool
                    .intern_term(pt.tid, &TermKey::UnsafeFunction(ni))
            } else {
                ty
            }
        }
        TermData::PureFunction(inner) => {
            let ni = normalize_error_result_with_self(exec, pt, inner, self_ty, depth + 1);
            if ni != inner {
                pt.fcu.pool.intern_term(pt.tid, &TermKey::PureFunction(ni))
            } else {
                ty
            }
        }
        TermData::AbiFunction {
            abi,
            variadic,
            inner,
        } => {
            let ni = normalize_error_result_with_self(exec, pt, inner, self_ty, depth + 1);
            if ni != inner {
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::AbiFunction {
                        abi,
                        variadic,
                        inner: ni,
                    },
                )
            } else {
                ty
            }
        }
        TermData::NormalFormFunction {
            inner,
            collector_index,
        } => {
            let ni = normalize_error_result_with_self(exec, pt, inner, self_ty, depth + 1);
            if ni != inner {
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::NormalFormFunction {
                        inner: ni,
                        collector_index,
                    },
                )
            } else {
                ty
            }
        }
        TermData::Function { params, result } => {
            let mut new_params: SmallVec<[ParamSpec; 8]> = SmallVec::with_capacity(params.len());
            let mut changed = false;
            for p in params {
                let np = normalize_error_result_with_self(exec, pt, p.ty, self_ty, depth + 1);
                if np != p.ty {
                    changed = true;
                }
                new_params.push(ParamSpec {
                    ty: np,
                    sort: p.sort,
                });
            }
            let nr = normalize_error_result_with_self(exec, pt, result, self_ty, depth + 1);
            if nr != result {
                changed = true;
            }
            if changed {
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::Function {
                        params: &new_params,
                        result: nr,
                    },
                )
            } else {
                ty
            }
        }
        TermData::ContextualClosure { context, signature } => {
            let nc = normalize_error_result_with_self(exec, pt, context, self_ty, depth + 1);
            let ns = normalize_error_result_with_self(exec, pt, signature, self_ty, depth + 1);
            if nc != context || ns != signature {
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::ContextualClosure {
                        context: nc,
                        signature: ns,
                    },
                )
            } else {
                ty
            }
        }
        TermData::Closure {
            environment,
            signature,
        } => {
            let mut new_env: SmallVec<[TermId; 4]> = SmallVec::with_capacity(environment.len());
            let mut changed = false;
            for e in environment {
                let ne = normalize_error_result_with_self(exec, pt, e, self_ty, depth + 1);
                if ne != e {
                    changed = true;
                }
                new_env.push(ne);
            }
            let ns = normalize_error_result_with_self(exec, pt, signature, self_ty, depth + 1);
            if ns != signature {
                changed = true;
            }
            if changed {
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::Closure {
                        environment: &new_env,
                        signature: ns,
                    },
                )
            } else {
                ty
            }
        }
        TermData::Record(entries) => {
            let mut new_entries: SmallVec<[(fcu::SymId, TermId); 8]> =
                SmallVec::with_capacity(entries.len());
            let mut changed = false;
            for (k, v) in entries {
                let nv = normalize_error_result_with_self(exec, pt, v, self_ty, depth + 1);
                if nv != v {
                    changed = true;
                }
                new_entries.push((k, nv));
            }
            if changed {
                pt.fcu
                    .pool
                    .intern_term(pt.tid, &TermKey::Record(&new_entries))
            } else {
                ty
            }
        }
        TermData::CodeExpr { context, result } => {
            let norm_res = normalize_error_result_rec(exec, pt, result, depth + 1);
            let mut changed = norm_res != result;
            let mut new_ctx: SmallVec<[(fcu::SymId, TermId); 4]> =
                SmallVec::with_capacity(context.len());
            for (s, ct) in context {
                let nct = normalize_error_result_rec(exec, pt, ct, depth + 1);
                if nct != ct {
                    changed = true;
                }
                new_ctx.push((s, nct));
            }
            if changed {
                pt.fcu.pool.intern_code_expr(
                    pt.tid,
                    &new_ctx,
                    norm_res,
                    pt.fcu.pool.is_code_expr_unsafe(ty),
                )
            } else {
                ty
            }
        }
        TermData::CodePattern { subject, context } => {
            let norm_subj = normalize_error_result_rec(exec, pt, subject, depth + 1);
            let mut changed = norm_subj != subject;
            let mut new_ctx: SmallVec<[(fcu::SymId, TermId); 4]> =
                SmallVec::with_capacity(context.len());
            for (s, ct) in context {
                let nct = normalize_error_result_rec(exec, pt, ct, depth + 1);
                if nct != ct {
                    changed = true;
                }
                new_ctx.push((s, nct));
            }
            if changed {
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::CodePattern {
                        subject: norm_subj,
                        context: &new_ctx,
                    },
                )
            } else {
                ty
            }
        }
        TermData::Nominal { decl, args } => {
            let mut new_args: SmallVec<[TermId; 8]> = SmallVec::with_capacity(args.len());
            let mut changed = false;
            for a in args {
                let na = normalize_error_result_with_self(exec, pt, a, self_ty, depth + 1);
                if na != a {
                    changed = true;
                }
                new_args.push(na);
            }
            if !new_args.is_empty()
                && pt
                    .fcu
                    .decls
                    .meta(decl)
                    .is_some_and(|m| m.kind == DeclKind::AssocType)
                && let Ok(Some(reduced)) =
                    eval_assoc_type_closure_app(exec, pt, decl, &new_args, self_ty)
            {
                return normalize_error_result_with_self(exec, pt, reduced, self_ty, depth + 1);
            }
            if changed {
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::Nominal {
                        decl,
                        args: &new_args,
                    },
                )
            } else {
                ty
            }
        }
        TermData::AssociatedTypeCall {
            interface,
            member,
            subject,
            args,
            call_args,
        } => {
            let norm_subj = normalize_error_result_rec(exec, pt, subject, depth + 1);
            let mut norm_targs: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
            let mut changed = norm_subj != subject;
            for a in args {
                let na = normalize_error_result_rec(exec, pt, a, depth + 1);
                if na != a {
                    changed = true;
                }
                norm_targs.push(na);
            }
            let mut norm_cargs: SmallVec<[TermId; 4]> = SmallVec::with_capacity(call_args.len());
            for a in call_args {
                let na = normalize_error_result_rec(exec, pt, a, depth + 1);
                if na != a {
                    changed = true;
                }
                norm_cargs.push(na);
            }
            if !term_contains_any_marker(&pt.fcu.pool, norm_subj, 0)
                && fcu_tyres::type_head_key_of_term(&pt.fcu.pool, norm_subj).kind
                    != fcu::TypeHeadKind::Any
            {
                let target_assoc = pt
                    .fcu
                    .decls
                    .meta(member)
                    .map(|m| m.name)
                    .and_then(|member_name| {
                        let subj_inner = match pt.fcu.pool.view(norm_subj) {
                            TermData::Pointer(inner) => inner,
                            _ => norm_subj,
                        };
                        let head_key =
                            pt.fcu
                                .canonicalize_type_head(fcu_tyres::type_head_key_of_term(
                                    &pt.fcu.pool,
                                    subj_inner,
                                ));
                        let mut cands = pt.fcu.impl_index.lookup_bucket(interface, head_key);
                        cands.extend(pt.fcu.hir.syntactic_impl_candidates(interface, head_key));
                        if !term_contains_symbolic(&pt.fcu.pool, subj_inner, 0) {
                            for b in pt.fcu.impl_index.lookup_blankets(interface) {
                                if !cands.contains(&b) {
                                    cands.push(b);
                                }
                            }
                        }
                        for imp_decl in cands {
                            if pt.fcu.decls.is_negative_impl(imp_decl) {
                                continue;
                            }
                            let Ok(hdr) = pt.ensure_impl_header(imp_decl, exec).copied() else {
                                continue;
                            };
                            if fcu_tyres::is_impl_overridable_for_subject_driving(
                                pt,
                                Some(exec),
                                interface,
                                subj_inner,
                                imp_decl,
                            ) {
                                continue;
                            }
                            let mut matched = SmallVec::<[TermId; 8]>::new();
                            if !match_impl_subject_pattern_sigs(
                                pt.fcu,
                                pt.tid,
                                hdr.subject,
                                subj_inner,
                                &mut matched,
                            ) {
                                continue;
                            }
                            let clauses = fcu_tyres::decode_impl_clauses(&pt.fcu.pool, hdr.clauses);
                            if clauses.trait_args.len() != norm_targs.len()
                                || !clauses.trait_args.iter().zip(norm_targs.iter()).all(
                                    |(&pat, &arg)| {
                                        terms_equal_comptime_value(&pt.fcu.pool, pat, arg)
                                            || match_impl_subject_pattern_sigs(
                                                pt.fcu,
                                                pt.tid,
                                                pat,
                                                arg,
                                                &mut matched,
                                            )
                                    },
                                )
                            {
                                continue;
                            }
                            if !clauses.requirements.is_empty()
                                && !impl_requirements_satisfied_for_assoc(
                                    exec,
                                    pt,
                                    interface,
                                    &clauses.requirements,
                                    &matched,
                                    true,
                                )
                            {
                                continue;
                            }
                            for &raw_a in pt.fcu.pool.extra_slice(hdr.assoc_recipes) {
                                let ad = DeclId(raw_a);
                                if pt
                                    .fcu
                                    .decls
                                    .meta(ad)
                                    .is_some_and(|am| am.name == member_name)
                                {
                                    return Some(ad);
                                }
                            }
                        }
                        None
                    })
                    .unwrap_or(member);
                if let Ok(Some(reduced)) = eval_assoc_type_closure_app(
                    exec,
                    pt,
                    target_assoc,
                    &norm_cargs,
                    Some(norm_subj),
                ) {
                    return normalize_error_result_rec(exec, pt, reduced, depth + 1);
                }
            }
            if changed {
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::AssociatedTypeCall {
                        interface,
                        member,
                        subject: norm_subj,
                        args: &norm_targs,
                        call_args: &norm_cargs,
                    },
                )
            } else {
                ty
            }
        }
        TermData::ComptimeCall {
            decl,
            ty: call_ret_ty,
            type_args,
            args,
        } => {
            let mut changed = false;
            let mut ta_vec: SmallVec<[TermId; 4]> = SmallVec::with_capacity(type_args.len());
            for a in type_args {
                let na = normalize_error_result_rec(exec, pt, a, depth + 1);
                if na != a {
                    changed = true;
                }
                ta_vec.push(na);
            }
            let mut args_vec: SmallVec<[TermId; 8]> = SmallVec::with_capacity(args.len());
            for a in args {
                let na = normalize_error_result_rec(exec, pt, a, depth + 1);
                if na != a {
                    changed = true;
                }
                args_vec.push(na);
            }
            let has_open = ta_vec.iter().chain(args_vec.iter()).any(|&a| {
                a == TermId::ANY_TYPE
                    || term_contains_any_marker(&pt.fcu.pool, a, 0)
                    || term_contains_symbolic(&pt.fcu.pool, a, 0)
            });
            if has_open {
                if changed {
                    return pt.fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::ComptimeCall {
                            decl,
                            ty: call_ret_ty,
                            type_args: &ta_vec,
                            args: &args_vec,
                        },
                    );
                }
                return ty;
            }
            // Inherent `comptime fn` method call encoded with receiver in `type_args[0]`.
            if ta_vec.len() == 1
                && let Some(meta) = pt.fcu.decls.meta(decl).copied()
                && meta.kind == DeclKind::Method
                && meta.flags.contains(DeclFlags::IS_COMPTIME)
            {
                if let Some(val) =
                    eval_inherent_comptime_method_call(exec, pt, ta_vec[0], meta.name, &args_vec)
                {
                    return normalize_error_result_rec(exec, pt, val, depth + 1);
                }
            }
            resolve_decl_as_type(exec, pt, decl, &args_vec).unwrap_or(ty)
        }
        TermData::FieldType { .. } => normalize_field_at_depth(exec, pt, ty, depth),
        TermData::AssociatedType {
            interface,
            member,
            subject,
            args,
        } => {
            let norm_subj = normalize_error_result_rec(exec, pt, subject, depth + 1);
            let mut norm_args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
            for a in args {
                norm_args.push(normalize_error_result_rec(exec, pt, a, depth + 1));
            }
            normalize_associated_type_term(
                exec, pt, interface, member, norm_subj, &norm_args, depth,
            )
            .unwrap_or(ty)
        }
        TermData::ValTuple(elems) => {
            let items: SmallVec<[TermId; 4]> = elems.into_iter().collect();
            if let Some(&tag_term) = items.first()
                && let TermData::ValSymbol(tag_sym) = pt.fcu.pool.view(tag_term)
            {
                let tag_name = pt.fcu.pool.sym_str(tag_sym).to_string();
                match (tag_name.as_str(), items.len()) {
                    ("__flurry_pred_or", 3) => {
                        let nl = normalize_error_result_with_self(
                            exec,
                            pt,
                            items[1],
                            self_ty,
                            depth + 1,
                        );
                        if nl == TermId::VAL_TRUE {
                            return TermId::VAL_TRUE;
                        }
                        let nr = normalize_error_result_with_self(
                            exec,
                            pt,
                            items[2],
                            self_ty,
                            depth + 1,
                        );
                        if nr == TermId::VAL_TRUE {
                            return TermId::VAL_TRUE;
                        }
                        if nl == TermId::VAL_FALSE {
                            return nr;
                        }
                        if nr == TermId::VAL_FALSE {
                            return nl;
                        }
                        if nl != items[1] || nr != items[2] {
                            return pt
                                .fcu
                                .pool
                                .intern_term(pt.tid, &TermKey::ValTuple(&[tag_term, nl, nr]));
                        }
                    }
                    ("__flurry_pred_and", 3) => {
                        let nl = normalize_error_result_with_self(
                            exec,
                            pt,
                            items[1],
                            self_ty,
                            depth + 1,
                        );
                        if nl == TermId::VAL_FALSE {
                            return TermId::VAL_FALSE;
                        }
                        let nr = normalize_error_result_with_self(
                            exec,
                            pt,
                            items[2],
                            self_ty,
                            depth + 1,
                        );
                        if nr == TermId::VAL_FALSE {
                            return TermId::VAL_FALSE;
                        }
                        if nl == TermId::VAL_TRUE {
                            return nr;
                        }
                        if nr == TermId::VAL_TRUE {
                            return nl;
                        }
                        if nl != items[1] || nr != items[2] {
                            return pt
                                .fcu
                                .pool
                                .intern_term(pt.tid, &TermKey::ValTuple(&[tag_term, nl, nr]));
                        }
                    }
                    ("__flurry_pred_not", 2) => {
                        let ni = normalize_error_result_with_self(
                            exec,
                            pt,
                            items[1],
                            self_ty,
                            depth + 1,
                        );
                        if ni == TermId::VAL_TRUE {
                            return TermId::VAL_FALSE;
                        }
                        if ni == TermId::VAL_FALSE {
                            return TermId::VAL_TRUE;
                        }
                        if ni != items[1] {
                            return pt
                                .fcu
                                .pool
                                .intern_term(pt.tid, &TermKey::ValTuple(&[tag_term, ni]));
                        }
                    }
                    ("__flurry_pred_eq" | "__flurry_pred_ne", 3) => {
                        let is_eq = tag_name == "__flurry_pred_eq";
                        let nl = normalize_error_result_with_self(
                            exec,
                            pt,
                            items[1],
                            self_ty,
                            depth + 1,
                        );
                        let nr = normalize_error_result_with_self(
                            exec,
                            pt,
                            items[2],
                            self_ty,
                            depth + 1,
                        );
                        if nl != TermId::ANY_TYPE
                            && nr != TermId::ANY_TYPE
                            && !term_contains_any_marker(&pt.fcu.pool, nl, 0)
                            && !term_contains_any_marker(&pt.fcu.pool, nr, 0)
                        {
                            if terms_equal_comptime_value(&pt.fcu.pool, nl, nr) {
                                return if is_eq {
                                    TermId::VAL_TRUE
                                } else {
                                    TermId::VAL_FALSE
                                };
                            }
                            if crate::exprs::is_closed_concrete_term_rec(&pt.fcu.pool, nl, 0, false)
                                && crate::exprs::is_closed_concrete_term_rec(
                                    &pt.fcu.pool,
                                    nr,
                                    0,
                                    false,
                                )
                            {
                                return if !is_eq {
                                    TermId::VAL_TRUE
                                } else {
                                    TermId::VAL_FALSE
                                };
                            }
                        }
                        if nl != items[1] || nr != items[2] {
                            return pt
                                .fcu
                                .pool
                                .intern_term(pt.tid, &TermKey::ValTuple(&[tag_term, nl, nr]));
                        }
                    }
                    ("__flurry_pred_type_pred", 3) => {
                        let ns = normalize_error_result_with_self(
                            exec,
                            pt,
                            items[2],
                            self_ty,
                            depth + 1,
                        );
                        if let TermData::ValSymbol(psym) = pt.fcu.pool.view(items[1])
                            && let Some(actual) = pt
                                .fcu
                                .eval_builtin_type_predicate(pt.fcu.pool.sym_str(psym), ns)
                        {
                            return if actual {
                                TermId::VAL_TRUE
                            } else {
                                TermId::VAL_FALSE
                            };
                        }
                        if ns != items[2] {
                            return pt.fcu.pool.intern_term(
                                pt.tid,
                                &TermKey::ValTuple(&[tag_term, items[1], ns]),
                            );
                        }
                    }
                    _ => {}
                }
            }
            let pool = &pt.fcu.pool;
            semantic_pool::runtime_env::map_term_children(pool, pt.tid, ty, |child, _| {
                normalize_error_result_rec(exec, pt, child, depth + 1)
            })
        }
        _ => ty,
    }
}

fn terms_equal_comptime_value(pool: &semantic_pool::SemanticPool, a: TermId, b: TermId) -> bool {
    if a == b {
        return true;
    }
    match (pool.view(a), pool.view(b)) {
        (TermData::ValInt(ia), TermData::ValInt(ib)) => ia == ib,
        _ => false,
    }
}

fn flatten_list_like_term(
    pool: &semantic_pool::SemanticPool,
    t: TermId,
    out: &mut SmallVec<[TermId; 8]>,
    depth: u32,
) {
    if depth > 16 {
        out.push(t);
        return;
    }
    match pool.view(t) {
        TermData::ValListConcat { parts, .. } => {
            for p in parts {
                flatten_list_like_term(pool, p, out, depth + 1);
            }
        }
        TermData::ValNominal { fields, .. } => {
            for f in fields {
                flatten_list_like_term(pool, f, out, depth + 1);
            }
        }
        _ => out.push(t),
    }
}

pub(crate) fn extract_subject_clause_args(
    pool: &semantic_pool::SemanticPool,
    subj: TermId,
) -> SmallVec<[TermId; 8]> {
    match pool.view(subj) {
        TermData::Nominal { args, .. } => args.into_iter().collect(),
        TermData::Tuple(elems) => elems.into_iter().collect(),
        TermData::NormalForm { args, .. } => {
            let mut out = SmallVec::new();
            let raw: SmallVec<[TermId; 8]> = args.into_iter().collect();
            if raw.len() == 1
                && matches!(
                    pool.view(raw[0]),
                    TermData::ValListConcat { .. } | TermData::ValNominal { .. }
                )
            {
                flatten_list_like_term(pool, raw[0], &mut out, 0);
                return out;
            }
            out.extend_from_slice(&raw);
            out
        }
        _ => SmallVec::new(),
    }
}

// Defaults belong to the trait, so their lexical names and inputs come
// from its declaration. Evaluate only after an implementation is selected.
pub(crate) fn associated_type_default(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    member: DeclId,
    subject: TermId,
    args: &[TermId],
) -> Option<TermId> {
    let meta = pt.fcu.decls.meta(member)?;
    if meta.kind != DeclKind::AssocType {
        return None;
    }
    let interface = meta.parent.get()?;
    let (file, item) = exec.load_decl_hir(pt.fcu, member)?;
    let OwnedItemKind::Associated(a) = &item.kind else {
        return None;
    };
    let expr = a.default?;
    let OwnedItemKind::Trait(tr) = &file.items[*file.decl_to_item.get(&interface)? as usize].kind
    else {
        return None;
    };
    let header = pt.ensure_trait_header(interface, exec).ok()?.type_params;
    let params = fcu_tyres::decode_param_decls(&pt.fcu.pool, header);
    let mut scope = TypeEvalScope::new();
    scope.self_ty = Some(subject);
    let mut inputs = Vec::new();
    let (opens, fixeds) =
        collect_effective_clauses_for_decl(pt.fcu, interface, &tr.clause_params, &params, 0);
    for (i, (oc, pd)) in opens.iter().zip(params).enumerate() {
        let value = args.get(i).copied().unwrap_or_else(|| {
            semantic_pool::subst_term(&pt.fcu.pool, pt.tid, pd.default_val, 0, &inputs)
        });
        if value == TermId::ANY_TYPE {
            return None;
        }
        inputs.push(value);
        scope
            .params
            .push((oc.name.clone(), oc.def_id, value, pd.domain, pd.sort));
    }
    for fc in fixeds {
        let val = if inputs.is_empty() {
            fc.term
        } else {
            semantic_pool::subst_term(&pt.fcu.pool, pt.tid, fc.term, 0, &inputs)
        };
        let dom = if inputs.is_empty() {
            fc.domain
        } else {
            semantic_pool::subst_term(&pt.fcu.pool, pt.tid, fc.domain, 0, &inputs)
        };
        scope.params.push((fc.name, fc.def_id, val, dom, fc.sort));
    }
    if eval_type_expr(exec, pt, &file, a.ty, &scope).ok()? != TermId::TYPE {
        return None;
    }
    eval_type_expr(exec, pt, &file, expr, &scope).ok()
}

thread_local! {
    static ACTIVE_ASSOC_PROJECTIONS: std::cell::RefCell<SmallVec<[(TermId, DeclId, fcu::SymId); 8]>> =
        std::cell::RefCell::new(SmallVec::new());
}

struct AssocProjectionGuard;

impl AssocProjectionGuard {
    fn enter(key: (TermId, DeclId, fcu::SymId)) -> Option<Self> {
        ACTIVE_ASSOC_PROJECTIONS.with(|stack| {
            let mut s = stack.borrow_mut();
            if s.contains(&key) {
                None
            } else {
                s.push(key);
                Some(AssocProjectionGuard)
            }
        })
    }
}

impl Drop for AssocProjectionGuard {
    fn drop(&mut self) {
        ACTIVE_ASSOC_PROJECTIONS.with(|stack| {
            stack.borrow_mut().pop();
        });
    }
}

fn impl_requirements_satisfied_for_assoc(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    interface: DeclId,
    requirements: &[ClauseItem],
    effective_args: &[TermId],
    allow_symbolic_skip: bool,
) -> bool {
    if requirements.is_empty()
        || (allow_symbolic_skip
            && effective_args
                .iter()
                .any(|&arg| term_contains_symbolic(&pt.fcu.pool, arg, 0)))
    {
        return true;
    }
    let local = fcu_tyres::LocalImplOverlay::new();
    let named = fcu_tyres::MountedNamedImpls::new();
    let qctx = fcu_tyres::ImplQueryContext::new(&local, &named);
    let cap_env = fcu_tyres::CapabilityEnv::new();
    let subst_refs: SmallVec<[fcu::TypeRef; 8]> = effective_args
        .iter()
        .copied()
        .map(fcu::TypeRef::from_closed)
        .collect();
    let stack = fcu_ptc::LocalPtcStack::new();
    let mut world = fcu_ptc::FcuPtcWorld::new(pt.fcu);
    let mut oracle = fcu_tyres::FcuPtcAdapter::new(&stack, &mut world, pt.tid);
    let mut budget = fcu_tyres::Budget::default();
    let phase = if fcu_tyres::is_comptime_trait(pt, interface) {
        fcu_tyres::QueryPhase::Comptime
    } else {
        fcu_tyres::QueryPhase::Runtime
    };
    fcu_tyres::discharge_clauses(
        pt,
        Some(exec),
        &qctx,
        &cap_env,
        requirements,
        &subst_refs,
        phase,
        &[],
        &mut oracle,
        &mut budget,
    )
    .is_ok()
}

fn normalize_associated_type_term(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    interface: DeclId,
    member: DeclId,
    subject: TermId,
    trait_args: &[TermId],
    depth: u32,
) -> Option<TermId> {
    let member_name = pt.fcu.decls.meta(member)?.name;
    let subj_inner = match pt.fcu.pool.view(subject) {
        TermData::Pointer(inner) => inner,
        _ => subject,
    };
    let head_key = pt
        .fcu
        .canonicalize_type_head(fcu_tyres::type_head_key_of_term(&pt.fcu.pool, subj_inner));
    if head_key.kind == fcu::TypeHeadKind::Any {
        return None;
    }
    let Some(_cycle_guard) = AssocProjectionGuard::enter((subj_inner, interface, member_name))
    else {
        let err_file = pt
            .fcu
            .decls
            .meta(DeclId(pt.active_unit.id))
            .or_else(|| pt.fcu.decls.meta(member))
            .map_or(fcu::FileId(0), |m| m.file);
        let subj_s = crate::type_display::format_term(pt.fcu, subj_inner);
        let trait_s = pt
            .fcu
            .decls
            .meta(interface)
            .map(|m| pt.fcu.pool.sym_str(m.name))
            .unwrap_or("<trait>");
        let mem_s = pt.fcu.pool.sym_str(member_name);
        pt.fcu.diags.emit(
            pt.active_unit,
            err_file,
            SourceSpan::DUMMY,
            Severity::Error,
            Some(2268),
            format!("cyclic associated type projection `{subj_s}.as({trait_s}).{mem_s}`"),
        );
        return None;
    };
    let subj_args = extract_subject_clause_args(&pt.fcu.pool, subj_inner);
    let mut candidates = pt.fcu.impl_index.lookup_bucket(interface, head_key);
    candidates.extend(pt.fcu.hir.syntactic_impl_candidates(interface, head_key));
    candidates.sort();
    candidates.dedup();
    // Ensure headers and sort concrete-head candidates most-specific-first so specialized impls
    // (`Wrap<u64>`) always win over generic ones (`Wrap<T>`) regardless of declaration order.
    let mut scored: SmallVec<[(DeclId, (u32, u32)); 8]> = SmallVec::with_capacity(candidates.len());
    for impl_decl in candidates {
        if pt.fcu.decls.is_negative_impl(impl_decl) {
            continue;
        }
        if let Ok(hdr) = pt.ensure_impl_header(impl_decl, exec) {
            let score = fcu_tyres::term_specificity_score(&pt.fcu.pool, hdr.subject);
            scored.push((impl_decl, score));
        }
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut candidates: SmallVec<[DeclId; 8]> = scored.into_iter().map(|(d, _)| d).collect();
    // Append blanket impls AFTER concrete head candidates so specialized impls always win first.
    if !fcu_tyres::contains_symbolic_param(&pt.fcu.pool, subj_inner) {
        for b in pt.fcu.impl_index.lookup_blankets(interface) {
            if !pt.fcu.decls.is_negative_impl(b) && !candidates.contains(&b) {
                candidates.push(b);
            }
        }
    }
    for impl_decl in candidates {
        let Ok(hdr) = pt.ensure_impl_header(impl_decl, exec) else {
            continue;
        };
        if fcu_tyres::is_impl_overridable_for_subject_driving(
            pt,
            Some(exec),
            interface,
            subj_inner,
            impl_decl,
        ) {
            continue;
        }
        let mut matched_bindings: SmallVec<[TermId; 8]> = SmallVec::new();
        if !match_impl_subject_pattern_sigs(
            pt.fcu,
            pt.tid,
            hdr.subject,
            subj_inner,
            &mut matched_bindings,
        ) {
            continue;
        }
        // The header already binds named arguments and defaults in the impl's
        // Self scope. Match the entire relation with a single substitution.
        let clauses = fcu_tyres::decode_impl_clauses(&pt.fcu.pool, hdr.clauses);
        if clauses.trait_args.len() != trait_args.len()
            || !clauses
                .trait_args
                .iter()
                .zip(trait_args)
                .all(|(&pat, &arg)| {
                    terms_equal_comptime_value(&pt.fcu.pool, pat, arg)
                        || match_impl_subject_pattern_sigs(
                            pt.fcu,
                            pt.tid,
                            pat,
                            arg,
                            &mut matched_bindings,
                        )
                })
        {
            continue;
        }
        let effective_args: &[TermId] = if matched_bindings.is_empty() {
            &subj_args
        } else {
            &matched_bindings
        };
        if !clauses.requirements.is_empty()
            && !impl_requirements_satisfied_for_assoc(
                exec,
                pt,
                interface,
                &clauses.requirements,
                effective_args,
                true,
            )
        {
            continue;
        }
        let assoc_decls = fcu_tyres::decode_decl_slice(&pt.fcu.pool, hdr.assoc_recipes);
        if !assoc_decls
            .iter()
            .any(|&id| pt.fcu.decls.meta(id).is_some_and(|m| m.name == member_name))
        {
            let value = associated_type_default(exec, pt, member, subj_inner, trait_args)?;
            return Some(normalize_error_result_rec(exec, pt, value, depth + 1));
        }
        for a_decl in assoc_decls {
            if pt
                .fcu
                .decls
                .meta(a_decl)
                .is_some_and(|meta| meta.name == member_name)
            {
                if let Ok(recipe) = pt.ensure_trait_assoc(a_decl, exec) {
                    if let Some(mut val) = recipe.equation_term.get() {
                        if !effective_args.is_empty() {
                            val = semantic_pool::subst_term(
                                &pt.fcu.pool,
                                pt.tid,
                                val,
                                0,
                                effective_args,
                            );
                        }
                        if val != TermId::ANY_TYPE {
                            return Some(normalize_error_result_rec(exec, pt, val, depth + 1));
                        }
                    }
                }
            }
        }
    }
    None
}

/// Normalize a single error-row element (e.g., `Vec<u8, ...>.as(ByteWriter).Err` -> `AllocErr`
/// or `JsonRawSink.as(ByteWriter).Err` -> `AllocErr`) by projecting its associated type recipe
/// from any matching concrete impl!
pub(crate) fn normalize_assoc_field_type(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    elem: TermId,
) -> TermId {
    normalize_field_at_depth(exec, pt, elem, 0)
}

fn normalize_field_at_depth(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    elem: TermId,
    depth: u32,
) -> TermId {
    let TermData::FieldType { subject, field } = pt.fcu.pool.view(elem) else {
        return elem;
    };
    let TermData::ValSymbol(field_sym) = pt.fcu.pool.view(field) else {
        return elem;
    };
    let subject = normalize_error_result_rec(exec, pt, subject, depth + 1);
    let subj_inner = match pt.fcu.pool.view(subject) {
        TermData::Pointer(inner) => inner,
        _ => subject,
    };
    let head_key = pt
        .fcu
        .canonicalize_type_head(fcu_tyres::type_head_key_of_term(&pt.fcu.pool, subj_inner));
    if head_key.kind == fcu::TypeHeadKind::Any {
        return elem;
    }
    let subj_args = extract_subject_clause_args(&pt.fcu.pool, subj_inner);
    // Scan impls indexed on this concrete head key across exported traits.
    let mut mod_idx = 0u32;
    loop {
        let m = fcu::ModuleId(mod_idx);
        let is_root = pt.fcu.modules.is_pkg_root(m);
        if is_root {
            for trait_id in pt.fcu.modules.exported_traits(m) {
                let mut candidates = pt.fcu.impl_index.lookup_bucket(trait_id, head_key);
                candidates.extend(pt.fcu.hir.syntactic_impl_candidates(trait_id, head_key));
                candidates.sort();
                candidates.dedup();
                let mut scored: SmallVec<[(DeclId, (u32, u32)); 8]> =
                    SmallVec::with_capacity(candidates.len());
                for impl_decl in candidates {
                    if pt.fcu.decls.is_negative_impl(impl_decl) {
                        continue;
                    }
                    if let Ok(hdr) = pt.ensure_impl_header(impl_decl, exec) {
                        let score = fcu_tyres::term_specificity_score(&pt.fcu.pool, hdr.subject);
                        scored.push((impl_decl, score));
                    }
                }
                scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                for (impl_decl, _) in scored {
                    let Ok(hdr) = pt.ensure_impl_header(impl_decl, exec) else {
                        continue;
                    };
                    // Per Issue 0138 / `docs/traits/implementation-resolution.md:65`:
                    // never prematurely reduce `Self.Out` (`FieldType`) via a parameterized
                    // impl (`Wrap<T>`) that can be overridden by a more specific specialization
                    // (`Wrap<u64>`) when `subj_inner` still contains symbolic type params!
                    if fcu_tyres::is_impl_overridable_for_subject_driving(
                        pt,
                        Some(exec),
                        trait_id,
                        subj_inner,
                        impl_decl,
                    ) {
                        continue;
                    }
                    let mut matched_bindings: SmallVec<[TermId; 8]> = SmallVec::new();
                    if !match_impl_subject_pattern_sigs(
                        pt.fcu,
                        pt.tid,
                        hdr.subject,
                        subj_inner,
                        &mut matched_bindings,
                    ) {
                        continue;
                    }
                    let effective_args: &[TermId] = if matched_bindings.is_empty() {
                        &subj_args
                    } else {
                        &matched_bindings
                    };
                    let clauses = fcu_tyres::decode_impl_clauses(&pt.fcu.pool, hdr.clauses);
                    if !clauses.requirements.is_empty()
                        && !impl_requirements_satisfied_for_assoc(
                            exec,
                            pt,
                            trait_id,
                            &clauses.requirements,
                            effective_args,
                            true,
                        )
                    {
                        continue;
                    }
                    let Some(_cycle_guard) =
                        AssocProjectionGuard::enter((subj_inner, trait_id, field_sym))
                    else {
                        let err_file = pt
                            .fcu
                            .decls
                            .meta(DeclId(pt.active_unit.id))
                            .or_else(|| pt.fcu.decls.meta(impl_decl))
                            .map_or(fcu::FileId(0), |m| m.file);
                        let subj_s = crate::type_display::format_term(pt.fcu, subj_inner);
                        let trait_s = pt
                            .fcu
                            .decls
                            .meta(trait_id)
                            .map(|m| pt.fcu.pool.sym_str(m.name))
                            .unwrap_or("<trait>");
                        let mem_s = pt.fcu.pool.sym_str(field_sym);
                        pt.fcu.diags.emit(
                            pt.active_unit,
                            err_file,
                            SourceSpan::DUMMY,
                            Severity::Error,
                            Some(2268),
                            format!(
                                "cyclic associated type projection `{subj_s}.as({trait_s}).{mem_s}`"
                            ),
                        );
                        return elem;
                    };
                    let assoc_decls = fcu_tyres::decode_decl_slice(&pt.fcu.pool, hdr.assoc_recipes);
                    if !assoc_decls
                        .iter()
                        .any(|&id| pt.fcu.decls.meta(id).is_some_and(|m| m.name == field_sym))
                        && let Some(tr) = pt.fcu.decls.traits.get(trait_id.0)
                        && let Some(member) = fcu_tyres::decode_decl_slice(&pt.fcu.pool, tr.members)
                            .into_iter()
                            .find(|&id| {
                                pt.fcu.decls.meta(id).is_some_and(|m| {
                                    m.name == field_sym && m.kind == DeclKind::AssocType
                                })
                            })
                    {
                        let args: Vec<_> = clauses
                            .trait_args
                            .iter()
                            .map(|&t| {
                                semantic_pool::subst_term(
                                    &pt.fcu.pool,
                                    pt.tid,
                                    t,
                                    0,
                                    effective_args,
                                )
                            })
                            .collect();
                        if let Some(value) =
                            associated_type_default(exec, pt, member, subj_inner, &args)
                        {
                            return normalize_error_result_rec(exec, pt, value, depth + 1);
                        }
                    }
                    for a_decl in assoc_decls {
                        if pt
                            .fcu
                            .decls
                            .meta(a_decl)
                            .is_some_and(|meta| meta.name == field_sym)
                        {
                            if let Ok(recipe) = pt.ensure_trait_assoc(a_decl, exec) {
                                if let Some(mut val) = recipe.equation_term.get() {
                                    if !effective_args.is_empty() {
                                        val = semantic_pool::subst_term(
                                            &pt.fcu.pool,
                                            pt.tid,
                                            val,
                                            0,
                                            effective_args,
                                        );
                                    }
                                    if val != TermId::ANY_TYPE {
                                        return normalize_error_result_rec(
                                            exec,
                                            pt,
                                            val,
                                            depth + 1,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else if pt.fcu.modules.parent(m).is_none() {
            break;
        }
        mod_idx += 1;
    }
    // General fallback: resolve a 0-arg `IS_COMPTIME` inherent associated method on
    // `subj_inner` (e.g., `Tuple<f32, f32, u64>.arity()` -> `3usize`).
    if !term_contains_any_marker(&pt.fcu.pool, subj_inner, 0)
        && !term_contains_symbolic(&pt.fcu.pool, subj_inner, 0)
    {
        if let Some(val) = eval_inherent_comptime_method_call(exec, pt, subj_inner, field_sym, &[])
        {
            return normalize_error_result_rec(exec, pt, val, depth + 1);
        }
    }
    elem
}

/// Range syntax names the same builtin declaration in type and value contexts.
pub(crate) fn lookup_builtin_range_decl(
    fcu: &Fcu,
    tid: ThreadId,
    start: bool,
    end: bool,
    inclusive: bool,
) -> Option<DeclId> {
    let name = match (start, end, inclusive) {
        (true, true, false) => "Range",
        (true, true, true) => "RangeInclusive",
        (true, false, _) => "RangeFrom",
        (false, true, false) => "RangeTo",
        (false, true, true) => "RangeToInclusive",
        (false, false, _) => "RangeFull",
    };
    let sym = fcu.pool.intern_sym(tid, name);
    let (pkg, root) = fcu
        .packages
        .find_by_name(fcu.pool.intern_sym(tid, "builtin"))?;
    let matches_range = |&d: &DeclId| {
        fcu.decls
            .meta(d)
            .is_some_and(|m| m.pkg == pkg && m.name == sym && m.kind == DeclKind::Struct)
    };
    // The re-export may still be pending during cold builtin elaboration.
    fcu.modules
        .lookup_export(root, sym)
        .filter(matches_range)
        .or_else(|| (0..fcu.decls.decl_count()).map(DeclId).find(matches_range))
}

/// Lookup the `builtin.Tuple` declaration head (if loaded in the current `Fcu`).
pub(crate) fn lookup_builtin_tuple_decl(fcu: &Fcu, tid: ThreadId) -> Option<DeclId> {
    if let Some(d) = fcu.protocols.tuple_nf_decl {
        return Some(d);
    }
    let builtin_sym = fcu.pool.intern_sym(tid, "builtin");
    let tuple_sym = fcu.pool.intern_sym(tid, "Tuple");
    let (builtin_pkg, root_mod) = fcu.packages.find_by_name(builtin_sym)?;
    if let Some(d) = fcu.modules.lookup_export(root_mod, tuple_sym) {
        return Some(d);
    }
    // During cold from-source compilation before `ModuleExports(builtin)` runs, `pub use`
    // re-exports are not yet populated on `root_mod`; locate the `const Tuple` decl directly.
    for raw in 0..fcu.decls.decl_count() {
        let d = DeclId(raw);
        if let Some(m) = fcu.decls.meta(d)
            && m.pkg == builtin_pkg
            && m.name == tuple_sym
            && m.kind == DeclKind::Const
        {
            return Some(d);
        }
    }
    None
}

/// Lookup inherent members for `(head_key, method_sym)` across both `NormalForm(Tuple)` (warm
/// `.flimg` index) and `TypeHeadKind::Tuple` (syntactic cold-source index) so cold and warm
/// compilation produce identical candidate sets.
pub(crate) fn lookup_inherent_for_head(
    fcu: &Fcu,
    tid: ThreadId,
    head_key: fcu::TypeHeadKey,
    method_sym: semantic_pool::SymId,
) -> Vec<DeclId> {
    let mut cands = fcu.inherent_index.lookup(head_key, method_sym);
    if matches!(
        head_key.kind,
        fcu::TypeHeadKind::Tuple | fcu::TypeHeadKind::NormalForm
    ) && let Some(tuple_decl) = lookup_builtin_tuple_decl(fcu, tid)
    {
        let nf_head = fcu::TypeHeadKey::normal_form(tuple_decl);
        let tup_head = fcu::TypeHeadKey::new(fcu::TypeHeadKind::Tuple, 0);
        let alt_head = if head_key == nf_head {
            Some(tup_head)
        } else if head_key == tup_head {
            Some(nf_head)
        } else {
            None
        };
        if let Some(alt) = alt_head {
            for d in fcu.inherent_index.lookup(alt, method_sym) {
                if !cands.contains(&d) {
                    cands.push(d);
                }
            }
        }
    }
    cands
}

/// Match an impl subject pattern `pat` against concrete type `concrete`, supporting both
/// exact positional matching ([`match_impl_subject_pattern_sigs`]) and general variadic
/// `NormalForm` packing (e.g. `impl Tuple<.Es = Es>` matched against positional
/// `Tuple<f32, f32, u64>`, empty `Tuple<>`, or structural `(f32, f32, u64)`).
pub(crate) fn match_impl_subject_with_variadic(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    pat: TermId,
    concrete: TermId,
    bindings: &mut SmallVec<[TermId; 8]>,
) -> bool {
    // Check variadic `NormalForm` patterns first (e.g. `impl Tuple<.Es = Es>` where `Es` is a
    // variadic `meta.List<Type>` collector): even a 1-element positional application `Tuple<u64>`
    // must pack `[u64]` into a 1-element list rather than binding `Es = u64`!
    if let TermData::NormalForm {
        head: ph,
        args: pargs_iter,
        ..
    } = pt.fcu.pool.view(pat)
    {
        let pargs: SmallVec<[TermId; 4]> = pargs_iter.into_iter().collect();
        if pargs.len() == 1
            && let TermData::Bound {
                depth: 0,
                index: bidx,
                ..
            } = pt.fcu.pool.view(pargs[0])
        {
            let head_is_nf = pt.ensure_decl_sig(ph, exec).is_ok_and(|sig| {
                let mut inner = sig.sig;
                for _ in 0..4 {
                    match pt.fcu.pool.view(inner) {
                        TermData::PureFunction(i)
                        | TermData::UnsafeFunction(i)
                        | TermData::ComptimeFunction(i)
                        | TermData::AbiFunction { inner: i, .. } => inner = i,
                        TermData::NormalFormFunction { .. } => return true,
                        _ => break,
                    }
                }
                false
            });
            if head_is_nf {
                let cargs_opt: Option<SmallVec<[TermId; 8]>> = match pt.fcu.pool.view(concrete) {
                    TermData::NormalForm {
                        head: ch,
                        args: c_iter,
                        ..
                    } if ch == ph => Some(c_iter.into_iter().collect()),
                    TermData::Tuple(elems)
                        if lookup_builtin_tuple_decl(pt.fcu, pt.tid) == Some(ph) =>
                    {
                        Some(elems.into_iter().collect())
                    }
                    _ => None,
                };
                if let Some(cargs) = cargs_opt {
                    let already_list = cargs.len() == 1
                        && (matches!(
                            pt.fcu.pool.view(cargs[0]),
                            TermData::ValListConcat { .. } | TermData::ValNominal { .. }
                        ) || pt.fcu.pool.sort(cargs[0]) != Sort::Type);
                    let list_ty = extract_nf_head_sig(exec, pt, ph)
                        .and_then(|s| {
                            s.collector_index
                                .and_then(|ci| s.params.get(ci).map(|p| p.domain))
                        })
                        .unwrap_or(TermId::ANY_TYPE);
                    let list_term = if already_list {
                        cargs[0]
                    } else {
                        pt.fcu.pool.intern_term(
                            pt.tid,
                            &TermKey::ValListConcat {
                                ty: list_ty,
                                parts: &cargs,
                            },
                        )
                    };
                    let idx = bidx as usize;
                    if bindings.len() <= idx {
                        bindings.resize(idx + 1, TermId::ANY_TYPE);
                    }
                    bindings[idx] = list_term;
                    return true;
                }
            }
        }
    }
    match_impl_subject_pattern_sigs(pt.fcu, pt.tid, pat, concrete, bindings)
}

/// Evaluate an inherent or trait `IS_COMPTIME`/`IS_PURE` method on concrete type `subject_ty`
/// (e.g., `Tuple<f32, f32, u64>.arity()` -> `3usize`, `word.byte_length()`, or any user `comptime`/`pure` method).
pub(crate) fn eval_inherent_comptime_method_call(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    subject_ty: TermId,
    method_sym: semantic_pool::SymId,
    extra_args: &[TermId],
) -> Option<TermId> {
    let head_key = pt
        .fcu
        .canonicalize_type_head(fcu_tyres::type_head_key_of_term(&pt.fcu.pool, subject_ty));
    if head_key.kind == fcu::TypeHeadKind::Any {
        return None;
    }
    let try_eval_method =
        |pt: &mut PerThread<'_>, m_decl: DeclId, require_comptime: bool| -> Option<TermId> {
            let meta = pt.fcu.decls.meta(m_decl).copied()?;
            if !matches!(meta.kind, DeclKind::Function | DeclKind::Method) {
                return None;
            }
            if require_comptime {
                if !meta.flags.contains(DeclFlags::IS_COMPTIME) {
                    return None;
                }
            } else if !meta.flags.contains(DeclFlags::IS_COMPTIME)
                && !meta.flags.contains(DeclFlags::IS_PURE)
            {
                return None;
            }
            let impl_decl = meta.parent.get()?;
            // Check arity match before evaluating in ComptimeVm so a 0-arg `FieldType` probe never
            // invokes a parameterized `comptime fn` (e.g. `ElementType(index: usize)`) with 0 args.
            if let Ok(m_sig) = pt.ensure_decl_sig(m_decl, exec).copied() {
                let mut inner_sig = m_sig.sig;
                for _ in 0..4 {
                    match pt.fcu.pool.view(inner_sig) {
                        TermData::PureFunction(i)
                        | TermData::UnsafeFunction(i)
                        | TermData::ComptimeFunction(i)
                        | TermData::AbiFunction { inner: i, .. }
                        | TermData::NormalFormFunction { inner: i, .. } => inner_sig = i,
                        _ => break,
                    }
                }
                if let TermData::Function { params, .. } = pt.fcu.pool.view(inner_sig) {
                    if params.len() != extra_args.len() {
                        return None;
                    }
                }
            }
            let hdr = pt.ensure_impl_header(impl_decl, exec).copied().ok()?;
            let mut matched: SmallVec<[TermId; 8]> = SmallVec::new();
            if !match_impl_subject_with_variadic(exec, pt, hdr.subject, subject_ty, &mut matched) {
                return None;
            }
            if matched.iter().any(|&a| {
                a == TermId::ANY_TYPE
                    || term_contains_any_marker(&pt.fcu.pool, a, 0)
                    || term_contains_symbolic(&pt.fcu.pool, a, 0)
            }) {
                return None;
            }
            let vm_args: SmallVec<[comptime_vm::VmVal; 8]> = extra_args
                .iter()
                .map(|&t| comptime_vm::VmVal::term(t))
                .collect();
            if matched.is_empty() {
                if let Ok(val) = exec.eval_comptime_call(pt, m_decl, &vm_args) {
                    return Some(val);
                }
            } else if let Ok(Some(spec_body)) =
                exec.elaborate_specialized_fn_body(pt, m_decl, &matched, false)
            {
                if let Ok(val) = exec.eval_comptime_body(pt, m_decl, &spec_body, &vm_args) {
                    return Some(val);
                }
            }
            None
        };

    let candidates = lookup_inherent_for_head(pt.fcu, pt.tid, head_key, method_sym);
    for m_decl in &candidates {
        if let Some(val) = try_eval_method(pt, *m_decl, true) {
            return Some(val);
        }
    }
    // Resolve the source before executing a body. A failed computation
    // cannot trigger a second implementation from a different definition.
    let mut traits: SmallVec<[DeclId; 16]> = SmallVec::new();
    pt.fcu.modules.for_each_all_exported_trait(|t| {
        if !traits.contains(&t) {
            traits.push(t);
        }
    });
    let local = fcu_tyres::LocalImplOverlay::new();
    let named = fcu_tyres::MountedNamedImpls::new();
    let qctx = fcu_tyres::ImplQueryContext::new(&local, &named);
    let caps = fcu_tyres::CapabilityEnv::new();
    let bump = semantic_pool::BumpArena::new();
    let mut arena = semantic_pool::InferenceArena::new(&bump);
    let subject = arena.frozen(fcu::TypeRef::from_closed(subject_ty));
    let stack = fcu_ptc::LocalPtcStack::new();
    let mut world = fcu_ptc::FcuPtcWorld::new(pt.fcu);
    let mut oracle = fcu_tyres::FcuPtcAdapter::new(&stack, &mut world, pt.tid);
    let mut budget = fcu_tyres::Budget::default();
    for group in [true, false] {
        let mut winner = None;
        for &trait_id in &traits {
            if fcu_tyres::is_comptime_trait(pt, trait_id) != group {
                continue;
            }
            let Ok(header) = pt.ensure_trait_header(trait_id, exec).copied() else {
                continue;
            };
            let named_member = |m: &DeclId| {
                pt.fcu
                    .decls
                    .meta(*m)
                    .is_some_and(|meta| meta.name == method_sym)
            };
            if !fcu_tyres::decode_decl_slice(&pt.fcu.pool, header.members)
                .iter()
                .any(named_member)
            {
                continue;
            }
            let selected = match fcu_tyres::impl_select::select_member_impl_driving(
                pt,
                exec,
                &mut arena,
                &qctx,
                &caps,
                trait_id,
                subject,
                &[],
                fcu_tyres::QueryPhase::Comptime,
                &mut oracle,
                &mut budget,
            ) {
                fcu_tyres::ImplSelection::NotFound => continue,
                fcu_tyres::ImplSelection::Selected(selected) => selected,
                _ => return None,
            };
            if winner.is_some() {
                return None;
            }
            let hdr = *pt.ensure_impl_header(selected.impl_decl, exec).ok()?;
            let method = fcu_tyres::decode_decl_slice(&pt.fcu.pool, hdr.methods)
                .into_iter()
                .find(|m| {
                    pt.fcu
                        .decls
                        .meta(*m)
                        .is_some_and(|meta| meta.name == method_sym)
                })?;
            winner = Some(method);
        }
        if let Some(method) = winner {
            return try_eval_method(pt, method, true);
        }
    }
    None
}

pub(crate) fn match_impl_subject_pattern_sigs(
    fcu: &fcu::Fcu,
    tid: fcu::ThreadId,
    pat: TermId,
    concrete: TermId,
    bindings: &mut SmallVec<[TermId; 8]>,
) -> bool {
    let pool = &fcu.pool;
    if pat == concrete {
        return true;
    }
    match pool.view(pat) {
        TermData::Bound {
            depth: 0, index, ..
        } => {
            let idx = index as usize;
            if bindings.len() <= idx {
                bindings.resize(idx + 1, TermId::ANY_TYPE);
            }
            if bindings[idx] == TermId::ANY_TYPE || bindings[idx] == concrete {
                bindings[idx] = concrete;
                true
            } else {
                false
            }
        }
        TermData::Nominal {
            decl: pd,
            args: pargs,
        } => {
            let TermData::Nominal {
                decl: cd,
                args: cargs,
            } = pool.view(concrete)
            else {
                return false;
            };
            if pd != cd || pargs.len() != cargs.len() {
                return false;
            }
            pargs
                .into_iter()
                .zip(cargs.into_iter())
                .all(|(p, c)| match_impl_subject_pattern_sigs(fcu, tid, p, c, bindings))
        }
        TermData::NormalForm {
            head: ph,
            args: pargs,
            ..
        } => match pool.view(concrete) {
            TermData::NormalForm {
                head: ch,
                args: cargs,
                ..
            } => {
                if ph != ch || pargs.len() != cargs.len() {
                    return false;
                }
                pargs
                    .into_iter()
                    .zip(cargs.into_iter())
                    .all(|(p, c)| match_impl_subject_pattern_sigs(fcu, tid, p, c, bindings))
            }
            TermData::Primitive(Primitive::BitVec(w))
                if fcu.decls.is_builtin_bitvec(ph) && pargs.len() == 1 =>
            {
                let w_term = if let Ok(small) = i32::try_from(w) {
                    pool.intern_term(tid, &TermKey::ValIntI32(small))
                } else {
                    pool.intern_term(
                        tid,
                        &TermKey::ValIntBig {
                            negative: false,
                            limbs: &[w],
                        },
                    )
                };
                let pat_w = pargs.into_iter().next().unwrap();
                match_impl_subject_pattern_sigs(fcu, tid, pat_w, w_term, bindings)
            }
            _ => false,
        },
        TermData::Pointer(pi) => {
            let TermData::Pointer(ci) = pool.view(concrete) else {
                return false;
            };
            match_impl_subject_pattern_sigs(fcu, tid, pi, ci, bindings)
        }
        TermData::Optional(pi) => {
            let TermData::Optional(ci) = pool.view(concrete) else {
                return false;
            };
            match_impl_subject_pattern_sigs(fcu, tid, pi, ci, bindings)
        }
        TermData::Tuple(ps) => {
            let TermData::Tuple(cs) = pool.view(concrete) else {
                return false;
            };
            if ps.len() != cs.len() {
                return false;
            }
            ps.into_iter()
                .zip(cs.into_iter())
                .all(|(p, c)| match_impl_subject_pattern_sigs(fcu, tid, p, c, bindings))
        }
        TermData::ValListConcat { parts: ps, .. } => {
            let TermData::ValListConcat { parts: cs, .. } = pool.view(concrete) else {
                return false;
            };
            if ps.len() != cs.len() {
                return false;
            }
            ps.into_iter()
                .zip(cs.into_iter())
                .all(|(p, c)| match_impl_subject_pattern_sigs(fcu, tid, p, c, bindings))
        }
        _ => false,
    }
}

fn flatten_error_row_term(
    pool: &semantic_pool::SemanticPool,
    t: TermId,
    out: &mut SmallVec<[TermId; 4]>,
    depth: u32,
) {
    if depth > 16 || t == TermId::VOID || t == TermId::TY_EMPTY_TUPLE {
        return;
    }
    match pool.view(t) {
        TermData::Tuple(elems) | TermData::ValTuple(elems) => {
            for e in elems {
                flatten_error_row_term(pool, e, out, depth + 1);
            }
        }
        TermData::ValNominal { fields, .. } => {
            for e in fields {
                flatten_error_row_term(pool, e, out, depth + 1);
            }
        }
        TermData::ValListConcat { parts, .. } => {
            for p in parts {
                flatten_error_row_term(pool, p, out, depth + 1);
            }
        }
        _ => out.push(t),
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
                if let Some(d) = resolve_expr_to_decl(pt, file, it) {
                    if pt
                        .fcu
                        .decls
                        .meta(d)
                        .is_some_and(|m| matches!(m.kind, DeclKind::Effect | DeclKind::EffectOp))
                    {
                        return Err(sig_error(
                            pt.fcu,
                            pt.active_unit,
                            fcu::FileId(0),
                            file.expr(it).span,
                            "effect declaration cannot be used as an error type in an error row",
                        ));
                    }
                }
                let t = eval_type_expr(exec, pt, file, it, scope)?;
                if t != TermId::VOID {
                    out.push(t);
                }
            }
        }
        _ => {
            if let Some(d) = resolve_expr_to_decl(pt, file, expr_id) {
                if pt
                    .fcu
                    .decls
                    .meta(d)
                    .is_some_and(|m| matches!(m.kind, DeclKind::Effect | DeclKind::EffectOp))
                {
                    return Err(sig_error(
                        pt.fcu,
                        pt.active_unit,
                        fcu::FileId(0),
                        file.expr(expr_id).span,
                        "effect declaration cannot be used as an error type in an error row",
                    ));
                }
            }
            let t = eval_type_expr(exec, pt, file, expr_id, scope)?;
            flatten_error_row_term(&pt.fcu.pool, t, out, 0);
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
    let push_decl_with_args = |pt: &PerThread<'_>,
                               op_decl: DeclId,
                               args: SmallVec<[TermId; 2]>,
                               out: &mut SmallVec<[EffectOp; 4]>| {
        // An `effect enum` (`DeclKind::Effect`) in an effect row authorizes all of its
        // member operations (`DeclKind::EffectOp` with `parent == Some(op_decl)`).
        if pt
            .fcu
            .decls
            .meta(op_decl)
            .is_some_and(|m| m.kind == DeclKind::Effect)
        {
            let mut found_child = false;
            for idx in 0..pt.fcu.decls.decl_count() {
                let cd = DeclId(idx);
                if pt.fcu.decls.meta(cd).is_some_and(|m| {
                    m.parent.get() == Some(op_decl) && m.kind == DeclKind::EffectOp
                }) {
                    out.push(EffectOp {
                        decl: cd,
                        args: args.clone(),
                        layer: 0,
                    });
                    found_child = true;
                }
            }
            if found_child {
                return;
            }
        }
        out.push(EffectOp {
            decl: op_decl,
            args,
            layer: 0,
        });
    };

    match &file.expr(expr_id).kind {
        OwnedExprKind::List(items) | OwnedExprKind::Tuple(items) => {
            for &it in items {
                collect_effect_row_ops(exec, pt, file, it, scope, out)?;
            }
        }
        OwnedExprKind::NFApplication(head, nf_args) => {
            if let Some(op_decl) = resolve_expr_to_decl(pt, file, *head) {
                let mut args: SmallVec<[TermId; 2]> = SmallVec::new();
                for a in nf_args {
                    if let OwnedArg::Positional(ae)
                    | OwnedArg::Named(_, ae)
                    | OwnedArg::Property(_, ae) = a
                    {
                        args.push(eval_type_expr(exec, pt, file, *ae, scope)?);
                    }
                }
                push_decl_with_args(pt, op_decl, args, out);
            }
        }
        _ => {
            if let Some(op_decl) = resolve_expr_to_decl(pt, file, expr_id) {
                push_decl_with_args(pt, op_decl, SmallVec::new(), out);
            }
        }
    }
    Ok(())
}

fn eval_type_level_lit(
    pt: &PerThread<'_>,
    file: fcu::FileId,
    span: SourceSpan,
    lit: &OwnedLit,
) -> ElabResult<TermId> {
    let pool = &pt.fcu.pool;
    let tid = pt.tid;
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
            let (text, _) = crate::exprs::split_numeric_suffix(s);
            let digits = text
                .strip_prefix('-')
                .unwrap_or(text)
                .replace('_', "")
                .to_ascii_lowercase();
            let mut budget = comptime_runtime::Budget {
                steps: 1_000_000,
                max_limbs: 4096,
            };
            let value =
                comptime_runtime::Integer::parse_literal(&digits, &mut budget).map_err(|err| {
                    ElabError::Failed(pt.fcu.diags.emit(
                        pt.active_unit,
                        file,
                        span,
                        Severity::Error,
                        Some(2238),
                        format!("cannot evaluate integer literal: {err:?}"),
                    ))
                })?;
            pool.intern_term(
                tid,
                &TermKey::ValIntBig {
                    negative: text.starts_with('-'),
                    limbs: value.limbs(),
                },
            )
        }
        OwnedLit::Float(s) => {
            let (digits, suffix_ty) = crate::exprs::split_float_suffix(s);
            crate::exprs::intern_float_term_for_ty(
                pool,
                tid,
                digits,
                false,
                suffix_ty.unwrap_or(TermId::F64),
            )
            .unwrap_or(TermId::VAL_INT_0)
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
    let target_ty = if is_builtin_bitvec_typealias(pt.fcu, decl) && clause_params.len() == 1 {
        let b0 = pt.fcu.pool.intern_term(
            pt.tid,
            &TermKey::Bound {
                depth: 0,
                index: 0,
                sort: Sort::ComptimeValue,
            },
        );
        pt.fcu.pool.intern_term(
            pt.tid,
            &TermKey::NormalForm {
                head: decl,
                sort: Sort::Type,
                args: &[b0],
            },
        )
    } else if is_builtin_arb_int_typealias(pt.fcu, decl) && clause_params.len() == 2 {
        let b0 = pt.fcu.pool.intern_term(
            pt.tid,
            &TermKey::Bound {
                depth: 0,
                index: 0,
                sort: Sort::ComptimeValue,
            },
        );
        let b1 = pt.fcu.pool.intern_term(
            pt.tid,
            &TermKey::Bound {
                depth: 0,
                index: 1,
                sort: Sort::ComptimeValue,
            },
        );
        pt.fcu.pool.intern_term(
            pt.tid,
            &TermKey::NormalForm {
                head: decl,
                sort: Sort::Type,
                args: &[b0, b1],
            },
        )
    } else if clause_params.is_empty()
        && let OwnedExprKind::Application(head, args)
        | OwnedExprKind::ExtendedApplication(head, args)
        | OwnedExprKind::NFApplication(head, args) = &file.expr(*target).kind
        && resolve_expr_to_decl(pt, &file, *head)
            .is_some_and(|d| is_builtin_arb_int_typealias(pt.fcu, d))
        && let Some(prim) = crate::ingest::syntactic_arb_int_primitive(&file, args)
    {
        pt.fcu.pool.intern_term(pt.tid, &TermKey::Primitive(prim))
    } else {
        eval_type_expr(exec, pt, &file, *target, &scope)?
    };
    if target_ty != TermId::ANY_TYPE && pt.fcu.pool.sort(target_ty) != Sort::Type {
        let val_s = crate::type_display::format_term(pt.fcu, target_ty);
        return Err(sig_error(
            pt.fcu,
            AnalUnit::alias_def(decl),
            file.file_id,
            item.span,
            format!(
                "type alias `{}` expects a `Type`, got non-type value `{val_s}`",
                item.name
            ),
        ));
    }
    // A computed typealias may have only a provisional syntactic head at ingest.
    // Bind its explicit implementation members before readers see the alias.
    pt.fcu.inherent_index.bind_alias(
        decl,
        pt.fcu
            .canonicalize_type_head(fcu_tyres::type_head_key_of_term(&pt.fcu.pool, target_ty)),
    );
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

/// Protocol contracts constrain the members invoked by language syntax.
/// Only a closed anchor can enter this table. Other traits remain free to
/// choose the execution stage of each member separately.
fn protocol_methods(anchor: fcu::BuiltinAttrId) -> &'static [(&'static str, usize)] {
    use fcu::BuiltinAttrId::*;
    match anchor {
        LangListPatternView | LangComptimeListPatternView => &[
            ("list_pattern_view_get_len", 1),
            ("list_pattern_view_get_element", 2),
            ("list_pattern_view_rest", 2),
        ],
        LangListPatternViewEndless | LangComptimeListPatternViewEndless => &[
            ("list_pattern_view_get_element", 2),
            ("list_pattern_view_rest", 2),
        ],
        LangRangePatternView | LangComptimeRangePatternView => {
            &[("range_pattern_view_contains", 3)]
        }
        LangConcatPatternView | LangComptimeConcatPatternView => &[
            ("concat_pattern_view_strip_prefix", 2),
            ("concat_pattern_view_strip_suffix", 2),
        ],
        LangMapPatternView | LangComptimeMapPatternView => &[("map_pattern_view_get", 2)],
        LangStructPatternView | LangComptimeStructPatternView => &[("struct_pattern_view_get", 2)],
        LangVariantPatternView | LangComptimeVariantPatternView => &[
            ("variant_pattern_view_tag", 1),
            ("variant_pattern_view_payload", 2),
        ],
        LangLiteralInto | LangComptimeLiteralInto => &[("literal_into", 1)],
        LangVariadicCollector => &[("variadic_init", 0), ("variadic_collect", 2)],
        LangTryVariadicCollector => &[("try_variadic_init", 0), ("try_variadic_collect", 2)],
        LangExtendedVariadicCollector => &[
            ("extended_variadic_init", 0),
            ("extended_variadic_collect", 2),
        ],
        LangComptimeVariadicCollector => &[("variadic_collect", 1)],
        LangComptimeTryVariadicCollector => &[("try_variadic_collect", 1)],
        LangComptimeExtendedVariadicCollector => &[("extended_variadic_collect", 1)],
        LangEq | LangComptimeEq => &[("eq", 2)],
        LangOrd | LangComptimeOrd => &[("cmp", 2)],
        LangNeg | LangComptimeNeg => &[("neg", 1)],
        LangNot | LangComptimeNot => &[("invert", 1)],
        LangIndex | LangComptimeIndex => &[("index", 2)],
        LangSpaceApply => &[("space_apply", 2)],
        LangComptimeHash => &[("hash", 2)],
        _ => &[],
    }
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

    if let Some(anchor) = pt.fcu.decls.builtin_anchor(decl) {
        if pt.fcu.protocols.trait_decl(anchor) != Some(decl) {
            return Err(sig_error(
                pt.fcu,
                AnalUnit::trait_header(decl),
                file.file_id,
                item.span,
                format!(
                    "conflicting declarations for builtin protocol `{}`",
                    anchor.sym_name()
                ),
            ));
        }
        if anchor.is_comptime_trait() != tr.comptime_only {
            let kind = if anchor.is_comptime_trait() {
                "comptime trait"
            } else {
                "trait"
            };
            return Err(sig_error(
                pt.fcu,
                AnalUnit::trait_header(decl),
                file.file_id,
                item.span,
                format!(
                    "builtin protocol `{}` requires a `{kind}` declaration",
                    anchor.sym_name()
                ),
            ));
        }
        for &(name, arity) in protocol_methods(anchor) {
            let member = tr.items.iter().find_map(|id| {
                let meta = pt.fcu.decls.meta(*id)?;
                if pt.fcu.pool.sym_str(meta.name) != name {
                    return None;
                }
                let member = &file.items[*file.decl_to_item.get(id)? as usize];
                match &member.kind {
                    OwnedItemKind::Fn(sig, _) | OwnedItemKind::FnDeclaration(sig) => Some(sig),
                    _ => None,
                }
            });
            if !member.is_some_and(|sig| {
                sig.params.len() == arity && sig.modifiers.is_comptime == anchor.is_comptime_trait()
            }) {
                let stage = if anchor.is_comptime_trait() {
                    "comptime fn"
                } else {
                    "fn"
                };
                return Err(sig_error(
                    pt.fcu,
                    AnalUnit::trait_header(decl),
                    file.file_id,
                    item.span,
                    format!(
                        "builtin protocol `{}` requires `{stage} {name}` with {arity} arguments",
                        anchor.sym_name()
                    ),
                ));
            }
        }
    }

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
        known_type_heads: SmallVec::new(),
        runtime_inputs: Vec::new(),
        runtime_input_tys: SmallVec::new(),
        defer_default_calls: false,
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
        collect_super_traits(exec, pt, &file, st, self_param, &scope, &mut super_caps)?;
    }

    // Member stages describe signatures, never subsets of a trait.
    let member_phases: SmallVec<[ImplPhase; 8]> = tr
        .items
        .iter()
        .map(|&member| {
            if pt
                .fcu
                .decls
                .meta(member)
                .is_some_and(|m| m.flags.contains(DeclFlags::IS_COMPTIME))
            {
                ImplPhase::Comptime
            } else {
                ImplPhase::Runtime
            }
        })
        .collect();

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

fn collect_super_traits(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    self_param: TermId,
    scope: &TypeEvalScope,
    out: &mut SmallVec<[ClauseItem; 4]>,
) -> ElabResult<()> {
    if let OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::Add(p), l, r) =
        &file.expr(expr_id).kind
        && p.is_empty()
    {
        collect_super_traits(exec, pt, file, *l, self_param, scope, out)?;
        collect_super_traits(exec, pt, file, *r, self_param, scope, out)?;
        return Ok(());
    }
    let mut sub_scope = scope.clone();
    sub_scope.self_ty = Some(self_param);
    if let Some((super_id, super_args)) =
        eval_trait_application(exec, pt, file, expr_id, &sub_scope)?
    {
        out.push(ClauseItem::TraitBound {
            subject: self_param,
            trait_id: super_id,
            trait_args: super_args,
        });
    }
    Ok(())
}

fn format_ownership_error(
    fcu: &fcu::Fcu,
    err: fcu_tyres::OwnershipError,
    trait_decl: DeclId,
    subject: TermId,
) -> String {
    let subj_str = crate::type_display::format_term(fcu, subject);
    let trait_name = || {
        fcu.decls
            .meta(trait_decl)
            .map(|m| fcu.pool.sym_str(m.name).to_string())
            .unwrap_or_else(|| "foreign trait".to_string())
    };
    match err {
        fcu_tyres::OwnershipError::ClosureSubjectForbidden { .. } => {
            "closure types cannot be the subject of user `impl` or `derive` declarations"
                .to_string()
        }
        fcu_tyres::OwnershipError::InherentRequiresLocalHead { .. } => {
            if matches!(
                fcu.pool.view(subject),
                TermData::Bound { .. } | TermData::Rigid { .. }
            ) {
                "orphan inherent impl: cannot define blanket inherent impl for unconstrained type parameter; inherent impl requires a local nominal or normal-form type head".to_string()
            } else {
                format!(
                    "orphan inherent impl: cannot define inherent impl for foreign or builtin type `{subj_str}` outside its defining package"
                )
            }
        }
        fcu_tyres::OwnershipError::OpenBeforeLocalIdentity { .. } => format!(
            "orphan trait impl: uncovered type parameter precedes local type in `impl {} for {subj_str}`",
            trait_name()
        ),
        fcu_tyres::OwnershipError::OrphanViolation { .. } => format!(
            "orphan trait impl: neither trait `{}` nor target type `{subj_str}` is local to this package",
            trait_name()
        ),
        fcu_tyres::OwnershipError::AnonymousImplOutsideSubtree { .. } => {
            "anonymous impl must reside in the trait or target type module subtree".to_string()
        }
    }
}

/// An associated equation belongs to the selected implementation, not to
/// the shared trait or strategy template. Rebase its construction frame exactly once.
/// The resulting equation may still contain the implementation's binders.
fn instantiate_type_member(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    implementation: DeclId,
    interface: DeclId,
    template: DeclId,
    construction: &[TermId],
) -> ElabResult<DeclId> {
    let fcu = pt.fcu;
    let table = &fcu.decls;
    let Some(&owner) = table.meta(implementation) else {
        return Ok(template);
    };
    let Some(&source) = table.meta(template) else {
        return Ok(template);
    };
    // Associated constants, functions and initializer bodies keep the
    // original declaration and its evaluator. Only a type equation can
    // be represented by an ordinary substitution in the impl frame.
    let sig = *pt.ensure_decl_sig(template, exec)?;
    if sig.sig != TermId::TYPE {
        return Ok(template);
    }
    if table.assoc_recipes.get(template.0).is_none() && exec.load_decl_hir(fcu, template).is_none()
    {
        return Ok(template);
    }
    let recipe = pt.ensure_trait_assoc(template, exec)?;
    let Some(equation) = recipe.equation_term.get() else {
        return Ok(template);
    };
    if recipe.init_body != BodyIrHandle::NONE {
        return Ok(template);
    }
    let header = pt.ensure_trait_header(interface, exec)?;
    let members = fcu_tyres::decode_decl_slice(&fcu.pool, header.members);
    let Some((idx, &member)) = members.iter().enumerate().find(|(_, id)| {
        table
            .meta(**id)
            .is_some_and(|m| m.kind == source.kind && m.name == source.name)
    }) else {
        return Ok(template);
    };
    let instantiated = semantic_pool::subst_term(&pt.fcu.pool, pt.tid, equation, 0, construction);

    // Frame-local declaration numbers are not stable across package mounts.
    let mut identity = semantic_pool::StableHasher::new(0x4445_5249_5641_5353);
    identity.write_bytes(&owner.stable_hash.0);
    identity.write_bytes(&source.stable_hash.0);
    identity.write_u32(idx as u32);
    let stable_hash = fcu::StableDefHash128::from_u128(
        (owner.stable_hash.to_u128() & (u128::from(u64::MAX) << 64))
            | u128::from(identity.finish()),
    );
    let generated = table.intern_synth_decl(
        fcu::SynthDeclKey::ImplAssoc {
            impl_decl: implementation,
            assoc_idx: idx as u32,
        },
        fcu::DeclMeta {
            kind: source.kind,
            flags: source.flags | DeclFlags::IS_SYNTHETIC,
            parent: OptDeclId::some(implementation),
            name: source.name,
            stable_hash,
            ..owner
        },
    );
    table.sigs.publish(generated.0, sig);
    table.assoc_recipes.publish(
        generated.0,
        AssociatedRecipeData {
            impl_decl: implementation,
            member_decl: member,
            equation_term: OptTermId::some(instantiated),
            init_body: BodyIrHandle::NONE,
        },
    );
    Ok(generated)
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
    let (
        is_comptime_phase,
        is_negative,
        clause_params,
        clause_constraints,
        self_ty_expr,
        trait_ref_opt,
        imp_items,
        derive_strategy_opt,
    ) = match &item.kind {
        OwnedItemKind::Impl(imp) => (
            imp.is_comptime_phase,
            imp.is_negative,
            imp.clause_params.as_slice(),
            imp.clause_constraints.as_slice(),
            imp.self_ty,
            imp.trait_ref,
            imp.items.as_slice(),
            None,
        ),
        OwnedItemKind::Derive {
            is_comptime,
            targets,
            strategies,
            self_ty,
            clause_params,
            clause_constraints,
        } => (
            *is_comptime,
            false,
            clause_params.as_slice(),
            clause_constraints.as_slice(),
            *self_ty,
            targets.first().copied(),
            &[][..],
            strategies.first().copied().flatten(),
        ),
        _ => return Err(ElabError::MissingData(AnalUnit::impl_header(decl))),
    };

    if is_negative {
        let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
        if trait_ref_opt.is_none() {
            return Err(sig_error(
                pt.fcu,
                AnalUnit::impl_header(decl),
                impl_file,
                item.span,
                "negative implementation must specify a trait (`impl not Trait for Type`)",
            ));
        }
        if !imp_items.is_empty() {
            return Err(sig_error(
                pt.fcu,
                AnalUnit::impl_header(decl),
                impl_file,
                item.span,
                "negative trait implementation cannot declare methods or associated items",
            ));
        }
    }

    if !clause_params.is_empty()
        && let Some(meta) = pt.fcu.decls.meta(decl)
        && meta.flags.contains(DeclFlags::IS_LOCAL_IMPL)
    {
        return Err(sig_error(
            pt.fcu,
            AnalUnit::impl_header(decl),
            meta.file,
            item.span,
            "a local impl or derive cannot declare its own clause parameters",
        ));
    }
    let mut scope = TypeEvalScope::new();
    let (tparams, mut clauses) = elaborate_clauses(
        exec,
        pt,
        &file,
        decl,
        clause_params,
        clause_constraints,
        &mut scope,
    )?;

    let subject = eval_type_expr(exec, pt, &file, self_ty_expr, &scope)?;
    scope.self_ty = Some(subject);

    // Closure types (`%c T` / `Closure`) cannot be the subject of user `impl` or `derive`
    // declarations (`docs/type/qualified-types/closure-type.md` & `implementation-resolution.md`).
    // Delegate to the authoritative `fcu_tyres::coherence` check (covers both anonymous and named impls).
    if let Err(err) = fcu_tyres::check_closure_subject(pt.fcu, file.pkg, subject) {
        let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
        return Err(sig_error(
            pt.fcu,
            AnalUnit::impl_header(decl),
            impl_file,
            item.span,
            format_ownership_error(pt.fcu, err, DeclId(u32::MAX), subject),
        ));
    }

    // Reject `impl [Trait for] Target` when `Target` is a parameterized nominal type
    // whose required (non-defaulted) type/value/quote parameters were omitted (Issue 0023 Q23-C).
    if matches!(item.kind, OwnedItemKind::Impl(_))
        && let TermData::Nominal {
            decl: subj_decl,
            args,
        } = pt.fcu.pool.view(subject)
        && let Ok(nhdr) = pt.ensure_nominal_header(subj_decl, exec).copied()
    {
        let nom_params = fcu_tyres::decode_param_decls(&pt.fcu.pool, nhdr.type_params);
        let required_count = nom_params
            .iter()
            .filter(|p| p.default_val == TermId::ANY_TYPE)
            .count();
        if args.len() < required_count {
            let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
            let target_name = pt
                .fcu
                .decls
                .meta(subj_decl)
                .map(|m| pt.fcu.pool.sym_str(m.name).to_string())
                .unwrap_or_else(|| "<nominal>".to_string());
            let missing_names: Vec<String> = nom_params
                .iter()
                .skip(args.len())
                .filter(|p| p.default_val == TermId::ANY_TYPE)
                .map(|p| {
                    p.name
                        .get()
                        .map(|s| pt.fcu.pool.sym_str(s).to_string())
                        .unwrap_or_else(|| "_".to_string())
                })
                .collect();
            let missing_hint = missing_names.join(", ");
            return Err(sig_error(
                pt.fcu,
                AnalUnit::impl_header(decl),
                impl_file,
                item.span,
                format!(
                    "missing required type/quote argument(s) for `{target_name}` in `impl` header: expected at least {required_count} argument(s) (missing `{missing_hint}`), found {}; write `{target_name}<{missing_hint}>`",
                    args.len()
                ),
            ));
        }
    }

    let mut derive_trait_args: SmallVec<[TermId; 4]> = SmallVec::new();
    let trait_decl = if let Some(tr_expr) = trait_ref_opt {
        if let Some((tid_decl, tr_args)) = eval_trait_application(exec, pt, &file, tr_expr, &scope)?
        {
            if let Some(tm) = pt.fcu.decls.meta(tid_decl)
                && tm.kind != DeclKind::Trait
            {
                let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
                let target_name = pt.fcu.pool.sym_str(tm.name).to_string();
                return Err(sig_error(
                    pt.fcu,
                    AnalUnit::impl_header(decl),
                    impl_file,
                    item.span,
                    format!("expected a trait in `impl`, found non-trait `{target_name}`"),
                ));
            }
            // Safety belongs to the resolved interface, including imported and
            // locally mounted impls. It does not make individual methods unsafe.
            if let (Some(tr), Some(imp)) = (pt.fcu.decls.meta(tid_decl), pt.fcu.decls.meta(decl)) {
                let requires_unsafe = tr.flags.contains(DeclFlags::IS_UNSAFE);
                let marked_unsafe = imp.flags.contains(DeclFlags::IS_UNSAFE);
                let derived = matches!(item.kind, OwnedItemKind::Derive { .. });
                // DR-0014 (`docs/traits/declarations.md:58`): default structural `derive Send` /
                // `derive Sync` is compiler-verified and safe; hand-written `impl Send`/`Sync`
                // and custom `.use(strategy)` derivations still require `unsafe`.
                let is_structural_send_sync_derive = derived
                    && derive_strategy_opt.is_none()
                    && (pt.fcu.protocols.send_trait == Some(tid_decl)
                        || pt.fcu.protocols.sync_trait == Some(tid_decl));
                if is_negative {
                    if marked_unsafe {
                        return Err(sig_error(
                            pt.fcu,
                            AnalUnit::impl_header(decl),
                            imp.file,
                            item.span,
                            "negative trait implementation cannot be marked `unsafe`",
                        ));
                    }
                } else {
                    if requires_unsafe && !marked_unsafe && !is_structural_send_sync_derive {
                        let keyword = if derived {
                            "unsafe derive"
                        } else {
                            "unsafe impl"
                        };
                        let name = pt.fcu.pool.sym_str(tr.name);
                        return Err(sig_error(
                            pt.fcu,
                            AnalUnit::impl_header(decl),
                            imp.file,
                            item.span,
                            format!("implementation of unsafe trait `{name}` requires `{keyword}`"),
                        ));
                    }
                    if marked_unsafe && !requires_unsafe && !derived {
                        return Err(sig_error(
                            pt.fcu,
                            AnalUnit::impl_header(decl),
                            imp.file,
                            item.span,
                            "only an unsafe trait can have an `unsafe impl`",
                        ));
                    }
                }
            }
            let comptime_trait = fcu_tyres::is_comptime_trait(pt, tid_decl);
            if comptime_trait != is_comptime_phase {
                let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
                let target_name = pt
                    .fcu
                    .decls
                    .meta(tid_decl)
                    .map(|m| pt.fcu.pool.sym_str(m.name).to_string())
                    .unwrap_or_else(|| format!("trait#{}", tid_decl.0));
                let form = if matches!(item.kind, OwnedItemKind::Derive { .. }) {
                    "derive"
                } else {
                    "impl"
                };
                let expected = if comptime_trait { "comptime " } else { "" };
                let actual = if is_comptime_phase { "comptime " } else { "" };
                let msg = format!(
                    "cannot use `{actual}{form}` for `{expected}trait {target_name}`; use `{expected}{form}`"
                );
                return Err(sig_error(
                    pt.fcu,
                    AnalUnit::impl_header(decl),
                    impl_file,
                    item.span,
                    msg,
                ));
            }
            for a in tr_args {
                derive_trait_args.push(a);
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

    // Enforce orphan rules, blanket inherent impl prohibition (`impl T where T`), closure-subject
    // prohibition, ordered local identity, and 6-package builtin impl exemption (`AGENTS.md` §3)
    // through the single authoritative `fcu_tyres::coherence` engine.
    let resolved_subject =
        subject != TermId::ANY_TYPE || matches!(file.expr(self_ty_expr).kind, OwnedExprKind::TyAny);
    if resolved_subject && (trait_ref_opt.is_none() || trait_decl != DeclId(u32::MAX)) {
        let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
        let ownership_res = if trait_ref_opt.is_none() {
            fcu_tyres::check_inherent_ownership(pt.fcu, decl, subject)
        } else {
            fcu_tyres::check_impl_ownership(pt.fcu, decl, trait_decl, subject, &derive_trait_args)
        };
        if let Err(err) =
            ownership_res.and_then(|owner| owner.check_locality(pt.fcu, decl, trait_decl, subject))
        {
            return Err(sig_error(
                pt.fcu,
                AnalUnit::impl_header(decl),
                impl_file,
                item.span,
                format_ownership_error(pt.fcu, err, trait_decl, subject),
            ));
        }
    }

    if !is_negative && named_impl.is_none() && resolved_subject {
        let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
        // Enforce `Copy`/`Drop` and `Linear` vs `Copy`/`Clone`/`Drop` mutual exclusion.
        if let TermData::Nominal {
            decl: subj_decl, ..
        } = pt.fcu.pool.view(subject)
        {
            let copy_tr = pt.fcu.protocols.copy_trait;
            let clone_tr = pt.fcu.protocols.clone_trait;
            let drop_tr = pt.fcu.protocols.drop_trait;
            let linear_tr = pt.fcu.protocols.linear_trait;
            let head = fcu::TypeHeadKey::nominal(subj_decl);
            let has_overlapping_impl = |pt: &mut PerThread<'_>, opt_tr: Option<DeclId>| {
                let Some(tr) = opt_tr else {
                    return false;
                };
                let bucket = pt.fcu.impl_index.lookup_bucket(tr, head);
                for other_decl in bucket {
                    if other_decl == decl || pt.fcu.decls.is_negative_impl(other_decl) {
                        continue;
                    }
                    if pt.fcu.decls.impls.get(other_decl.0).is_none()
                        && pt.fcu.decls.meta(other_decl).is_some()
                    {
                        let _ = pt.ensure_impl_header(other_decl, exec);
                    }
                    if let Some(other_hdr) = pt.fcu.decls.impls.get(other_decl.0) {
                        if other_hdr.named_impl.is_some()
                            || other_hdr.phase == fcu::ImplPhase::Comptime
                        {
                            continue;
                        }
                        if subjects_can_overlap(&pt.fcu.pool, subject, other_hdr.subject, 0) {
                            return true;
                        }
                    }
                }
                false
            };
            let conflicts_copy_drop = (copy_tr == Some(trait_decl)
                && has_overlapping_impl(pt, drop_tr))
                || (drop_tr == Some(trait_decl) && has_overlapping_impl(pt, copy_tr));
            if conflicts_copy_drop {
                return Err(sig_error(
                    pt.fcu,
                    AnalUnit::impl_header(decl),
                    impl_file,
                    item.span,
                    "type cannot implement both `Copy` and `Drop`",
                ));
            }
            let is_subj_linear = linear_tr == Some(trait_decl)
                || has_overlapping_impl(pt, linear_tr)
                || pt.fcu.nominal_requires_exact_use(subj_decl);
            if is_subj_linear {
                let forbidden_with_linear = if copy_tr == Some(trait_decl)
                    || (linear_tr == Some(trait_decl) && has_overlapping_impl(pt, copy_tr))
                {
                    Some("Copy")
                } else if clone_tr == Some(trait_decl)
                    || (linear_tr == Some(trait_decl) && has_overlapping_impl(pt, clone_tr))
                {
                    Some("Clone")
                } else if drop_tr == Some(trait_decl)
                    || (linear_tr == Some(trait_decl) && has_overlapping_impl(pt, drop_tr))
                {
                    Some("Drop")
                } else {
                    None
                };
                if let Some(conflicting) = forbidden_with_linear {
                    return Err(sig_error(
                        pt.fcu,
                        AnalUnit::impl_header(decl),
                        impl_file,
                        item.span,
                        format!(
                            "linear type cannot implement `{conflicting}` (`Linear` requires exact-once consumption and is mutually exclusive with `Copy`, `Clone`, and `Drop`)"
                        ),
                    ));
                }
            }
        }
    }

    let mut methods: SmallVec<[DeclId; 8]> = SmallVec::new();
    let mut assoc_recipes: SmallVec<[DeclId; 4]> = SmallVec::new();
    for &m_decl in imp_items {
        if let Some(m_meta) = pt.fcu.decls.meta(m_decl) {
            match m_meta.kind {
                DeclKind::AssocType | DeclKind::AssocConst => assoc_recipes.push(m_decl),
                _ => methods.push(m_decl),
            }
        }
    }
    // For `derive Trait.use(strategy) for Type` AND default `derive Trait for Type`, link the
    // matching `Deriver`'s generated methods directly into `ImplHeaderData.methods` so calls
    // resolve to the deriver's real method implementations rather than bodiless trait declarations!
    if methods.is_empty() && matches!(item.kind, OwnedItemKind::Derive { .. }) {
        let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
        let mut explicit_strat_args: SmallVec<[RawTypeArg; 4]> = SmallVec::new();
        let deriver_decl = if let Some(strat_expr) = derive_strategy_opt {
            let (head_expr, raw_call_args) = match &file.expr(strat_expr).kind {
                OwnedExprKind::Application(head, call_args)
                | OwnedExprKind::ExtendedApplication(head, call_args)
                | OwnedExprKind::NFApplication(head, call_args) => (*head, call_args.as_slice()),
                _ => (strat_expr, &[][..]),
            };
            for a in raw_call_args {
                let ae = match a {
                    OwnedArg::Positional(e)
                    | OwnedArg::Named(_, e)
                    | OwnedArg::Property(_, e)
                    | OwnedArg::Implicit(e)
                    | OwnedArg::Expand(e)
                    | OwnedArg::PostLambda(e) => *e,
                };
                let value = eval_type_expr(exec, pt, &file, ae, &scope)?;
                let span = file.expr(ae).span;
                explicit_strat_args.push(match a {
                    OwnedArg::Named(name, _) | OwnedArg::Property(name, _) => {
                        RawTypeArg::Named(pt.fcu.pool.intern_sym(pt.tid, name), value, span)
                    }
                    OwnedArg::Expand(_) => RawTypeArg::Expand(value, span),
                    _ => RawTypeArg::Positional(value, span),
                });
            }
            let resolved_strat = resolve_expr_to_decl(pt, &file, head_expr).or_else(|| {
                // Fallback for `pub use`-reexported derivers (e.g. `derive Schema<.json>.use(json_schema)`):
                // locate the `DeclKind::CodeGenerator` matching the strategy's name.
                let strat_name = match &file.expr(head_expr).kind {
                    OwnedExprKind::UnresolvedIdent(n) => Some(n.as_str()),
                    OwnedExprKind::ResolvedDef { name, .. } => Some(name.as_str()),
                    OwnedExprKind::Path { segments, .. } => {
                        segments.last().map(|s| s.name.as_str())
                    }
                    OwnedExprKind::Projection(_, n) => Some(n.as_str()),
                    _ => None,
                }?;
                let strat_sym = pt.fcu.pool.intern_sym(pt.tid, strat_name);
                let mut fallback = None;
                for raw_id in 0..pt.fcu.decls.decl_count() {
                    let cand = DeclId(raw_id);
                    if let Some(m) = pt.fcu.decls.meta(cand) {
                        if m.kind == DeclKind::CodeGenerator && m.name == strat_sym {
                            if m.pkg == file.pkg {
                                return Some(cand);
                            }
                            if fallback.is_none() {
                                fallback = Some(cand);
                            }
                        }
                    }
                }
                fallback
            });
            let Some(strat_decl) = resolved_strat else {
                return Err(sig_error(
                    pt.fcu,
                    AnalUnit::impl_header(decl),
                    impl_file,
                    file.expr(strat_expr).span,
                    "unresolved derivation strategy in `derive ...use(...)`",
                ));
            };
            let strat_meta = pt.fcu.decls.meta(strat_decl).copied();
            if !strat_meta.is_some_and(|m| m.kind == DeclKind::CodeGenerator) {
                let sname = strat_meta
                    .map(|m| pt.fcu.pool.sym_str(m.name).to_string())
                    .unwrap_or_else(|| format!("decl#{}", strat_decl.0));
                return Err(sig_error(
                    pt.fcu,
                    AnalUnit::impl_header(decl),
                    impl_file,
                    file.expr(strat_expr).span,
                    format!(
                        "`{sname}` is not a `derive fn` strategy and cannot be used with `derive ...use(...)`"
                    ),
                ));
            }
            if trait_decl != DeclId(u32::MAX) {
                let csig = *pt.ensure_decl_sig(strat_decl, exec)?;
                let (targets_trait, args_match) = match pt.fcu.pool.view(csig.sig) {
                    TermData::TraitObject {
                        interface: td,
                        args: cand_args,
                    } if td == trait_decl => {
                        let cvec: SmallVec<[TermId; 4]> = cand_args.into_iter().collect();
                        if cvec.len() != derive_trait_args.len() {
                            (true, false)
                        } else {
                            let mut all_ok = true;
                            for (&ca, &da) in cvec.iter().zip(derive_trait_args.iter()) {
                                if ca == da
                                    || matches!(
                                        pt.fcu.pool.view(ca),
                                        TermData::Bound { .. } | TermData::Rigid { .. }
                                    )
                                    || ca == TermId::ANY_TYPE
                                {
                                    continue;
                                }
                                all_ok = false;
                                break;
                            }
                            (true, all_ok)
                        }
                    }
                    _ => (false, false),
                };
                if !targets_trait || !args_match {
                    let sname = strat_meta
                        .map(|m| pt.fcu.pool.sym_str(m.name).to_string())
                        .unwrap_or_else(|| format!("decl#{}", strat_decl.0));
                    let tname = pt
                        .fcu
                        .decls
                        .meta(trait_decl)
                        .map(|m| pt.fcu.pool.sym_str(m.name).to_string())
                        .unwrap_or_else(|| format!("trait#{}", trait_decl.0));
                    return Err(sig_error(
                        pt.fcu,
                        AnalUnit::impl_header(decl),
                        impl_file,
                        file.expr(strat_expr).span,
                        format!(
                            "derive strategy `{sname}` does not match target trait `{tname}` and its arguments"
                        ),
                    ));
                }
            }
            Some(strat_decl)
        } else if trait_decl != DeclId(u32::MAX) {
            // Default deriver lookup (`derive SoaRecord for Particle;` / `derive FormatLabel<.json> for Tagged;`):
            // locate all matching `DeclKind::CodeGenerator` targeting `trait_decl` with compatible
            // trait arguments, checking for ambiguity and unmatched parametric targets!
            let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
            let mut defaults: SmallVec<[DeclId; 4]> = SmallVec::new();
            for raw_id in 0..pt.fcu.decls.decl_count() {
                let cand = DeclId(raw_id);
                let Some(m) = pt.fcu.decls.meta(cand).copied() else {
                    continue;
                };
                if m.kind != DeclKind::CodeGenerator {
                    continue;
                }
                let Ok(csig) = pt.ensure_decl_sig(cand, exec) else {
                    continue;
                };
                let args_match = match pt.fcu.pool.view(csig.sig) {
                    TermData::TraitObject {
                        interface: td,
                        args: cand_args,
                    } if td == trait_decl => {
                        let cvec: SmallVec<[TermId; 4]> = cand_args.into_iter().collect();
                        if cvec.len() != derive_trait_args.len() {
                            false
                        } else {
                            let mut all_ok = true;
                            for (&ca, &da) in cvec.iter().zip(derive_trait_args.iter()) {
                                if ca == da {
                                    continue;
                                }
                                if matches!(
                                    pt.fcu.pool.view(ca),
                                    TermData::Bound { .. } | TermData::Rigid { .. }
                                ) || ca == TermId::ANY_TYPE
                                {
                                    continue;
                                } else {
                                    all_ok = false;
                                    break;
                                }
                            }
                            all_ok
                        }
                    }
                    _ => false,
                };
                if !args_match {
                    continue;
                }
                let is_default_marked = csig.attrs.contains(fcu::DeclAttrBits::DERIVE_STRATEGY)
                    || pt
                        .ensure_decl_attrs(cand, exec)
                        .is_ok_and(|bits| bits.contains(fcu::DeclAttrBits::DERIVE_STRATEGY));
                if is_default_marked {
                    defaults.push(cand);
                }
            }
            let is_compiler_verified_marker = pt.fcu.protocols.send_trait == Some(trait_decl)
                || pt.fcu.protocols.sync_trait == Some(trait_decl);
            let message = match defaults.len() {
                0 if is_compiler_verified_marker => None,
                0 => Some("no default derivation strategy matches trait"),
                1 => None,
                _ => Some("ambiguous default derivation strategies for trait"),
            };
            if let Some(message) = message {
                return Err(sig_error(
                    pt.fcu,
                    AnalUnit::impl_header(decl),
                    impl_file,
                    item.span,
                    message,
                ));
            }
            defaults.first().copied()
        } else {
            None
        };
        if let Some(deriver_decl) = deriver_decl {
            // Keep the construction frame distinct from the impl frame.
            // Collect templates before publishing any generated declarations.
            let templates: Vec<_> = (0..pt.fcu.decls.decl_count())
                .map(DeclId)
                .filter_map(|id| {
                    let meta = pt.fcu.decls.meta(id)?;
                    (meta.parent.get() == Some(deriver_decl)).then_some((id, meta.kind))
                })
                .collect();
            let mut inst_args = SmallVec::<[TermId; 8]>::new();
            let dsig = *pt.ensure_decl_sig(deriver_decl, exec)?;
            if !dsig.capabilities.is_empty()
                || templates.iter().any(|&(_, k)| k == DeclKind::AssocType)
            {
                let d_tparams = fcu_tyres::decode_param_decls(&pt.fcu.pool, dsig.type_params);
                let d_nparams = fcu_tyres::decode_param_decls(&pt.fcu.pool, dsig.normal_params);
                inst_args.push(subject);
                for tp_idx in 1..d_tparams.len() {
                    let val = derive_trait_args
                        .get(tp_idx - 1)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    inst_args.push(val);
                }
                let strat_span = derive_strategy_opt
                    .map(|e| file.expr(e).span)
                    .unwrap_or(item.span);
                let name = pt
                    .fcu
                    .decls
                    .meta(deriver_decl)
                    .map(|meta| pt.fcu.pool.sym_str(meta.name))
                    .unwrap_or("<strategy>");
                inst_args = bind_type_inputs_in_frame(
                    pt,
                    &d_nparams,
                    &explicit_strat_args,
                    impl_file,
                    strat_span,
                    name,
                    DeclKind::CodeGenerator,
                    inst_args,
                )?;
                let caps = fcu_tyres::decode_clauses(&pt.fcu.pool, dsig.capabilities);
                let mut derive_cap_env = fcu_tyres::CapabilityEnv::new();
                let mut derive_ptc_stack = fcu_ptc::LocalPtcStack::new();
                if !tparams.is_empty() {
                    let sorts: SmallVec<[Sort; 4]> = tparams.iter().map(|p| p.sort).collect();
                    derive_ptc_stack.push_scope(&sorts);
                }
                for c in &clauses {
                    match c {
                        ClauseItem::TraitBound {
                            subject: c_subj,
                            trait_id: c_tid,
                            trait_args: c_args,
                        } => {
                            let phase = if fcu_tyres::is_comptime_trait(pt, *c_tid) {
                                fcu_tyres::QueryPhase::Comptime
                            } else {
                                fcu_tyres::QueryPhase::Runtime
                            };
                            derive_cap_env.push(fcu_tyres::TraitGoal::new(
                                fcu::TypeRef::from_closed(*c_subj),
                                *c_tid,
                                c_args.iter().copied().collect(),
                                phase,
                            ));
                            let arg_slice = if c_args.is_empty() {
                                ExtraSlice::EMPTY
                            } else {
                                let words: SmallVec<[u32; 4]> =
                                    c_args.iter().map(|t| t.0).collect();
                                pt.fcu.pool.alloc_extra(pt.tid, &words)
                            };
                            derive_ptc_stack.assume_trait(*c_subj, *c_tid, arg_slice);
                        }
                        ClauseItem::NotTraitBound {
                            subject: c_subj,
                            trait_id: c_tid,
                            trait_args: c_args,
                        } => {
                            let arg_slice = if c_args.is_empty() {
                                ExtraSlice::EMPTY
                            } else {
                                let words: SmallVec<[u32; 4]> =
                                    c_args.iter().map(|t| t.0).collect();
                                pt.fcu.pool.alloc_extra(pt.tid, &words)
                            };
                            derive_ptc_stack.assume(fcu_ptc::Formula::Not(Box::new(
                                fcu_ptc::Formula::has_trait(*c_subj, *c_tid, arg_slice),
                            )));
                        }
                        ClauseItem::TypeEq { left, right } => {
                            derive_ptc_stack.assume_type_eq(
                                fcu::TypeRef::from_closed(*left),
                                fcu::TypeRef::from_closed(*right),
                            );
                        }
                        ClauseItem::TypeNeq { left, right } => {
                            derive_ptc_stack.assume_type_neq(
                                fcu::TypeRef::from_closed(*left),
                                fcu::TypeRef::from_closed(*right),
                            );
                        }
                        ClauseItem::Subtype { sub, sup } => {
                            derive_ptc_stack.assume_subtype(
                                fcu::TypeRef::from_closed(*sub),
                                fcu::TypeRef::from_closed(*sup),
                            );
                        }
                        _ => {}
                    }
                }
                let local_overlay = fcu_tyres::LocalImplOverlay::new();
                let mounted_named = fcu_tyres::MountedNamedImpls::new();
                let derive_qctx = fcu_tyres::ImplQueryContext::new(&local_overlay, &mounted_named);
                let inst_refs: SmallVec<[fcu::TypeRef; 8]> = inst_args
                    .iter()
                    .copied()
                    .map(fcu::TypeRef::from_closed)
                    .collect();
                for cap in caps {
                    match &cap {
                        ClauseItem::ComptimePred { expr, expected } => {
                            let se = semantic_pool::subst_term(
                                &pt.fcu.pool,
                                pt.tid,
                                *expr,
                                0,
                                &inst_args,
                            );
                            let ne = normalize_assoc_field_type(exec, pt, se);
                            let evaled = normalize_error_result_rec(exec, pt, ne, 0);
                            if let TermData::ValBool(actual) = pt.fcu.pool.view(evaled)
                                && actual != *expected
                            {
                                return Err(sig_error(
                                    pt.fcu,
                                    AnalUnit::impl_header(decl),
                                    impl_file,
                                    strat_span,
                                    format!(
                                        "derive strategy `requires` clause violated: predicate evaluated to `{actual}` (expected `{expected}`)"
                                    ),
                                ));
                            }
                        }
                        ClauseItem::TypePred {
                            pred,
                            subject,
                            expected,
                        } => {
                            let ss = semantic_pool::subst_term(
                                &pt.fcu.pool,
                                pt.tid,
                                *subject,
                                0,
                                &inst_args,
                            );
                            let assoc_ns = normalize_assoc_field_type(exec, pt, ss);
                            let ns = normalize_error_result_rec(exec, pt, assoc_ns, 0);
                            let pred_name = pt.fcu.pool.sym_str(*pred);
                            if let Some(actual) = pt.fcu.eval_builtin_type_predicate(pred_name, ns)
                                && actual != *expected
                            {
                                return Err(sig_error(
                                    pt.fcu,
                                    AnalUnit::impl_header(decl),
                                    impl_file,
                                    strat_span,
                                    format!(
                                        "derive strategy `requires` clause violated: `Type.predicates.{pred_name}` evaluated to `{actual}` (expected `{expected}`)"
                                    ),
                                ));
                            }
                        }
                        ClauseItem::TypeEq { left, right } => {
                            let sl = semantic_pool::subst_term(
                                &pt.fcu.pool,
                                pt.tid,
                                *left,
                                0,
                                &inst_args,
                            );
                            let sr = semantic_pool::subst_term(
                                &pt.fcu.pool,
                                pt.tid,
                                *right,
                                0,
                                &inst_args,
                            );
                            let nl = normalize_assoc_field_type(exec, pt, sl);
                            let l = normalize_error_result_rec(exec, pt, nl, 0);
                            let nr = normalize_assoc_field_type(exec, pt, sr);
                            let r = normalize_error_result_rec(exec, pt, nr, 0);
                            if l != r
                                && !term_contains_any_marker(&pt.fcu.pool, l, 0)
                                && !term_contains_any_marker(&pt.fcu.pool, r, 0)
                            {
                                let proved = if !term_contains_symbolic(&pt.fcu.pool, l, 0)
                                    && !term_contains_symbolic(&pt.fcu.pool, r, 0)
                                {
                                    false
                                } else {
                                    let mut world = fcu_ptc::FcuPtcWorld::new(pt.fcu);
                                    let mut oracle = fcu_tyres::FcuPtcAdapter::new(
                                        &derive_ptc_stack,
                                        &mut world,
                                        pt.tid,
                                    );
                                    let mut budget = fcu_tyres::Budget::default();
                                    matches!(
                                        fcu_tyres::PtcOracle::prove_type_eq(
                                            &mut oracle,
                                            fcu::TypeRef::from_closed(l),
                                            fcu::TypeRef::from_closed(r),
                                            &mut budget,
                                        ),
                                        fcu_tyres::PtcDecision::Valid
                                    )
                                };
                                if !proved {
                                    let ls = crate::type_display::format_term(pt.fcu, l);
                                    let rs = crate::type_display::format_term(pt.fcu, r);
                                    return Err(sig_error(
                                        pt.fcu,
                                        AnalUnit::impl_header(decl),
                                        impl_file,
                                        strat_span,
                                        format!(
                                            "derive strategy `requires` clause violated: `{ls} == {rs}` is not satisfied"
                                        ),
                                    ));
                                }
                            }
                        }
                        ClauseItem::TypeNeq { left, right } => {
                            let sl = semantic_pool::subst_term(
                                &pt.fcu.pool,
                                pt.tid,
                                *left,
                                0,
                                &inst_args,
                            );
                            let sr = semantic_pool::subst_term(
                                &pt.fcu.pool,
                                pt.tid,
                                *right,
                                0,
                                &inst_args,
                            );
                            let nl = normalize_assoc_field_type(exec, pt, sl);
                            let l = normalize_error_result_rec(exec, pt, nl, 0);
                            let nr = normalize_assoc_field_type(exec, pt, sr);
                            let r = normalize_error_result_rec(exec, pt, nr, 0);
                            if !term_contains_any_marker(&pt.fcu.pool, l, 0)
                                && !term_contains_any_marker(&pt.fcu.pool, r, 0)
                            {
                                let proved = if l == r {
                                    false
                                } else if !term_contains_symbolic(&pt.fcu.pool, l, 0)
                                    && !term_contains_symbolic(&pt.fcu.pool, r, 0)
                                {
                                    true
                                } else {
                                    let mut world = fcu_ptc::FcuPtcWorld::new(pt.fcu);
                                    let mut oracle = fcu_tyres::FcuPtcAdapter::new(
                                        &derive_ptc_stack,
                                        &mut world,
                                        pt.tid,
                                    );
                                    let mut budget = fcu_tyres::Budget::default();
                                    matches!(
                                        fcu_tyres::PtcOracle::prove_type_neq(
                                            &mut oracle,
                                            fcu::TypeRef::from_closed(l),
                                            fcu::TypeRef::from_closed(r),
                                            &mut budget,
                                        ),
                                        fcu_tyres::PtcDecision::Valid
                                    )
                                };
                                if !proved {
                                    let ls = crate::type_display::format_term(pt.fcu, l);
                                    let rs = crate::type_display::format_term(pt.fcu, r);
                                    return Err(sig_error(
                                        pt.fcu,
                                        AnalUnit::impl_header(decl),
                                        impl_file,
                                        strat_span,
                                        format!(
                                            "derive strategy `requires` clause violated: `{ls} != {rs}` is not satisfied"
                                        ),
                                    ));
                                }
                            }
                        }
                        ClauseItem::Subtype { sub, sup } => {
                            let ss = semantic_pool::subst_term(
                                &pt.fcu.pool,
                                pt.tid,
                                *sub,
                                0,
                                &inst_args,
                            );
                            let su = semantic_pool::subst_term(
                                &pt.fcu.pool,
                                pt.tid,
                                *sup,
                                0,
                                &inst_args,
                            );
                            let ss_norm = normalize_assoc_field_type(exec, pt, ss);
                            let s = normalize_error_result_rec(exec, pt, ss_norm, 0);
                            let su_norm = normalize_assoc_field_type(exec, pt, su);
                            let u = normalize_error_result_rec(exec, pt, su_norm, 0);
                            if s != u
                                && !term_contains_any_marker(&pt.fcu.pool, s, 0)
                                && !term_contains_any_marker(&pt.fcu.pool, u, 0)
                            {
                                let mut world = fcu_ptc::FcuPtcWorld::new(pt.fcu);
                                let mut oracle = fcu_tyres::FcuPtcAdapter::new(
                                    &derive_ptc_stack,
                                    &mut world,
                                    pt.tid,
                                );
                                let mut budget = fcu_tyres::Budget::default();
                                if !matches!(
                                    fcu_tyres::PtcOracle::prove_subtype(
                                        &mut oracle,
                                        fcu::TypeRef::from_closed(s),
                                        fcu::TypeRef::from_closed(u),
                                        &mut budget,
                                    ),
                                    fcu_tyres::PtcDecision::Valid
                                ) {
                                    let ss_str = crate::type_display::format_term(pt.fcu, s);
                                    let su_str = crate::type_display::format_term(pt.fcu, u);
                                    return Err(sig_error(
                                        pt.fcu,
                                        AnalUnit::impl_header(decl),
                                        impl_file,
                                        strat_span,
                                        format!(
                                            "derive strategy `requires` clause violated: `{ss_str} <: {su_str}` is not satisfied"
                                        ),
                                    ));
                                }
                            }
                        }
                        ClauseItem::TraitBound {
                            subject: b_subj,
                            trait_id: b_tid,
                            ..
                        } => {
                            let phase = if fcu_tyres::is_comptime_trait(pt, *b_tid) {
                                fcu_tyres::QueryPhase::Comptime
                            } else {
                                fcu_tyres::QueryPhase::Runtime
                            };
                            let mut world = fcu_ptc::FcuPtcWorld::new(pt.fcu);
                            let mut oracle = fcu_tyres::FcuPtcAdapter::new(
                                &derive_ptc_stack,
                                &mut world,
                                pt.tid,
                            );
                            let mut budget = fcu_tyres::Budget::default();
                            if fcu_tyres::discharge_clauses(
                                pt,
                                Some(exec),
                                &derive_qctx,
                                &derive_cap_env,
                                std::slice::from_ref(&cap),
                                &inst_refs,
                                phase,
                                &[],
                                &mut oracle,
                                &mut budget,
                            )
                            .is_err()
                            {
                                let inst_subj = semantic_pool::subst_term(
                                    &pt.fcu.pool,
                                    pt.tid,
                                    *b_subj,
                                    0,
                                    &inst_args,
                                );
                                let ty_s = crate::type_display::format_term(pt.fcu, inst_subj);
                                let tr_s = pt
                                    .fcu
                                    .decls
                                    .meta(*b_tid)
                                    .map(|m| pt.fcu.pool.sym_str(m.name))
                                    .unwrap_or("_");
                                return Err(sig_error(
                                    pt.fcu,
                                    AnalUnit::impl_header(decl),
                                    impl_file,
                                    strat_span,
                                    format!(
                                        "derive strategy `requires` clause violated: trait bound `{ty_s} :- {tr_s}` is not satisfied"
                                    ),
                                ));
                            }
                        }
                        ClauseItem::NotTraitBound {
                            subject: b_subj,
                            trait_id: b_tid,
                            ..
                        } => {
                            let phase = if fcu_tyres::is_comptime_trait(pt, *b_tid) {
                                fcu_tyres::QueryPhase::Comptime
                            } else {
                                fcu_tyres::QueryPhase::Runtime
                            };
                            let mut world = fcu_ptc::FcuPtcWorld::new(pt.fcu);
                            let mut oracle = fcu_tyres::FcuPtcAdapter::new(
                                &derive_ptc_stack,
                                &mut world,
                                pt.tid,
                            );
                            let mut budget = fcu_tyres::Budget::default();
                            if fcu_tyres::discharge_clauses(
                                pt,
                                Some(exec),
                                &derive_qctx,
                                &derive_cap_env,
                                std::slice::from_ref(&cap),
                                &inst_refs,
                                phase,
                                &[],
                                &mut oracle,
                                &mut budget,
                            )
                            .is_err()
                            {
                                let inst_subj = semantic_pool::subst_term(
                                    &pt.fcu.pool,
                                    pt.tid,
                                    *b_subj,
                                    0,
                                    &inst_args,
                                );
                                let ty_s = crate::type_display::format_term(pt.fcu, inst_subj);
                                let tr_s = pt
                                    .fcu
                                    .decls
                                    .meta(*b_tid)
                                    .map(|m| pt.fcu.pool.sym_str(m.name))
                                    .unwrap_or("_");
                                return Err(sig_error(
                                    pt.fcu,
                                    AnalUnit::impl_header(decl),
                                    impl_file,
                                    strat_span,
                                    format!(
                                        "derive strategy `requires` clause violated: negated trait bound `not ({ty_s} :- {tr_s})` is not satisfied"
                                    ),
                                ));
                            }
                        }
                        ClauseItem::TraitArg(_) => {}
                    }
                }
            }
            for (cand, kind) in templates {
                match kind {
                    DeclKind::AssocType => {
                        assoc_recipes.push(instantiate_type_member(
                            exec, pt, decl, trait_decl, cand, &inst_args,
                        )?);
                    }
                    DeclKind::AssocConst => assoc_recipes.push(cand),
                    DeclKind::Function | DeclKind::Method | DeclKind::OpenFn => methods.push(cand),
                    _ => {}
                }
            }
        }
    }

    // Enforce `spec fn` trait method modifier parity AND completeness after attaching generated methods.
    if trait_decl != DeclId(u32::MAX) {
        if let Ok(th) = pt.ensure_trait_header(trait_decl, exec) {
            let trait_members = fcu_tyres::decode_decl_slice(&pt.fcu.pool, th.members);
            for &m_decl in &methods {
                let Some(m_meta) = pt.fcu.decls.meta(m_decl) else {
                    continue;
                };
                if !m_meta.flags.contains(DeclFlags::IS_SPEC) {
                    let matching_spec_trait_member = trait_members.iter().any(|&tm| {
                        pt.fcu.decls.meta(tm).is_some_and(|tmm| {
                            tmm.name == m_meta.name && tmm.flags.contains(DeclFlags::IS_SPEC)
                        })
                    });
                    if matching_spec_trait_member {
                        let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
                        let m_span = file
                            .decl_to_item
                            .get(&m_decl)
                            .and_then(|&idx| file.items.get(idx as usize))
                            .map_or(item.span, |it| it.span);
                        return Err(sig_error(
                            pt.fcu,
                            AnalUnit::impl_header(decl),
                            impl_file,
                            m_span,
                            format!(
                                "trait method `{}` is declared `spec` and must be implemented as `spec fn`",
                                pt.fcu.pool.sym_str(m_meta.name)
                            ),
                        ));
                    }
                }
            }
            let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
            let trait_name = pt
                .fcu
                .decls
                .meta(trait_decl)
                .map(|m| pt.fcu.pool.sym_str(m.name).to_string())
                .unwrap_or_else(|| format!("trait#{}", trait_decl.0));
            for &tm in &trait_members {
                let Some(tm_meta) = pt.fcu.decls.meta(tm).copied() else {
                    continue;
                };
                let Some((_, tm_item)) = exec.load_decl_hir(pt.fcu, tm) else {
                    continue;
                };
                let is_required = match &tm_item.kind {
                    OwnedItemKind::FnDeclaration(_) => true,
                    OwnedItemKind::Associated(a) => a.default.is_none(),
                    _ => false,
                };
                let default_type = !is_negative
                    && tm_meta.kind == DeclKind::AssocType
                    && matches!(&tm_item.kind, OwnedItemKind::Associated(a)
                        if a.default.is_some() && a.params.is_empty() && a.clause_params.is_empty());
                if !is_required && !default_type {
                    continue;
                }
                let implemented = methods.iter().chain(assoc_recipes.iter()).any(|&m| {
                    pt.fcu
                        .decls
                        .meta(m)
                        .is_some_and(|mm| mm.name == tm_meta.name)
                });
                if !implemented && default_type {
                    // Only a completed implementation decides whether the
                    // default is selected. Leave generic trait references
                    // as projections until that selection has happened.
                    let mut construction = SmallVec::<[TermId; 8]>::new();
                    construction.push(subject);
                    construction.extend_from_slice(&derive_trait_args);
                    let recipe =
                        instantiate_type_member(exec, pt, decl, trait_decl, tm, &construction)?;
                    if recipe != tm {
                        assoc_recipes.push(recipe);
                    }
                } else if !implemented {
                    let mname = pt.fcu.pool.sym_str(tm_meta.name).to_string();
                    return Err(sig_error(
                        pt.fcu,
                        AnalUnit::impl_header(decl),
                        impl_file,
                        item.span,
                        format!(
                            "missing required member `{mname}` in implementation of trait `{trait_name}`"
                        ),
                    ));
                }
            }
        }
    }
    let phase = if is_comptime_phase {
        ImplPhase::Comptime
    } else {
        ImplPhase::Runtime
    };

    // All required members contribute obligations. Check generated
    // methods after resolving the strategy, before publishing any evidence.
    if trait_decl != DeclId(u32::MAX) {
        let th = *pt.ensure_trait_header(trait_decl, exec)?;
        let members = fcu_tyres::decode_decl_slice(&pt.fcu.pool, th.members);
        for member in members {
            let Some(required) = pt.fcu.decls.meta(member) else {
                continue;
            };
            for &method in &methods {
                let Some(actual) = pt.fcu.decls.meta(method) else {
                    continue;
                };
                if actual.name != required.name {
                    continue;
                }
                let trait_name = pt
                    .fcu
                    .decls
                    .meta(trait_decl)
                    .map(|m| pt.fcu.pool.sym_str(m.name).to_string())
                    .unwrap_or_else(|| format!("trait#{}", trait_decl.0));
                let name = pt.fcu.pool.sym_str(actual.name).to_string();
                let actual_is_pure = actual.flags.contains(DeclFlags::IS_PURE)
                    || pt
                        .ensure_decl_attrs(method, exec)?
                        .intersects(DeclAttrBits::PURITY_P4 | DeclAttrBits::PURITY_P5);
                let (code, msg) = if required.flags.contains(DeclFlags::IS_COMPTIME)
                    != actual.flags.contains(DeclFlags::IS_COMPTIME)
                {
                    (
                        Some(2266),
                        format!(
                            "method `{name}` must preserve its execution stage from trait `{trait_name}`"
                        ),
                    )
                } else if required.flags.contains(DeclFlags::IS_PURE) && !actual_is_pure {
                    (
                        Some(2202),
                        format!(
                            "method `{name}` in `impl {trait_name}` must be declared `pure` to satisfy trait `{trait_name}` (must be implemented as `pure fn`)"
                        ),
                    )
                } else if actual.flags.contains(DeclFlags::IS_UNSAFE)
                    && !required.flags.contains(DeclFlags::IS_UNSAFE)
                {
                    (
                        Some(2262),
                        format!(
                            "method `{name}` in `impl {trait_name}` is declared `unsafe`, but trait `{trait_name}` declares it as safe; must preserve the trait's `unsafe fn` boundary"
                        ),
                    )
                } else if required.flags.contains(DeclFlags::IS_UNSAFE)
                    && !actual.flags.contains(DeclFlags::IS_UNSAFE)
                {
                    (
                        Some(2262),
                        format!(
                            "trait method `{name}` must preserve the trait's `unsafe fn` boundary"
                        ),
                    )
                } else {
                    continue;
                };
                let span = file
                    .decl_to_item
                    .get(&method)
                    .and_then(|&idx| file.items.get(idx as usize))
                    .map_or(item.span, |it| it.span);
                let impl_file = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
                let diag = pt.fcu.diags.emit(
                    AnalUnit::impl_header(decl),
                    impl_file,
                    span,
                    Severity::Error,
                    code,
                    msg,
                );
                return Err(ElabError::Failed(diag));
            }
        }
    }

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
    let mut candidates = pt.fcu.impl_index.lookup_bucket(key.trait_id, key.head);
    candidates.extend(
        pt.fcu
            .impl_index
            .lookup_negative_bucket(key.trait_id, key.head),
    );
    candidates.extend(pt.fcu.hir.syntactic_impl_candidates(key.trait_id, key.head));
    candidates.sort();
    candidates.dedup();

    // Ensure every candidate impl header in this bucket is elaborated & coherence-checked.
    let mut valid_pos = Vec::with_capacity(candidates.len());
    let mut valid_neg = Vec::new();
    for impl_decl in candidates {
        if let Ok(hdr) = pt.ensure_impl_header(impl_decl, exec) {
            if hdr.named_impl.is_none() && hdr.trait_decl == key.trait_id {
                if pt.fcu.decls.is_negative_impl(impl_decl) {
                    valid_neg.push(impl_decl);
                } else {
                    valid_pos.push(impl_decl);
                }
            }
        }
    }
    pt.fcu
        .impl_index
        .publish_bucket(key.trait_id, key.head, valid_pos);
    if !valid_neg.is_empty() {
        pt.fcu
            .impl_index
            .publish_negative_bucket(key.trait_id, key.head, valid_neg);
    }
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
    let parent_kind = pt.fcu.decls.meta(parent_impl).map(|m| m.kind);
    if matches!(parent_kind, Some(DeclKind::CodeGenerator | DeclKind::Trait))
        && pt
            .fcu
            .decls
            .meta(decl)
            .is_some_and(|m| m.kind == DeclKind::AssocType)
        && matches!(&item.kind, OwnedItemKind::Associated(a) if a.default.is_some())
        && pt.ensure_decl_sig(decl, exec)?.sig == TermId::TYPE
    {
        // Trait headers have an implicit Self separate from clause parameters.
        // A strategy already includes Self in its type parameter array.
        // Publish both kinds of equation in the same construction frame:
        // [Self, clauses..., ordinary inputs...].
        let (types, ordinary) = if parent_kind == Some(DeclKind::Trait) {
            let header = *pt.ensure_trait_header(parent_impl, exec)?;
            let mut types = fcu_tyres::decode_param_decls(&pt.fcu.pool, header.type_params);
            types.insert(0, ParamDecl::ty());
            (types, SmallVec::new())
        } else {
            let sig = *pt.ensure_decl_sig(parent_impl, exec)?;
            (
                fcu_tyres::decode_param_decls(&pt.fcu.pool, sig.type_params),
                fcu_tyres::decode_param_decls(&pt.fcu.pool, sig.normal_params),
            )
        };
        for (idx, param) in types.iter().chain(ordinary.iter()).enumerate() {
            let sort = if idx < types.len() {
                param.sort
            } else {
                Sort::ComptimeValue
            };
            let bound = pt.fcu.pool.intern_term(
                pt.tid,
                &TermKey::Bound {
                    depth: 0,
                    index: idx as u32,
                    sort,
                },
            );
            if idx == 0 {
                scope.self_ty = Some(bound);
            }
            if let Some(name) = param.name.get() {
                scope.params.push((
                    pt.fcu.pool.sym_str(name).to_string(),
                    None,
                    bound,
                    param.domain,
                    sort,
                ));
            }
        }
    } else if let Ok(imp) = pt.ensure_impl_header(parent_impl, exec) {
        scope.self_ty = Some(imp.subject);
        let tparams = fcu_tyres::decode_param_decls(&pt.fcu.pool, imp.type_params);
        if let Some((_, pitem)) = exec.load_decl_hir(pt.fcu, parent_impl) {
            let p_clauses: &[OwnedClauseParam] = match &pitem.kind {
                OwnedItemKind::Impl(imp_def) => &imp_def.clause_params,
                OwnedItemKind::Trait(tr_def) => &tr_def.clause_params,
                _ => &[],
            };
            // Associated equations share the expanded impl binder with the
            // subject and methods, including renamed and specialized slots.
            let (opens, fixeds) =
                collect_effective_clauses_for_decl(pt.fcu, parent_impl, p_clauses, &tparams, 0);
            for cp in opens {
                let bound = pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::Bound {
                        depth: 0,
                        index: cp.open_index,
                        sort: cp.sort,
                    },
                );
                scope
                    .params
                    .push((cp.name, cp.def_id, bound, cp.domain, cp.sort));
            }
            for cp in fixeds {
                scope
                    .params
                    .push((cp.name, cp.def_id, cp.term, cp.domain, cp.sort));
            }
        }
    }
    let eq_term = match &item.kind {
        OwnedItemKind::Associated(a) => match a.default {
            Some(e) => {
                let raw = eval_type_expr(exec, pt, &file, e, &scope)?;
                if let TermData::ValListConcat {
                    ty: TermId::ANY_TYPE,
                    parts,
                } = pt.fcu.pool.view(raw)
                {
                    if let Ok(dom) = eval_type_expr(exec, pt, &file, a.ty, &scope)
                        && extract_list_elem_domain(pt, dom).is_some()
                    {
                        Some(pt.fcu.pool.intern_term(
                            pt.tid,
                            &TermKey::ValListConcat {
                                ty: dom,
                                parts: &parts,
                            },
                        ))
                    } else {
                        Some(raw)
                    }
                } else {
                    Some(raw)
                }
            }
            None => Some(eval_type_expr(exec, pt, &file, a.ty, &scope)?),
        },
        OwnedItemKind::TypeAlias { target, .. } => {
            Some(eval_type_expr(exec, pt, &file, *target, &scope)?)
        }
        _ => None,
    };

    if let Some(eq) = eq_term
        && eq != TermId::ANY_TYPE
    {
        let mut expects_type = matches!(item.kind, OwnedItemKind::TypeAlias { .. });
        if !expects_type
            && let OwnedItemKind::Associated(a) = &item.kind
            && a.default.is_some()
            && eval_type_expr(exec, pt, &file, a.ty, &scope).ok() == Some(TermId::TYPE)
        {
            expects_type = true;
        }
        if !expects_type
            && let Some(imp) = pt.fcu.decls.impls.get(parent_impl.0).copied()
            && imp.trait_decl != DeclId(u32::MAX)
            && let Some(my_name) = pt.fcu.decls.meta(decl).map(|m| m.name)
            && let Ok(th) = pt.ensure_trait_header(imp.trait_decl, exec).copied()
        {
            let trait_members = fcu_tyres::decode_decl_slice(&pt.fcu.pool, th.members);
            if let Some(tm) = trait_members
                .into_iter()
                .find(|&m| pt.fcu.decls.meta(m).is_some_and(|meta| meta.name == my_name))
                && pt.ensure_decl_sig(tm, exec).ok().map(|s| s.sig) == Some(TermId::TYPE)
            {
                expects_type = true;
            }
        }
        if expects_type && pt.fcu.pool.sort(eq) != Sort::Type {
            let val_s = crate::type_display::format_term(pt.fcu, eq);
            return Err(sig_error(
                pt.fcu,
                AnalUnit::trait_assoc(decl),
                file.file_id,
                item.span,
                format!(
                    "associated type `{}` expects a `Type`, got non-type value `{val_s}`",
                    item.name
                ),
            ));
        }
    }

    if let Some(eq) = eq_term
        && let Some(imp) = pt.fcu.decls.impls.get(parent_impl.0)
        && pt
            .fcu
            .decls
            .meta(decl)
            .is_some_and(|m| m.kind == DeclKind::AssocType)
    {
        let bounds = fcu_tyres::decode_impl_clauses(&pt.fcu.pool, imp.clauses);
        check_signature_projections(exec, pt, eq, &bounds.requirements, 0).map_err(|message| {
            sig_error(
                pt.fcu,
                AnalUnit::trait_assoc(decl),
                file.file_id,
                item.span,
                message,
            )
        })?;
    }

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
        | TermData::ComptimeFunction(inner)
        | TermData::AbiFunction { inner, .. } => match pt.fcu.pool.view(inner) {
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

pub(crate) fn extract_target_feature_strings(
    pool: &semantic_pool::SemanticPool,
    term: TermId,
    out: &mut Vec<String>,
) -> bool {
    match pool.view(term) {
        TermData::ValString(sym) => {
            for part in pool.sym_str(sym).split(',') {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
            }
            true
        }
        TermData::ValListConcat { parts, .. } => {
            for elem in parts {
                if !extract_target_feature_strings(pool, elem, out) {
                    return false;
                }
            }
            true
        }
        TermData::ValTuple(elems) => {
            for elem in elems {
                if !extract_target_feature_strings(pool, elem, out) {
                    return false;
                }
            }
            true
        }
        TermData::ValNominal { fields, .. } if fields.len() == 1 => {
            extract_target_feature_strings(pool, fields[0], out)
        }
        _ => false,
    }
}

/// Parse a single target-feature token (`"+avx2"`, `"sse4.2"`, `"-avx"`) into `(name, enabled)`.
pub(crate) fn normalize_target_feature_name(raw: &str) -> Result<(&str, bool), ()> {
    let trimmed = raw.trim();
    let (name, enabled) = if let Some(rest) = trimmed.strip_prefix('+') {
        (rest, true)
    } else if let Some(rest) = trimmed.strip_prefix('-') {
        (rest, false)
    } else {
        (trimmed, true)
    };
    if name.is_empty() {
        return Err(());
    }
    Ok((name, enabled))
}

/// Compile-time allowlist of valid LLVM target feature names per normalized target architecture
/// (DR-0017 Option A2: reject unknown or wrong-architecture feature names at check time).
pub(crate) fn is_known_target_feature_for_arch(arch: &str, feat: &str) -> bool {
    match arch {
        "x86_64" | "x86" => matches!(
            feat,
            "sse"
                | "sse2"
                | "sse3"
                | "ssse3"
                | "sse4.1"
                | "sse4.2"
                | "sse4a"
                | "avx"
                | "avx2"
                | "avx512f"
                | "avx512dq"
                | "avx512ifma"
                | "avx512pf"
                | "avx512er"
                | "avx512cd"
                | "avx512bw"
                | "avx512vl"
                | "avx512vbmi"
                | "avx512vbmi2"
                | "avx512vnni"
                | "avx512bitalg"
                | "avx512vpopcntdq"
                | "avx512bf16"
                | "avx512fp16"
                | "avx512vp2intersect"
                | "avxvnni"
                | "avxifma"
                | "avxneconvert"
                | "avxvnniint8"
                | "avxvnniint16"
                | "fma"
                | "f16c"
                | "bmi1"
                | "bmi2"
                | "lzcnt"
                | "popcnt"
                | "tbm"
                | "adx"
                | "aes"
                | "pclmulqdq"
                | "sha"
                | "sha512"
                | "sm3"
                | "sm4"
                | "vaes"
                | "vpclmulqdq"
                | "gfni"
                | "rdrnd"
                | "rdseed"
                | "rtm"
                | "xsave"
                | "xsaveopt"
                | "xsavec"
                | "xsaves"
                | "movbe"
                | "fxsr"
                | "cmpxchg16b"
                | "lahfsahf"
                | "ermsb"
                | "fsgsbase"
                | "prfchw"
                | "clflushopt"
                | "clwb"
                | "clzero"
                | "mwaitx"
                | "waitpkg"
                | "serialize"
                | "tsxldtrk"
                | "amx-tile"
                | "amx-int8"
                | "amx-bf16"
                | "amx-fp16"
                | "amx-complex"
                | "kl"
                | "widekl"
                | "cmpccxadd"
                | "raoint"
                | "x87"
                | "mmx"
                | "cx8"
        ),
        "aarch64" => matches!(
            feat,
            "neon"
                | "fp"
                | "fp16"
                | "fp16fml"
                | "dotprod"
                | "i8mm"
                | "bf16"
                | "f32mm"
                | "f64mm"
                | "sve"
                | "sve2"
                | "sve2-aes"
                | "sve2-bitperm"
                | "sve2-sha3"
                | "sve2-sm4"
                | "sme"
                | "sme-i16i64"
                | "sme-f64f64"
                | "sme2"
                | "aes"
                | "sha2"
                | "sha3"
                | "sm4"
                | "pmull"
                | "crc"
                | "lse"
                | "lse2"
                | "lse128"
                | "rcpc"
                | "rcpc2"
                | "rcpc3"
                | "rdm"
                | "fcma"
                | "jsconv"
                | "frintts"
                | "fhm"
                | "dit"
                | "dpb"
                | "dpb2"
                | "flagm"
                | "flagm2"
                | "paca"
                | "pacg"
                | "bti"
                | "mte"
                | "rand"
                | "sb"
                | "ssbs"
                | "tme"
                | "wfxt"
                | "cssc"
                | "hbc"
                | "mops"
                | "pan"
                | "vh"
                | "lor"
        ),
        "arm" => matches!(
            feat,
            "neon"
                | "vfp2"
                | "vfp3"
                | "vfp4"
                | "fp-armv8"
                | "fp16"
                | "dotprod"
                | "i8mm"
                | "aes"
                | "sha2"
                | "crc"
                | "dsp"
                | "thumb2"
                | "v5te"
                | "v6"
                | "v6k"
                | "v6t2"
                | "v7"
                | "v8"
                | "mclass"
                | "rclass"
                | "aclass"
                | "d32"
        ),
        "riscv64" | "riscv32" => matches!(
            feat,
            "m" | "a"
                | "f"
                | "d"
                | "c"
                | "v"
                | "zba"
                | "zbb"
                | "zbc"
                | "zbs"
                | "zbkb"
                | "zbkc"
                | "zbkx"
                | "zk"
                | "zkn"
                | "zknd"
                | "zkne"
                | "zknh"
                | "zkr"
                | "zks"
                | "zksed"
                | "zksh"
                | "zkt"
                | "zfh"
                | "zfhmin"
                | "zfinx"
                | "zdinx"
                | "zhinx"
                | "zhinxmin"
                | "zfa"
                | "zvfh"
                | "zvfhmin"
                | "zve32x"
                | "zve32f"
                | "zve64x"
                | "zve64f"
                | "zve64d"
                | "zicond"
                | "zicbom"
                | "zicboz"
                | "zicbop"
                | "zihintpause"
                | "zihintntl"
                | "zawrs"
                | "ztso"
        ),
        "wasm32" | "wasm64" => matches!(
            feat,
            "simd128"
                | "relaxed-simd"
                | "bulk-memory"
                | "mutable-globals"
                | "nontrapping-fptoint"
                | "sign-ext"
                | "atomics"
                | "tail-call"
                | "multivalue"
                | "reference-types"
                | "exception-handling"
                | "extended-const"
                | "memory64"
        ),
        _ => false,
    }
}

pub(crate) fn expand_target_feature_implications(
    arch: &str,
    feat: &str,
    out: &mut rustc_hash::FxHashSet<String>,
) {
    if !out.insert(feat.to_string()) {
        return;
    }
    let implied: &[&str] = match (arch, feat) {
        ("x86_64" | "x86", "avx512fp16") => &["avx512bw", "avx512vl", "avx512dq", "avx512f"],
        (
            "x86_64" | "x86",
            "avx512bw" | "avx512dq" | "avx512vl" | "avx512cd" | "avx512vbmi" | "avx512vbmi2"
            | "avx512vnni" | "avx512bitalg" | "avx512vpopcntdq" | "avx512bf16" | "avx512ifma",
        ) => &["avx512f"],
        ("x86_64" | "x86", "avx512f") => &["avx2", "fma", "f16c"],
        ("x86_64" | "x86", "avx2" | "fma" | "f16c" | "avxvnni") => &["avx"],
        ("x86_64" | "x86", "avx") => &["sse4.2"],
        ("x86_64" | "x86", "sse4.2") => &["sse4.1"],
        ("x86_64" | "x86", "sse4.1") => &["ssse3"],
        ("x86_64" | "x86", "ssse3") => &["sse3"],
        ("x86_64" | "x86", "sse3") => &["sse2"],
        ("x86_64" | "x86", "sse2") => &["sse"],
        ("aarch64", "sve2") => &["sve"],
        ("aarch64", "sve") => &["fp16", "neon"],
        (
            "aarch64",
            "fp16" | "fp16fml" | "dotprod" | "i8mm" | "bf16" | "aes" | "sha2" | "sha3" | "sm4",
        ) => &["neon"],
        ("aarch64", "neon") => &["fp"],
        _ => &[],
    };
    for &imp in implied {
        expand_target_feature_implications(arch, imp, out);
    }
}

/// Return the set of target features guaranteed available in every function on `fcu`'s target.
pub(crate) fn baseline_target_features(fcu: &fcu::Fcu) -> rustc_hash::FxHashSet<String> {
    let arch = fcu.target_arch.as_str();
    let mut set = rustc_hash::FxHashSet::default();
    match arch {
        "x86_64" => {
            for base in ["sse", "sse2", "fxsr"] {
                expand_target_feature_implications(arch, base, &mut set);
            }
        }
        "aarch64" => {
            for base in ["fp", "neon"] {
                expand_target_feature_implications(arch, base, &mut set);
            }
        }
        _ => {}
    }
    for (fname, enabled) in &fcu.target_features {
        if let Ok((name, flag)) = normalize_target_feature_name(fname) {
            if *enabled && flag {
                expand_target_feature_implications(arch, name, &mut set);
            } else {
                set.remove(name);
            }
        }
    }
    set
}

/// Return enabled target features required by `callee` that are not satisfied by
/// `caller.features ∪ target.baseline_features` (DR-0017 Option A + A2).
pub(crate) fn missing_target_features_for_callee(
    fcu: &fcu::Fcu,
    caller: Option<DeclId>,
    callee: DeclId,
) -> Vec<String> {
    let Some(callee_raw) = fcu.decls.target_features(callee) else {
        return Vec::new();
    };
    let arch = fcu.target_arch.as_str();
    let mut available = baseline_target_features(fcu);
    if let Some(caller_decl) = caller
        && let Some(caller_raw) = fcu.decls.target_features(caller_decl)
    {
        for part in caller_raw.split(',') {
            if let Ok((name, true)) = normalize_target_feature_name(part) {
                expand_target_feature_implications(arch, name, &mut available);
            }
        }
    }
    let mut missing = Vec::new();
    for part in callee_raw.split(',') {
        if let Ok((name, true)) = normalize_target_feature_name(part)
            && !available.contains(name)
            && !missing.iter().any(|m| m == name)
        {
            missing.push(name.to_string());
        }
    }
    missing
}

pub(crate) fn check_target_feature_inline_conflict(
    fcu: &fcu::Fcu,
    unit: AnalUnit,
    file_id: fcu::FileId,
    span: SourceSpan,
    decl: DeclId,
    attrs: DeclAttrBits,
) -> ElabResult<()> {
    if attrs.contains(DeclAttrBits::INLINE_ALWAYS) {
        let mut portable_base = rustc_hash::FxHashSet::default();
        let arch = fcu.target_arch.as_str();
        match arch {
            "x86_64" => {
                for base in ["sse", "sse2", "fxsr"] {
                    expand_target_feature_implications(arch, base, &mut portable_base);
                }
            }
            "aarch64" => {
                for base in ["fp", "neon"] {
                    expand_target_feature_implications(arch, base, &mut portable_base);
                }
            }
            _ => {}
        }
        let mut extra: Vec<String> = fcu
            .decls
            .target_features(decl)
            .into_iter()
            .filter(|f| !portable_base.contains(f.as_str()))
            .collect();
        if extra.is_empty() {
            extra = missing_target_features_for_callee(fcu, None, decl);
        }
        if !extra.is_empty() {
            return Err(sig_error(
                fcu,
                unit,
                file_id,
                span,
                format!(
                    "`^attrs.compilation.inline_always` cannot be combined with extra `^attrs.compilation.target_feature` (`{}`)",
                    extra.join(", ")
                ),
            ));
        }
    }
    Ok(())
}

fn extract_pipeline_projection_decl(
    pool: &semantic_pool::SemanticPool,
    term: TermId,
) -> Option<DeclId> {
    match pool.view(term) {
        TermData::ValFunction { decl, .. } => Some(decl),
        TermData::ValMethod { member, .. } => Some(member),
        TermData::ValNominal { fields, .. } if fields.len() == 1 => {
            extract_pipeline_projection_decl(pool, fields[0])
        }
        _ => None,
    }
}

pub(crate) fn validate_evaluated_attributes(
    pt: &PerThread<'_>,
    file: &OwnedFileHir,
    decl: DeclId,
    item: &crate::hir_repr::OwnedItem,
    entries: &[(fcu::SymId, TermId, TermId)],
    spans: &[SourceSpan],
) -> ElabResult<()> {
    let unit = AnalUnit::decl_attributes(decl);
    let has = |key: &str| {
        entries
            .iter()
            .any(|&(name, _, _)| pt.fcu.pool.sym_str(name) == key)
    };
    for (&(ksym, _, vterm), &span) in entries.iter().zip(spans) {
        let k = pt.fcu.pool.sym_str(ksym);
        let reject = |msg: &str| sig_error(pt.fcu, unit, file.file_id, span, msg);
        let runtime_fn = matches!(&item.kind, OwnedItemKind::Fn(sig, _) | OwnedItemKind::FnDeclaration(sig) if !sig.modifiers.is_comptime);
        let module = matches!(item.kind, OwnedItemKind::Mod { .. });
        let data = matches!(item.kind, OwnedItemKind::Static { .. });
        match k {
            "__flurry_intrinsic_enum" if !matches!(item.kind, OwnedItemKind::Enum(_)) => {
                return Err(reject("intrinsic_enum is only valid on enum declarations"));
            }
            "__flurry_direct_passing" if !matches!(item.kind, OwnedItemKind::Effect(..)) => {
                return Err(reject("direct_passing is only valid on effect operations"));
            }
            "__flurry_volatile"
                if !data
                    && !matches!(
                        item.kind,
                        OwnedItemKind::Struct(_) | OwnedItemKind::Newtype { .. }
                    ) =>
            {
                return Err(reject(
                    "volatile is only valid on structs, newtypes, fields or statics",
                ));
            }
            "__flurry_inline_always"
            | "__flurry_inline_never"
            | "__flurry_cold"
            | "__flurry_target_feature"
                if !runtime_fn =>
            {
                return Err(reject(
                    "compilation attribute is only valid on runtime function declarations",
                ));
            }
            "__flurry_inline_always" if has("__flurry_inline_never") => {
                return Err(reject(
                    "inline_always and inline_never are mutually exclusive",
                ));
            }
            "__flurry_purity" if !runtime_fn => {
                return Err(reject(
                    "`^attrs.purity` attribute is only valid on runtime function declarations",
                ));
            }
            "__flurry_purity"
                if !matches!(
                    pt.fcu.pool.view(vterm),
                    TermData::ValSymbol(s)
                        if matches!(
                            pt.fcu.pool.sym_str(s),
                            "p0" | "p1" | "p2" | "p3" | "p4" | "p5"
                        )
                ) =>
            {
                return Err(reject(
                    "`__flurry_purity` value must be one of `.p0`, `.p1`, `.p2`, `.p3`, `.p4`, or `.p5`",
                ));
            }
            "__flurry_stable_since" if !matches!(pt.fcu.pool.view(vterm), TermData::ValString(s) if comptime_vm::reflection::is_valid_semver(pt.fcu.pool.sym_str(s))) =>
            {
                return Err(reject("stable_since requires a valid SemVer string"));
            }
            "__flurry_experimental" if has("__flurry_stable") || has("__flurry_stable_since") => {
                return Err(reject(
                    "experimental and stable attributes are mutually exclusive",
                ));
            }
            "__flurry_deprecated_since" | "__flurry_deprecated_reason"
                if !has("__flurry_deprecated") =>
            {
                return Err(reject("deprecation details require a deprecated marker"));
            }
            "__flurry_enum_base_type"
            | "__flurry_enum_width"
            | "__flurry_enum_discrete_tag"
            | "__flurry_enum_dst"
                if !matches!(item.kind, OwnedItemKind::Enum(_)) =>
            {
                return Err(reject(
                    "enum representation attributes require an enum declaration",
                ));
            }
            "__flurry_codegen_max_frame"
                if (!module && !runtime_fn)
                    || !matches!(pt.fcu.pool.view(vterm), TermData::ValInt(big) if big.to_u64().is_some_and(|v| v > 0)) =>
            {
                return Err(reject(
                    "max_frame requires a positive byte limit on a runtime function or module",
                ));
            }
            "__flurry_naked" if !matches!(&item.kind, OwnedItemKind::Fn(sig, _) | OwnedItemKind::FnDeclaration(sig) if sig.modifiers.is_unsafe && !sig.modifiers.is_comptime) =>
            {
                return Err(reject("naked requires an unsafe runtime function"));
            }
            "__flurry_pipeline_hydrate_group"
            | "__flurry_pipeline_section"
            | "__flurry_pipeline_align_section"
                if !runtime_fn && !data && !module =>
            {
                return Err(reject(
                    "placement requires a runtime function, static or module",
                ));
            }
            "__flurry_pipeline_align_section" if !matches!(pt.fcu.pool.view(vterm), TermData::ValInt(big) if big.to_u64().is_some_and(|v| v.is_power_of_two() && v <= 1<<29)) =>
            {
                return Err(reject(
                    "align_section requires power-of-two alignment in 1..=2^29",
                ));
            }
            "__flurry_pipeline_schedule"
            | "__flurry_pipeline_with_pass"
            | "__flurry_pipeline_with_rules"
            | "__flurry_pipeline_joint_ra_sched"
            | "__flurry_pipeline_multiversion"
                if !runtime_fn && !module =>
            {
                return Err(reject(
                    "pipeline request requires a runtime function or module",
                ));
            }
            _ => {}
        }
        if k == "__flurry_packed_mode" {
            if !matches!(item.kind, OwnedItemKind::Struct(_)) {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    "packed layout attribute is only valid on struct declarations",
                ));
            }
            let mode_ok = matches!(
                pt.fcu.pool.view(vterm),
                TermData::ValSymbol(s)
                    if matches!(pt.fcu.pool.sym_str(s), "byte" | "bit")
            );
            if !mode_ok {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    "unsupported `__flurry_packed_mode` value (expected `.byte` or `.bit`)",
                ));
            }
        }
        if k == "__flurry_align" {
            const MAX_ALIGN_BYTES: u64 = 1u64 << 29;
            let is_nominal = matches!(
                item.kind,
                OwnedItemKind::Struct(_)
                    | OwnedItemKind::Enum(_)
                    | OwnedItemKind::Union(_)
                    | OwnedItemKind::Newtype { .. }
            );
            if !is_nominal {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    "`^attrs.layout.align(...)` is only valid on struct, enum, union, or newtype declarations",
                ));
            }
            let align_ok = matches!(
                pt.fcu.pool.view(vterm),
                TermData::ValInt(big)
                    if big.to_u64().is_some_and(|v| {
                        v > 0 && v.is_power_of_two() && v <= MAX_ALIGN_BYTES
                    })
            );
            if !align_ok {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    "`^attrs.layout.align(...)` requires a power-of-two byte alignment in `1..=2^29`",
                ));
            }
        }
        if k == "__flurry_pipeline"
            && !matches!(
                &item.kind,
                OwnedItemKind::Fn(sig, _) | OwnedItemKind::FnDeclaration(sig)
                    if sig.modifiers.is_comptime
            )
        {
            return Err(sig_error(
                pt.fcu,
                unit,
                file.file_id,
                span,
                "`^attrs.compilation.pipeline` attribute is only valid on `comptime fn` declarations",
            ));
        }
        if k == "__flurry_abi" {
            let is_runtime_fn = matches!(
                &item.kind,
                OwnedItemKind::Fn(sig, _) | OwnedItemKind::FnDeclaration(sig)
                    if !sig.modifiers.is_comptime
            );
            let is_struct_or_union = matches!(
                &item.kind,
                OwnedItemKind::Struct(_) | OwnedItemKind::Union(_)
            );
            if !is_runtime_fn && !is_struct_or_union {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    "`^attrs.abi` attribute is only valid on runtime function, struct, or union declarations",
                ));
            }
            let abi_ok = match pt.fcu.pool.view(vterm) {
                TermData::ValSymbol(asym) => {
                    let name = pt.fcu.pool.sym_str(asym);
                    if is_struct_or_union {
                        name == "c"
                    } else {
                        matches!(name, "c" | "system" | "stdcall" | "win64" | "sysv64")
                    }
                }
                _ => false,
            };
            if !abi_ok {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    if is_struct_or_union {
                        "unsupported layout ABI in `^attrs.abi` on struct/union (expected `.c`)"
                    } else {
                        "unsupported calling convention in `^attrs.abi` (expected `.c`, `.system`, `.stdcall`, `.win64`, or `.sysv64`)"
                    },
                ));
            }
        }
        if k == "__flurry_target_feature" {
            let is_fn = matches!(
                &item.kind,
                OwnedItemKind::Fn(_, _) | OwnedItemKind::FnDeclaration(_)
            );
            if !is_fn {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    "`^attrs.compilation.target_feature` attribute is only valid on applicable runtime declarations",
                ));
            }
            let mut feats = Vec::new();
            if !extract_target_feature_strings(&pt.fcu.pool, vterm, &mut feats) || feats.is_empty()
            {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    "`__flurry_target_feature` value must be a non-empty `str` or list of `str` feature names",
                ));
            }
            let arch = pt.fcu.target_arch.as_str();
            let has_inline_always = entries.iter().any(|&(name, _, v)| {
                pt.fcu.pool.sym_str(name) == "__flurry_inline_always"
                    && matches!(pt.fcu.pool.view(v), TermData::ValBool(true))
            });
            let baseline = if has_inline_always {
                Some(baseline_target_features(pt.fcu))
            } else {
                None
            };
            for raw in &feats {
                match normalize_target_feature_name(raw) {
                    Ok((name, enabled)) if is_known_target_feature_for_arch(arch, name) => {
                        if enabled
                            && let Some(ref base) = baseline
                            && !base.contains(name)
                        {
                            return Err(sig_error(
                                pt.fcu,
                                unit,
                                file.file_id,
                                span,
                                format!(
                                    "`^attrs.compilation.inline_always` cannot be combined with extra `^attrs.compilation.target_feature` (`{name}`)"
                                ),
                            ));
                        }
                    }
                    _ => {
                        return Err(sig_error(
                            pt.fcu,
                            unit,
                            file.file_id,
                            span,
                            format!(
                                "unknown or unsupported target feature `{raw}` for target architecture `{arch}`"
                            ),
                        ));
                    }
                }
            }
        }
        if k == "__flurry_pipeline_profile" {
            let is_fn = runtime_fn || module;
            if !is_fn {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    "`__flurry_pipeline_profile` attribute is only valid on applicable runtime declarations",
                ));
            }
            let valid_profile = matches!(
                pt.fcu.pool.view(vterm),
                TermData::ValSymbol(psym)
                    if matches!(
                        pt.fcu.pool.sym_str(psym),
                        "debug" | "o1" | "release_safe" | "max_opt" | "release_small"
                    )
            );
            if !valid_profile {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    "`__flurry_pipeline_profile` value must be one of `.debug`, `.o1`, `.release_safe`, `.max_opt`, or `.release_small`",
                ));
            }
        }
        if k == "__flurry_pipeline_projection" {
            let is_fn = runtime_fn || module || data;
            if !is_fn {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    "`__flurry_pipeline_projection` attribute is only valid on applicable runtime declarations",
                ));
            }
            let cb_ok = extract_pipeline_projection_decl(&pt.fcu.pool, vterm).is_some()
                || matches!(
                    pt.fcu.pool.view(vterm),
                    TermData::ValClosure { .. } | TermData::ValClosureSnapshot { .. }
                );
            if !cb_ok {
                return Err(sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    span,
                    "`__flurry_pipeline_projection` value must be a function callback",
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn attribute_bits(pt: &PerThread<'_>, decl: DeclId, obj: TermId) -> DeclAttrBits {
    let mut bits = DeclAttrBits::empty();
    if let TermData::ValRecord(entries) = pt.fcu.pool.view(obj) {
        let pairs: SmallVec<[(fcu::SymId, TermId); 8]> = entries.into_iter().collect();
        for (ksym, vterm) in pairs {
            match pt.fcu.pool.sym_str(ksym) {
                "__flurry_abi" => {
                    if let TermData::ValSymbol(sym) = pt.fcu.pool.view(vterm) {
                        let convention = match pt.fcu.pool.sym_str(sym) {
                            "c" => DeclAttrBits::empty(),
                            "system" => DeclAttrBits::ABI_SYSTEM,
                            "stdcall" => DeclAttrBits::ABI_STDCALL,
                            "win64" => DeclAttrBits::ABI_WIN64,
                            "sysv64" => DeclAttrBits::ABI_SYSV64,
                            _ => continue,
                        };
                        bits |= DeclAttrBits::ABI_C | convention;
                    }
                }
                "__flurry_value_receiver" => {
                    if matches!(pt.fcu.pool.view(vterm), TermData::ValBool(true)) {
                        bits |= DeclAttrBits::VALUE_RECEIVER;
                    }
                }
                "__flurry_inline_always" => {
                    if matches!(pt.fcu.pool.view(vterm), TermData::ValBool(true)) {
                        bits |= DeclAttrBits::INLINE_ALWAYS;
                    }
                }
                "__flurry_inline_never" => {
                    if matches!(pt.fcu.pool.view(vterm), TermData::ValBool(true)) {
                        bits |= DeclAttrBits::INLINE_NEVER;
                    }
                }
                "__flurry_cold" => {
                    if matches!(pt.fcu.pool.view(vterm), TermData::ValBool(true)) {
                        bits |= DeclAttrBits::COLD;
                    }
                }
                "__flurry_export" => match pt.fcu.pool.view(vterm) {
                    TermData::ValBool(true) | TermData::ValString(_) | TermData::ValSymbol(_) => {
                        bits |= DeclAttrBits::NO_MANGLE | DeclAttrBits::EXPORT_C;
                    }
                    _ => {}
                },
                "__flurry_deprecated" => {
                    if matches!(pt.fcu.pool.view(vterm), TermData::ValBool(true)) {
                        bits |= DeclAttrBits::DEPRECATED;
                    }
                }
                "__flurry_derivation_default" => {
                    if matches!(pt.fcu.pool.view(vterm), TermData::ValBool(true)) {
                        bits |= DeclAttrBits::DERIVE_STRATEGY;
                    }
                }
                "__flurry_pipeline" => {
                    if matches!(pt.fcu.pool.view(vterm), TermData::ValBool(true)) {
                        bits |= DeclAttrBits::PIPELINE;
                    }
                }
                "__flurry_direct_passing" => bits |= DeclAttrBits::DIRECT_PASSING,
                "__flurry_volatile" => bits |= DeclAttrBits::VOLATILE,
                "__flurry_pipeline_projection" => {
                    if let Some(cb_decl) = extract_pipeline_projection_decl(&pt.fcu.pool, vterm) {
                        pt.fcu.decls.set_pipeline_projection(decl, cb_decl);
                    }
                }
                "__flurry_purity" => {
                    if let TermData::ValSymbol(psym) = pt.fcu.pool.view(vterm) {
                        match pt.fcu.pool.sym_str(psym) {
                            "p0" => bits |= DeclAttrBits::PURITY_P0,
                            "p1" => bits |= DeclAttrBits::PURITY_P1,
                            "p2" => bits |= DeclAttrBits::PURITY_P2,
                            "p3" => bits |= DeclAttrBits::PURITY_P3,
                            "p4" => bits |= DeclAttrBits::PURITY_P4,
                            "p5" => bits |= DeclAttrBits::PURITY_P5,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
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
        OwnedExprKind::NFApplication(head, _) => resolve_expr_to_decl(pt, file, *head),
        OwnedExprKind::Projection(base, name) => {
            // Module-qualified declaration path (e.g. `builtin.mem.transmute`, `builtin.bindings.tuple_concat`):
            // collect dotted identifier chain and walk `packages` -> `modules` -> `exports` first,
            // falling back to module/prelude export lookup.
            let mut segs: SmallVec<[&str; 4]> = SmallVec::new();
            segs.push(name.as_str());
            let mut cur_e = *base;
            let mut is_mod_chain = false;
            loop {
                match &file.expr(cur_e).kind {
                    OwnedExprKind::Projection(inner, seg) => {
                        segs.push(seg.as_str());
                        cur_e = *inner;
                    }
                    OwnedExprKind::UnresolvedIdent(root) => {
                        segs.push(root.as_str());
                        is_mod_chain = true;
                        break;
                    }
                    OwnedExprKind::Path { segments, .. } => {
                        for s in segments.iter().rev() {
                            segs.push(s.name.as_str());
                        }
                        is_mod_chain = true;
                        break;
                    }
                    OwnedExprKind::ResolvedDef { name: rname, .. } => {
                        segs.push(rname.as_str());
                        is_mod_chain = true;
                        break;
                    }
                    _ => break,
                }
            }
            if is_mod_chain {
                segs.reverse();
                if segs.len() >= 2 {
                    let root_sym = pt.fcu.pool.intern_sym(pt.tid, segs[0]);
                    let start_mod = pt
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
                        });
                    if let Some(mut cur_mod) = start_mod {
                        let mut ok = true;
                        for mid in &segs[1..segs.len() - 1] {
                            let ms = pt.fcu.pool.intern_sym(pt.tid, mid);
                            if let Some(child) = pt.fcu.modules.find_child(cur_mod, ms) {
                                cur_mod = child;
                            } else {
                                ok = false;
                                break;
                            }
                        }
                        if ok {
                            let leaf_sym = pt.fcu.pool.intern_sym(pt.tid, segs[segs.len() - 1]);
                            if let Some(d) = pt.fcu.modules.lookup_export(cur_mod, leaf_sym) {
                                return Some(d);
                            }
                        }
                    }
                }
                if let Some(base_decl) = resolve_expr_to_decl(pt, file, *base) {
                    let sym = pt.fcu.pool.intern_sym(pt.tid, name);
                    let cands = lookup_inherent_for_head(
                        pt.fcu,
                        pt.tid,
                        fcu::TypeHeadKey::nominal(base_decl),
                        sym,
                    );
                    if let [method] = cands.as_slice() {
                        return Some(*method);
                    }
                }
                let sym = pt.fcu.pool.intern_sym(pt.tid, name);
                if let Some(d) = lookup_module_or_prelude_export(pt, file.module, file.pkg, sym) {
                    return Some(d);
                }
            }
            None
        }
        _ => None,
    }
}

pub fn resolve_path_in_fcu(
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    segments: &[crate::hir_repr::OwnedPathSegment],
) -> Option<DeclId> {
    if segments.len() >= 2 {
        let root_sym = pt.fcu.pool.intern_sym(pt.tid, &segments[0].name);
        let start_mod = pt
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
            });
        if let Some(mut cur_mod) = start_mod {
            let mut ok = true;
            for mid in &segments[1..segments.len() - 1] {
                let ms = pt.fcu.pool.intern_sym(pt.tid, &mid.name);
                if let Some(child) = pt.fcu.modules.find_child(cur_mod, ms) {
                    cur_mod = child;
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                let leaf_sym = pt
                    .fcu
                    .pool
                    .intern_sym(pt.tid, &segments[segments.len() - 1].name);
                if let Some(d) = pt.fcu.modules.lookup_export(cur_mod, leaf_sym) {
                    return Some(d);
                }
            }
        }
    }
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
        if pt.fcu.packages.is_builtin_impl_exempt(p)
            && let Some(mod_id) = pt.fcu.packages.root_module(p)
            && let Some(d) = pt.fcu.modules.lookup_export(mod_id, sym)
        {
            return Some(d);
        }
    }
    None
}

fn fingerprint_decl_sig(
    pool: &semantic_pool::SemanticPool,
    sig: &DeclSigData,
    catch_slot: Option<u32>,
) -> u128 {
    let mut h = flurry_hash::Sha256::new();
    h.update(b"fcu-decl-sig-v3:");
    h.update(&catch_slot.unwrap_or(u32::MAX).to_le_bytes());
    let guarantees = pool.extra_slice(sig.result_guarantees);
    h.update(&(guarantees.len() as u32).to_le_bytes());
    for &word in guarantees {
        h.update(&word.to_le_bytes());
    }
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

/// Validate that a type appearing in a CMTT runtime code interface (`<ctx |- T>` or `<S -| out>`)
/// does not contain comptime-only storage (`Type`, `Integer`, `Float`, `Object`, `comptime fn`),
/// including transitively through `newtype`, `struct`, `enum`, optional, pointer, tuple, or fn types.
pub fn validate_cmtt_runtime_interface_type(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    ty: TermId,
    span: fcu::SourceSpan,
) -> ElabResult<()> {
    let mut visited = Vec::<DeclId>::new();
    validate_cmtt_runtime_type_rec(exec, pt, ty, span, 0, &mut visited)
}

fn validate_cmtt_runtime_type_rec(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    ty: TermId,
    span: fcu::SourceSpan,
    depth: u32,
    visited: &mut Vec<DeclId>,
) -> ElabResult<()> {
    if depth > 16 {
        return Ok(());
    }
    let view = pt.fcu.pool.view(ty);
    match view {
        TermData::Primitive(
            Primitive::Type | Primitive::Integer | Primitive::Float | Primitive::Object,
        ) => {
            return Err(sig_error(
                pt.fcu,
                pt.active_unit,
                fcu::FileId(0),
                span,
                "comptime-only storage cannot appear in a runtime code interface",
            ));
        }
        TermData::ComptimeFunction(_) | TermData::NormalFormFunction { .. } => {
            return Err(sig_error(
                pt.fcu,
                pt.active_unit,
                fcu::FileId(0),
                span,
                "comptime function type cannot appear in a runtime code interface",
            ));
        }
        TermData::Optional(inner) | TermData::Pointer(inner) | TermData::Lift(inner) => {
            validate_cmtt_runtime_type_rec(exec, pt, inner, span, depth + 1, visited)?;
        }
        TermData::Tuple(elems) => {
            let es: SmallVec<[TermId; 8]> = elems.into_iter().collect();
            for e in es {
                validate_cmtt_runtime_type_rec(exec, pt, e, span, depth + 1, visited)?;
            }
        }
        TermData::Function { params, result } => {
            let ps: SmallVec<[TermId; 8]> = params.iter().map(|p| p.ty).collect();
            for pty in ps {
                validate_cmtt_runtime_type_rec(exec, pt, pty, span, depth + 1, visited)?;
            }
            validate_cmtt_runtime_type_rec(exec, pt, result, span, depth + 1, visited)?;
        }
        TermData::PureFunction(inner)
        | TermData::UnsafeFunction(inner)
        | TermData::AbiFunction { inner, .. }
        | TermData::Computation { result: inner, .. } => {
            validate_cmtt_runtime_type_rec(exec, pt, inner, span, depth + 1, visited)?;
        }
        TermData::ErrorResult { errors, result } => {
            let errs: SmallVec<[TermId; 4]> = errors.into_iter().collect();
            for e in errs {
                validate_cmtt_runtime_type_rec(exec, pt, e, span, depth + 1, visited)?;
            }
            validate_cmtt_runtime_type_rec(exec, pt, result, span, depth + 1, visited)?;
        }
        TermData::Nominal { decl, args } => {
            if visited.contains(&decl) {
                return Ok(());
            }
            let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
            if let Ok(hdr) = pt.ensure_nominal_header(decl, exec).copied() {
                if hdr.is_comptime_only {
                    return Err(sig_error(
                        pt.fcu,
                        pt.active_unit,
                        fcu::FileId(0),
                        span,
                        "comptime-only nominal storage cannot appear in a runtime code interface",
                    ));
                }
                visited.push(decl);
                let field_specs = comptime_vm::decode_nominal_fields(&pt.fcu.pool, hdr.fields);
                for f in field_specs {
                    let fty = if arg_vec.is_empty() {
                        f.ty
                    } else {
                        semantic_pool::subst_term(&pt.fcu.pool, pt.tid, f.ty, 0, &arg_vec)
                    };
                    validate_cmtt_runtime_type_rec(exec, pt, fty, span, depth + 1, visited)?;
                }
                let variant_specs =
                    comptime_vm::decode_nominal_variants(&pt.fcu.pool, hdr.variants);
                for v in variant_specs {
                    for f in v.fields {
                        let fty = if arg_vec.is_empty() {
                            f.ty
                        } else {
                            semantic_pool::subst_term(&pt.fcu.pool, pt.tid, f.ty, 0, &arg_vec)
                        };
                        validate_cmtt_runtime_type_rec(exec, pt, fty, span, depth + 1, visited)?;
                    }
                }
                visited.pop();
            }
        }
        _ => {}
    }
    Ok(())
}

fn sig_expr_head_name<'a>(file: &'a OwnedFileHir, expr: OwnedExprId) -> Option<&'a str> {
    if expr.is_none() {
        return None;
    }
    match &file.expr(expr).kind {
        OwnedExprKind::UnresolvedIdent(n) => Some(n.as_str()),
        OwnedExprKind::ResolvedDef { name, .. } => Some(name.as_str()),
        OwnedExprKind::Path { segments, .. } => segments.last().map(|s| s.name.as_str()),
        OwnedExprKind::Projection(_, n) => Some(n.as_str()),
        OwnedExprKind::NFApplication(h, _) => sig_expr_head_name(file, *h),
        _ => None,
    }
}

fn sig_expr_root_param(file: &OwnedFileHir, mut expr: OwnedExprId, params: &[&str]) -> Option<u32> {
    loop {
        if expr.is_none() {
            return None;
        }
        match &file.expr(expr).kind {
            OwnedExprKind::SelfValue => {
                return params.iter().position(|&p| p == "self").map(|i| i as u32);
            }
            OwnedExprKind::UnresolvedIdent(n)
            | OwnedExprKind::ResolvedLocal(n, _)
            | OwnedExprKind::ResolvedFnParam(n, _) => {
                return params
                    .iter()
                    .position(|&p| p == n.as_str())
                    .map(|i| i as u32);
            }
            OwnedExprKind::ResolvedDef { name, .. } => {
                return params
                    .iter()
                    .position(|&p| p == name.as_str())
                    .map(|i| i as u32);
            }
            OwnedExprKind::Path { segments, .. } if segments.len() == 1 => {
                let n = segments[0].name.as_str();
                return params.iter().position(|&p| p == n).map(|i| i as u32);
            }
            OwnedExprKind::Projection(base, _)
            | OwnedExprKind::Deref(base)
            | OwnedExprKind::Ref(base)
            | OwnedExprKind::TakeCell(base)
            | OwnedExprKind::TakeReach(base)
            | OwnedExprKind::TakeRefCell { target: base, .. } => {
                expr = *base;
            }
            OwnedExprKind::Application(base, args)
            | OwnedExprKind::ExtendedApplication(base, args) => {
                if let Some(slot) = sig_expr_root_param(file, *base, params) {
                    return Some(slot);
                }
                for a in args {
                    let ae = match a {
                        crate::hir_repr::OwnedArg::Positional(e)
                        | crate::hir_repr::OwnedArg::Named(_, e)
                        | crate::hir_repr::OwnedArg::Property(_, e)
                        | crate::hir_repr::OwnedArg::Implicit(e)
                        | crate::hir_repr::OwnedArg::Expand(e)
                        | crate::hir_repr::OwnedArg::PostLambda(e) => *e,
                    };
                    if let Some(slot) = sig_expr_root_param(file, ae, params) {
                        return Some(slot);
                    }
                }
                return None;
            }
            _ => return None,
        }
    }
}

fn ghost_projection(file: &OwnedFileHir, expr: OwnedExprId) -> Option<(OwnedExprId, &str)> {
    let OwnedExprKind::Projection(base, field) = &file.expr(expr).kind else {
        return None;
    };
    let OwnedExprKind::Projection(owner, ghost) = &file.expr(*base).kind else {
        return None;
    };
    (ghost == "ghost").then_some((*owner, field.as_str()))
}

pub(crate) fn expr_mentions_value_refinement_subject(
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> bool {
    fn walk(file: &OwnedFileHir, id: OwnedExprId, depth: u32) -> bool {
        if id.is_none() || depth > 64 {
            return false;
        }
        let d = depth + 1;
        match &file.expr(id).kind {
            OwnedExprKind::RefinementValueSubject => true,
            OwnedExprKind::Binary(_, l, r) => walk(file, *l, d) || walk(file, *r, d),
            OwnedExprKind::Unary(_, e)
            | OwnedExprKind::Deref(e)
            | OwnedExprKind::Ref(e)
            | OwnedExprKind::Projection(e, _)
            | OwnedExprKind::OptionPropagate(e)
            | OwnedExprKind::ErrorPropagate(e)
            | OwnedExprKind::TakeOld(e)
            | OwnedExprKind::TakeCell(e)
            | OwnedExprKind::TakeReach(e)
            | OwnedExprKind::TakeCallOutcomes(e)
            | OwnedExprKind::TakeDropOutcomes(e)
            | OwnedExprKind::TakeCallView(e) => walk(file, *e, d),
            OwnedExprKind::LiteralConversion { literal, .. } => walk(file, *literal, d),
            OwnedExprKind::Application(head, args)
            | OwnedExprKind::ExtendedApplication(head, args)
            | OwnedExprKind::NFApplication(head, args)
            | OwnedExprKind::Index(head, args) => {
                walk(file, *head, d)
                    || args.iter().any(|a| {
                        let e = match a {
                            OwnedArg::Positional(e)
                            | OwnedArg::Named(_, e)
                            | OwnedArg::Property(_, e)
                            | OwnedArg::Expand(e)
                            | OwnedArg::Implicit(e)
                            | OwnedArg::PostLambda(e) => *e,
                        };
                        walk(file, e, d)
                    })
            }
            OwnedExprKind::Block(blk) => {
                blk.expr.is_some_and(|e| walk(file, e, d))
                    || blk.stmts.iter().any(|&s| walk(file, s, d))
            }
            OwnedExprKind::If(c, tb, eb) => {
                walk(file, *c, d)
                    || tb.expr.is_some_and(|e| walk(file, e, d))
                    || tb.stmts.iter().any(|&s| walk(file, s, d))
                    || eb.is_some_and(|e| walk(file, e, d))
            }
            OwnedExprKind::Tuple(items) | OwnedExprKind::List(items) => {
                items.iter().any(|&e| walk(file, e, d))
            }
            OwnedExprKind::Range { start, end, .. } => {
                start.is_some_and(|e| walk(file, e, d)) || end.is_some_and(|e| walk(file, e, d))
            }
            _ => false,
        }
    }
    walk(file, expr_id, 0)
}

#[derive(Clone, Copy)]
enum SigArgBinding {
    ParentExpr(OwnedExprId),
    DefaultExpr(OwnedExprId),
    PackElement(OwnedExprId),
    Slot(u32),
}

struct SigSubstEnv<'a> {
    file: &'a OwnedFileHir,
    parent: Option<&'a SigSubstEnv<'a>>,
    root_params: &'a [&'a str],
    root_domains: &'a [TermId],
    root_clauses: &'a [ParamDecl],
    bindings: Vec<(&'a str, SigArgBinding)>,
}

impl<'a> SigSubstEnv<'a> {
    fn root(
        file: &'a OwnedFileHir,
        params: &'a [&'a str],
        domains: &'a [TermId],
        clauses: &'a [ParamDecl],
    ) -> Self {
        Self {
            file,
            parent: None,
            root_params: params,
            root_domains: domains,
            root_clauses: clauses,
            bindings: Vec::new(),
        }
    }

    fn root_for_refinement(file: &'a OwnedFileHir) -> Self {
        Self {
            file,
            parent: None,
            root_params: &[],
            root_domains: &[],
            root_clauses: &[],
            bindings: Vec::new(),
        }
    }

    fn with_extra_bindings<'c>(&'c self, extra: &[(&'c str, SigArgBinding)]) -> SigSubstEnv<'c> {
        let mut bindings: Vec<(&'c str, SigArgBinding)> = self.bindings.clone();
        bindings.extend_from_slice(extra);
        SigSubstEnv {
            file: self.file,
            parent: self.parent,
            root_params: self.root_params,
            root_domains: self.root_domains,
            root_clauses: self.root_clauses,
            bindings,
        }
    }

    fn child<'c>(
        &'c self,
        spec_file: &'c OwnedFileHir,
        bindings: Vec<(&'c str, SigArgBinding)>,
    ) -> SigSubstEnv<'c> {
        SigSubstEnv {
            file: spec_file,
            parent: Some(self),
            root_params: self.root_params,
            root_domains: self.root_domains,
            root_clauses: self.root_clauses,
            bindings,
        }
    }

    fn lookup_binding(&self, name: &str) -> Option<SigArgBinding> {
        self.bindings
            .iter()
            .rev()
            .find(|&&(bn, _)| bn == name)
            .map(|&(_, b)| b)
    }
}

fn owned_arg_expr(a: &OwnedArg) -> OwnedExprId {
    match a {
        OwnedArg::Positional(e)
        | OwnedArg::Named(_, e)
        | OwnedArg::Property(_, e)
        | OwnedArg::Implicit(e)
        | OwnedArg::Expand(e)
        | OwnedArg::PostLambda(e) => *e,
    }
}

fn sig_block_value(file: &OwnedFileHir, b: &crate::hir_repr::OwnedBlock) -> Option<OwnedExprId> {
    if let Some(tail) = b.expr {
        return Some(tail);
    }
    if let Some(&last) = b.stmts.last()
        && let OwnedExprKind::Return(Some(v)) = &file.expr(last).kind
    {
        return Some(*v);
    }
    None
}

fn sig_binding_name(kind: &OwnedExprKind, nested: bool) -> Option<&str> {
    match kind {
        OwnedExprKind::SelfValue => Some("self"),
        OwnedExprKind::UnresolvedIdent(n)
        | OwnedExprKind::ResolvedLocal(n, _)
        | OwnedExprKind::ResolvedFnParam(n, _) => Some(n.as_str()),
        OwnedExprKind::ResolvedDef { name, .. } if nested => Some(name.as_str()),
        OwnedExprKind::Path { segments, .. } if nested && segments.len() == 1 => {
            Some(segments[0].name.as_str())
        }
        _ => None,
    }
}

fn env_unwrap_transparent<'r, 'a>(
    mut env: &'r SigSubstEnv<'a>,
    mut expr: OwnedExprId,
) -> (&'r SigSubstEnv<'a>, OwnedExprId) {
    for _ in 0..32 {
        if expr.is_none() {
            break;
        }
        match &env.file.expr(expr).kind {
            OwnedExprKind::Block(b) if b.stmts.is_empty() => {
                if let Some(tail) = b.expr {
                    expr = tail;
                    continue;
                }
                break;
            }
            OwnedExprKind::Return(Some(v)) => {
                expr = *v;
                continue;
            }
            kind => {
                let Some(name) = sig_binding_name(kind, env.parent.is_some()) else {
                    break;
                };
                match env.lookup_binding(name) {
                    Some(SigArgBinding::ParentExpr(pe)) => {
                        let Some(parent) = env.parent else {
                            break;
                        };
                        env = parent;
                        expr = pe;
                    }
                    // Defaults are expressions in the callee's declaration
                    // frame and may refer to earlier bound parameters.
                    Some(SigArgBinding::DefaultExpr(default)) => expr = default,
                    _ => break,
                }
            }
        }
    }
    (env, expr)
}

fn env_is_refinement_subject(env: &SigSubstEnv<'_>, expr: OwnedExprId) -> bool {
    let (env, mut expr) = env_unwrap_transparent(env, expr);
    if expr.is_none() {
        return false;
    }
    loop {
        match &env.file.expr(expr).kind {
            OwnedExprKind::TakeReach(x) | OwnedExprKind::TakeCell(x) => {
                let (e2, x2) = env_unwrap_transparent(env, *x);
                if !std::ptr::eq(e2, env) {
                    return env_is_refinement_subject(e2, x2);
                }
                expr = x2;
            }
            OwnedExprKind::RefinementValueSubject => return true,
            _ => return false,
        }
    }
}

fn env_root_param(env: &SigSubstEnv<'_>, expr: OwnedExprId) -> Option<u32> {
    let (env, expr) = env_unwrap_transparent(env, expr);
    if expr.is_none() {
        return None;
    }
    match &env.file.expr(expr).kind {
        OwnedExprKind::SelfValue => {
            if let Some(b) = env.lookup_binding("self") {
                return match b {
                    SigArgBinding::Slot(s) => Some(s),
                    SigArgBinding::ParentExpr(pe) => env_root_param(env.parent?, pe),
                    SigArgBinding::DefaultExpr(_) | SigArgBinding::PackElement(_) => None,
                };
            }
            if env.parent.is_none() {
                return env
                    .root_params
                    .iter()
                    .position(|&p| p == "self")
                    .map(|i| i as u32);
            }
            None
        }
        OwnedExprKind::UnresolvedIdent(n)
        | OwnedExprKind::ResolvedLocal(n, _)
        | OwnedExprKind::ResolvedFnParam(n, _) => {
            if let Some(b) = env.lookup_binding(n.as_str()) {
                return match b {
                    SigArgBinding::Slot(s) => Some(s),
                    SigArgBinding::ParentExpr(pe) => env_root_param(env.parent?, pe),
                    SigArgBinding::DefaultExpr(_) | SigArgBinding::PackElement(_) => None,
                };
            }
            if env.parent.is_none() {
                return env
                    .root_params
                    .iter()
                    .position(|&p| p == n.as_str())
                    .map(|i| i as u32);
            }
            None
        }
        OwnedExprKind::ResolvedDef { name, .. } if env.parent.is_none() => env
            .root_params
            .iter()
            .position(|&p| p == name.as_str())
            .map(|i| i as u32),
        OwnedExprKind::Path { segments, .. } if segments.len() == 1 && env.parent.is_none() => {
            let n = segments[0].name.as_str();
            env.root_params
                .iter()
                .position(|&p| p == n)
                .map(|i| i as u32)
        }
        OwnedExprKind::Projection(base, _)
        | OwnedExprKind::Deref(base)
        | OwnedExprKind::Ref(base)
        | OwnedExprKind::TakeCell(base)
        | OwnedExprKind::TakeReach(base)
        | OwnedExprKind::TakeRefCell { target: base, .. } => env_root_param(env, *base),
        OwnedExprKind::Application(base, args) | OwnedExprKind::ExtendedApplication(base, args) => {
            if let Some(slot) = env_root_param(env, *base) {
                return Some(slot);
            }
            for a in args {
                if let Some(slot) = env_root_param(env, owned_arg_expr(a)) {
                    return Some(slot);
                }
            }
            None
        }
        _ => None,
    }
}

fn env_is_bare_root_param(env: &SigSubstEnv<'_>, expr: OwnedExprId) -> bool {
    let (env, expr) = env_unwrap_transparent(env, expr);
    if expr.is_none() {
        return false;
    }
    let inner = match &env.file.expr(expr).kind {
        OwnedExprKind::TakeRefCell { target, .. }
        | OwnedExprKind::TakeCell(target)
        | OwnedExprKind::TakeReach(target) => *target,
        _ => expr,
    };
    let (env, inner) = env_unwrap_transparent(env, inner);
    if inner.is_none() {
        return false;
    }
    match &env.file.expr(inner).kind {
        OwnedExprKind::SelfValue => {
            matches!(env.lookup_binding("self"), Some(SigArgBinding::Slot(_)))
                || (env.parent.is_none() && env.root_params.contains(&"self"))
        }
        OwnedExprKind::ResolvedLocal(n, _)
        | OwnedExprKind::ResolvedFnParam(n, _)
        | OwnedExprKind::UnresolvedIdent(n) => {
            matches!(env.lookup_binding(n.as_str()), Some(SigArgBinding::Slot(_)))
                || (env.parent.is_none() && env.root_params.contains(&n.as_str()))
        }
        _ => false,
    }
}

fn env_env_view(
    pool: &semantic_pool::SemanticPool,
    env: &SigSubstEnv<'_>,
    expr: OwnedExprId,
) -> Option<u32> {
    let (env, expr) = env_unwrap_transparent(env, expr);
    if expr.is_none() {
        return None;
    }
    let (actual_env, actual) = match &env.file.expr(expr).kind {
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args)
            if env_root_param(env, *head).is_none() =>
        {
            let [OwnedArg::Positional(arg)] = args.as_slice() else {
                return None;
            };
            env_unwrap_transparent(env, *arg)
        }
        _ => (env, expr),
    };
    if actual_env.parent.is_some() || actual.is_none() {
        return None;
    }
    let name = match &actual_env.file.expr(actual).kind {
        OwnedExprKind::ResolvedClauseParam(name, _) | OwnedExprKind::UnresolvedIdent(name) => {
            name.as_str()
        }
        _ => return None,
    };
    actual_env
        .root_clauses
        .iter()
        .filter(|p| p.sort == Sort::Runtime)
        .position(|p| p.name.get().is_some_and(|n| pool.sym_str(n) == name))
        .map(|i| i as u32)
}

fn env_extract_call_param_and_args(
    env: &SigSubstEnv<'_>,
    call: OwnedExprId,
) -> Option<(u32, SmallVec<[u32; 4]>)> {
    let (env, call) = env_unwrap_transparent(env, call);
    let (callee, args) = match &env.file.expr(call).kind {
        OwnedExprKind::Application(c, a) | OwnedExprKind::ExtendedApplication(c, a) => (*c, a),
        _ => return None,
    };
    let fn_slot = env_root_param(env, callee)?;
    let mut arg_slots = SmallVec::<[u32; 4]>::new();
    for a in args {
        let slot = env_root_param(env, owned_arg_expr(a)).unwrap_or(u32::MAX);
        arg_slots.push(slot);
    }
    Some((fn_slot, arg_slots))
}

fn is_primitive_spec_combinator_name(name: &str) -> bool {
    matches!(
        name,
        "read"
            | "mem_read_eff"
            | "write"
            | "mem_write_eff"
            | "modify"
            | "mem_modify_eff"
            | "kill"
            | "mem_kill_eff"
            | "move"
            | "connect"
            | "mem_connect"
            | "mem_connect_eff"
            | "system"
            | "mem_system_eff"
            | "empty_effect"
            | "mem_empty_eff"
            | "alloc"
            | "mem_alloc_eff"
            | "empty_view"
            | "mem_empty_view"
            | "union_view"
            | "carried_view"
            | "separated"
            | "sub_view"
            | "reach_subset"
            | "reach_static"
            | "repeatable"
            | "nonescaping_args"
            | "returns_only"
    )
}

fn env_receiver_term(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    expr: OwnedExprId,
) -> Option<TermId> {
    let (env, expr) = env_unwrap_transparent(env, expr);
    if expr.is_none() {
        return None;
    }
    if let Some((slot, path)) = env_param_path_inner(exec, pt, env, expr, SigPathMode::General) {
        let mut ty = *env.root_domains.get(slot as usize)?;
        for idx in path {
            while let TermData::Pointer(inner) | TermData::Lift(inner) = pt.fcu.pool.view(ty) {
                ty = inner;
            }
            let TermData::Nominal { decl, args } = pt.fcu.pool.view(ty) else {
                return None;
            };
            let args: SmallVec<[TermId; 4]> = args.into_iter().collect();
            let hdr = pt.ensure_nominal_header(decl, exec).ok().copied()?;
            let fields = pt.fcu.pool.extra_slice(hdr.fields);
            let field_ty = TermId(*fields.get(idx as usize * 2 + 1)?);
            ty = semantic_pool::subst_term(&pt.fcu.pool, pt.tid, field_ty, 0, &args);
        }
        while let TermData::Pointer(inner) | TermData::Lift(inner) = pt.fcu.pool.view(ty) {
            ty = inner;
        }
        return Some(ty);
    }
    None
}

fn resolve_expandable_spec_fn(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    head: OwnedExprId,
    args: &[OwnedArg],
    active_decls: &[DeclId],
) -> Option<(
    DeclId,
    std::sync::Arc<OwnedFileHir>,
    OwnedItem,
    SmallVec<[(usize, SigArgBinding); 4]>,
)> {
    if active_decls.len() >= 16 || head.is_none() {
        return None;
    }
    let mut implicit_receiver: Option<OwnedExprId> = None;
    let decl = if let Some(d) = resolve_expr_to_decl(pt, env.file, head) {
        d
    } else {
        let stripped = match &env.file.expr(head).kind {
            OwnedExprKind::NFApplication(inner, _) => *inner,
            _ => head,
        };
        let OwnedExprKind::Projection(base, method_name) = &env.file.expr(stripped).kind else {
            return None;
        };
        let recv_ty = env_receiver_term(exec, pt, env, *base)?;
        let key = pt
            .fcu
            .canonicalize_type_head(fcu_tyres::type_head_key_of_term(&pt.fcu.pool, recv_ty));
        let sym = pt.fcu.pool.intern_sym(pt.tid, method_name);
        let cands = lookup_inherent_for_head(pt.fcu, pt.tid, key, sym);
        let [method] = cands.as_slice() else {
            return None;
        };
        implicit_receiver = Some(*base);
        *method
    };
    if active_decls.contains(&decl) {
        return None;
    }
    let meta = pt.fcu.decls.meta(decl)?;
    if !meta.flags.contains(DeclFlags::IS_SPEC) {
        return None;
    }
    if crate::ptc_bridge::is_verification_or_builtin_package_decl(pt.fcu, decl)
        && is_primitive_spec_combinator_name(pt.fcu.pool.sym_str(meta.name))
    {
        return None;
    }
    let (spec_file, spec_item) = exec.load_decl_hir(pt.fcu, decl)?;
    let OwnedItemKind::Fn(spec_sig, body_id) = &spec_item.kind else {
        return None;
    };
    if !spec_sig.modifiers.is_spec || body_id.is_none() {
        return None;
    }
    // Retain source expressions for formal-relative guarantee projection.
    // Ordinary elaboration owns diagnostics and type checking. Only a
    // complete mapping may contribute facts to the caller.
    let mut param_args = SmallVec::new();
    let mut positional = SmallVec::<[OwnedExprId; 4]>::new();
    let mut supplied = SmallVec::<[bool; 8]>::from_elem(false, spec_sig.params.len());
    if let Some(recv) = implicit_receiver {
        *supplied.first_mut()? = true;
        param_args.push((0, SigArgBinding::ParentExpr(recv)));
    }
    for arg in args {
        match arg {
            OwnedArg::Named(name, e) | OwnedArg::Property(name, e) => {
                let i = spec_sig.params.iter().position(|p| p.name == *name)?;
                if supplied[i] {
                    return None;
                }
                supplied[i] = true;
                param_args.push((i, SigArgBinding::ParentExpr(*e)));
            }
            _ => positional.push(owned_arg_expr(arg)),
        }
    }
    let mut remaining = positional.iter().copied();
    for (i, p) in spec_sig.params.iter().enumerate() {
        if supplied[i] {
            continue;
        }
        if let OwnedTyParamKind::Optional(_, _, default) = p.ty.kind {
            param_args.push((i, SigArgBinding::DefaultExpr(default)));
            continue;
        }
        if p.ty.is_implicit() {
            continue;
        }
        if matches!(p.ty.kind, OwnedTyParamKind::Variadic(..)) {
            // Preserve anchors following the collector. A named whole
            // collector was already supplied and consumes no positions.
            let trailing = spec_sig
                .params
                .iter()
                .enumerate()
                .skip(i + 1)
                .filter(|(j, p)| {
                    !supplied[*j]
                        && !p.ty.is_implicit()
                        && !matches!(
                            p.ty.kind,
                            OwnedTyParamKind::Optional(..) | OwnedTyParamKind::Variadic(..)
                        )
                })
                .count();
            let count = remaining.len().checked_sub(trailing)?;
            for arg in remaining.by_ref().take(count) {
                let binding = if count == 1 {
                    SigArgBinding::ParentExpr(arg)
                } else {
                    SigArgBinding::PackElement(arg)
                };
                param_args.push((i, binding));
            }
        } else {
            param_args.push((i, SigArgBinding::ParentExpr(remaining.next()?)));
        }
    }
    if remaining.len() != 0 {
        return None;
    }
    Some((decl, spec_file, spec_item, param_args))
}

fn build_spec_child_bindings<'a>(
    spec_sig: &'a crate::hir_repr::OwnedFnSig,
    param_args: &[(usize, SigArgBinding)],
) -> Vec<(&'a str, SigArgBinding)> {
    let mut bindings = Vec::with_capacity(param_args.len());
    for &(i, binding) in param_args {
        let param = &spec_sig.params[i];
        let pname =
            if param.name.is_empty() && matches!(param.ty.kind, OwnedTyParamKind::Itself { .. }) {
                "self"
            } else {
                param.name.as_str()
            };
        bindings.push((pname, binding));
    }
    bindings
}

pub(crate) fn is_callback_value_refinement_expr(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> bool {
    parse_callback_refinement_guarantees(exec, pt, file, expr_id).is_some()
}

fn parse_callback_refinement_guarantees(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> Option<u8> {
    let root_env = SigSubstEnv::root_for_refinement(file);
    let mut active = Vec::new();
    parse_callback_refinement_guarantees_env(exec, pt, &root_env, expr_id, &mut active)
}

fn parse_callback_refinement_guarantees_env(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    expr_id: OwnedExprId,
    active_decls: &mut Vec<DeclId>,
) -> Option<u8> {
    let (env, expr_id) = env_unwrap_transparent(env, expr_id);
    if expr_id.is_none() {
        return None;
    }
    match &env.file.expr(expr_id).kind {
        OwnedExprKind::Block(blk) => {
            let tail = sig_block_value(env.file, blk)?;
            parse_callback_refinement_guarantees_env(exec, pt, env, tail, active_decls)
        }
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::And, l, r) => {
            let lg = parse_callback_refinement_guarantees_env(exec, pt, env, *l, active_decls)?;
            let rg = parse_callback_refinement_guarantees_env(exec, pt, env, *r, active_decls)?;
            Some(lg | rg)
        }
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) => {
            if args.len() == 1 && env_is_refinement_subject(env, owned_arg_expr(&args[0])) {
                let pred_name = match resolve_expr_to_decl(pt, env.file, *head) {
                    Some(decl)
                        if crate::ptc_bridge::is_verification_or_builtin_package_decl(
                            pt.fcu, decl,
                        ) =>
                    {
                        pt.fcu.decls.meta(decl).map(|m| pt.fcu.pool.sym_str(m.name))
                    }
                    Some(_) => None,
                    None => sig_expr_head_name(env.file, *head),
                };
                match pred_name {
                    Some("repeatable") => {
                        return Some(semantic_pool::callback_guarantee::REPEATABLE);
                    }
                    Some("returns_only") => {
                        return Some(semantic_pool::callback_guarantee::RETURNS_ONLY);
                    }
                    Some("nonescaping_args") => {
                        return Some(semantic_pool::callback_guarantee::NONESCAPING_ARGS);
                    }
                    _ => {}
                }
            }
            if let Some((decl, spec_file, spec_item, param_args)) =
                resolve_expandable_spec_fn(exec, pt, env, *head, args, active_decls)
                && let OwnedItemKind::Fn(spec_sig, body_id) = &spec_item.kind
            {
                let bindings = build_spec_child_bindings(spec_sig, &param_args);
                let child_env = env.child(&spec_file, bindings);
                active_decls.push(decl);
                let res = parse_callback_refinement_guarantees_env(
                    exec,
                    pt,
                    &child_env,
                    spec_file.body(*body_id).value,
                    active_decls,
                );
                active_decls.pop();
                return res;
            }
            None
        }
        _ => None,
    }
}

pub(crate) fn collect_type_value_refinements(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    ty_expr: OwnedExprId,
    out: &mut Vec<OwnedExprId>,
) {
    if ty_expr.is_none() {
        return;
    }
    match &file.expr(ty_expr).kind {
        OwnedExprKind::RefinedType { requirement, base } => {
            if expr_mentions_value_refinement_subject(file, *requirement)
                && !is_callback_value_refinement_expr(exec, pt, file, *requirement)
            {
                out.push(*requirement);
            }
            collect_type_value_refinements(exec, pt, file, *base, out);
        }
        OwnedExprKind::ReachabilityQualifiedType { inner: base, .. }
        | OwnedExprKind::EffectQualifiedType(_, base)
        | OwnedExprKind::ErrorQualifiedType(_, base) => {
            collect_type_value_refinements(exec, pt, file, *base, out);
        }
        _ => {}
    }
}

pub(crate) fn collect_param_value_refinements(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    param: &crate::hir_repr::OwnedFnParam,
    out: &mut Vec<OwnedExprId>,
) {
    if let Some(ty_expr) = match &param.ty.kind {
        OwnedTyParamKind::Positional(e)
        | OwnedTyParamKind::PositionalDependencyCatched(_, e)
        | OwnedTyParamKind::Optional(_, e, _) => Some(*e),
        _ => None,
    } {
        collect_type_value_refinements(exec, pt, file, ty_expr, out);
    }
}

/// Contract-only predicates bypass runtime elaboration. Resolve their declaration
/// before deciding whether the signature pass owns a call, including aliases.
fn resource_predicate(fcu: &Fcu, decl: DeclId) -> Option<(&str, usize)> {
    if !crate::ptc_bridge::is_verification_or_builtin_package_decl(fcu, decl) {
        return None;
    }
    let name = fcu.pool.sym_str(fcu.decls.meta(decl)?.name);
    let arity = match name {
        "repeatable" | "nonescaping_args" | "returns_only" | "reach_static" => 1,
        "separated" | "sub_view" | "reach_subset" => 2,
        _ => return None,
    };
    Some((name, arity))
}

fn is_spec_bool_expr_pure_non_runtime(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    id: OwnedExprId,
    active_decls: &mut Vec<DeclId>,
) -> bool {
    if id.is_none() {
        return false;
    }
    match &file.expr(id).kind {
        OwnedExprKind::Block(b) => sig_block_value(file, b)
            .is_some_and(|e| is_spec_bool_expr_pure_non_runtime(exec, pt, file, e, active_decls)),
        OwnedExprKind::Return(Some(v)) => {
            is_spec_bool_expr_pure_non_runtime(exec, pt, file, *v, active_decls)
        }
        OwnedExprKind::Binary(
            crate::hir_repr::OwnedBinOp::And | crate::hir_repr::OwnedBinOp::Or,
            l,
            r,
        ) => {
            is_spec_bool_expr_pure_non_runtime(exec, pt, file, *l, active_decls)
                && is_spec_bool_expr_pure_non_runtime(exec, pt, file, *r, active_decls)
        }
        OwnedExprKind::Binary(_, l, _) if ghost_projection(file, *l).is_some() => true,
        OwnedExprKind::TraitBound(..) => true,
        OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Not, inner) => {
            is_spec_bool_expr_pure_non_runtime(exec, pt, file, *inner, active_decls)
        }
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) => {
            let resolved = resolve_expr_to_decl(pt, file, *head);
            if let Some((_, arity)) = resolved.and_then(|decl| resource_predicate(pt.fcu, decl)) {
                return args.len() == arity;
            }
            if active_decls.len() >= 16 {
                return false;
            }
            if let Some(decl) = resolved
                && !active_decls.contains(&decl)
                && pt
                    .fcu
                    .decls
                    .meta(decl)
                    .is_some_and(|m| m.flags.contains(DeclFlags::IS_SPEC))
                && let Some((spec_file, spec_item)) = exec.load_decl_hir(pt.fcu, decl)
                && let OwnedItemKind::Fn(spec_sig, body_id) = &spec_item.kind
                && spec_sig.modifiers.is_spec
                && !body_id.is_none()
            {
                active_decls.push(decl);
                let ok = is_spec_bool_expr_pure_non_runtime(
                    exec,
                    pt,
                    &spec_file,
                    spec_file.body(*body_id).value,
                    active_decls,
                );
                active_decls.pop();
                return ok;
            }
            false
        }
        _ => false,
    }
}

/// The signature pass projects facts from a spec wrapper's body. The
/// application itself still needs ordinary argument and type checking.
/// Only runtime conjuncts become preconditions in the executable body.
pub(crate) struct CheckedPrecondition {
    pub expr: OwnedExprId,
    pub runtime: bool,
}

pub(crate) fn checked_preconditions(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr: OwnedExprId,
    out: &mut Vec<CheckedPrecondition>,
) {
    fn split(
        exec: &FcuElabExecutor,
        pt: &mut PerThread<'_>,
        file: &OwnedFileHir,
        id: OwnedExprId,
        out: &mut Vec<CheckedPrecondition>,
    ) -> bool {
        match file.expr(id).kind {
            OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::And, l, r) => {
                let start = out.len();
                let left = split(exec, pt, file, l, out);
                let right = split(exec, pt, file, r, out);
                if left || right {
                    return true;
                }
                out.truncate(start);
            }
            OwnedExprKind::Binary(_, l, _) if ghost_projection(file, l).is_some() => return true,
            OwnedExprKind::TraitBound(..) => return true,
            OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Not, inner)
                if matches!(file.expr(inner).kind, OwnedExprKind::TraitBound(..)) =>
            {
                return true;
            }
            OwnedExprKind::Application(..) | OwnedExprKind::ExtendedApplication(..) => {
                let mut active = Vec::new();
                if is_spec_bool_expr_pure_non_runtime(exec, pt, file, id, &mut active) {
                    out.push(CheckedPrecondition {
                        expr: id,
                        runtime: false,
                    });
                    return true;
                }
            }
            _ => {}
        }
        out.push(CheckedPrecondition {
            expr: id,
            runtime: true,
        });
        false
    }
    split(exec, pt, file, expr, out);
}

fn collect_sig_separated_side_slots(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    expr: OwnedExprId,
    active_decls: &mut Vec<DeclId>,
    out: &mut SmallVec<[(u32, bool); 4]>,
) {
    let (env, expr) = env_unwrap_transparent(env, expr);
    if expr.is_none() {
        return;
    }
    if let Some(parent) = env.parent
        && let Some(name) = sig_binding_name(&env.file.expr(expr).kind, true)
        && matches!(
            env.lookup_binding(name),
            Some(SigArgBinding::PackElement(_))
        )
    {
        // A collected view can contribute several formal roots. Retain
        // all of them when deriving the pairwise separation guarantees.
        for &(bound, binding) in &env.bindings {
            if bound == name
                && let SigArgBinding::PackElement(element) = binding
            {
                collect_sig_separated_side_slots(exec, pt, parent, element, active_decls, out);
            }
        }
        return;
    }
    match &env.file.expr(expr).kind {
        OwnedExprKind::Block(b) => {
            if let Some(tail) = sig_block_value(env.file, b) {
                collect_sig_separated_side_slots(exec, pt, env, tail, active_decls, out);
            }
            return;
        }
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) => {
            if sig_expr_head_name(env.file, *head) == Some("empty_view") {
                return;
            }
            if sig_expr_head_name(env.file, *head) == Some("union_view") {
                for a in args {
                    collect_sig_separated_side_slots(
                        exec,
                        pt,
                        env,
                        owned_arg_expr(a),
                        active_decls,
                        out,
                    );
                }
                return;
            }
            if let Some((decl, spec_file, spec_item, param_args)) =
                resolve_expandable_spec_fn(exec, pt, env, *head, args, active_decls)
                && let OwnedItemKind::Fn(spec_sig, body_id) = &spec_item.kind
            {
                let bindings = build_spec_child_bindings(spec_sig, &param_args);
                let child_env = env.child(&spec_file, bindings);
                active_decls.push(decl);
                collect_sig_separated_side_slots(
                    exec,
                    pt,
                    &child_env,
                    spec_file.body(*body_id).value,
                    active_decls,
                    out,
                );
                active_decls.pop();
                return;
            }
        }
        _ => {}
    }
    let carried = sig_carried_view_operand(pt, env.file, expr);
    let inner = carried.unwrap_or(expr);
    let slot = env_root_param(env, inner).or_else(|| {
        env_env_view(&pt.fcu.pool, env, inner).map(|env_idx| env.root_params.len() as u32 + env_idx)
    });
    if let Some(s) = slot {
        let entry = (s, carried.is_some());
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
}

/// Unified `requires` guarantee collector supporting recursive `spec fn -> bool` expansion.
fn collect_sig_requires_guarantees_env(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    expr: OwnedExprId,
    active_decls: &mut Vec<DeclId>,
    out: &mut Vec<u32>,
) -> Result<(), OwnedExprId> {
    let (env, expr) = env_unwrap_transparent(env, expr);
    if expr.is_none() {
        return Ok(());
    }
    match &env.file.expr(expr).kind {
        OwnedExprKind::Block(b) => {
            if let Some(tail) = sig_block_value(env.file, b) {
                collect_sig_requires_guarantees_env(exec, pt, env, tail, active_decls, out)?;
            }
        }
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::And, l, r) => {
            collect_sig_requires_guarantees_env(exec, pt, env, *l, active_decls, out)?;
            collect_sig_requires_guarantees_env(exec, pt, env, *r, active_decls, out)?;
        }
        OwnedExprKind::Binary(op, left, right) => {
            use crate::hir_repr::OwnedBinOp;
            let Some((owner, field)) = ghost_projection(env.file, *left) else {
                return Ok(());
            };
            let (owner_env, owner_unwrapped) = env_unwrap_transparent(env, owner);
            let slot = env_root_param(owner_env, owner_unwrapped).ok_or(owner)?;
            if !env_is_bare_root_param(owner_env, owner_unwrapped)
                && !matches!(
                    owner_env.file.expr(owner_unwrapped).kind,
                    OwnedExprKind::ResolvedDef { .. }
                )
            {
                return Err(owner);
            }
            let is_pointer = match pt
                .fcu
                .pool
                .view(*env.root_domains.get(slot as usize).ok_or(owner)?)
            {
                TermData::Pointer(_) => true,
                TermData::Nominal { decl, .. }
                    if pt
                        .fcu
                        .packages
                        .find_by_name(pt.fcu.pool.intern_sym(pt.tid, "builtin"))
                        .and_then(|(_, root)| {
                            pt.fcu
                                .modules
                                .lookup_export(root, pt.fcu.pool.intern_sym(pt.tid, "Slice"))
                        })
                        == Some(decl) =>
                {
                    false
                }
                _ => return Err(owner),
            };
            let (right_env, right_unwrapped) = env_unwrap_transparent(env, *right);
            let fact = match (field, op, &right_env.file.expr(right_unwrapped).kind) {
                ("mutability", OwnedBinOp::Eq, OwnedExprKind::Lit(OwnedLit::Symbol(mode))) => {
                    match mode.as_str() {
                        "writable" => SignatureGuarantee::GhostWritable(slot),
                        "read_only" => SignatureGuarantee::GhostReadOnly(slot),
                        _ => return Err(*right),
                    }
                }
                ("alignment", OwnedBinOp::Ge, OwnedExprKind::Lit(OwnedLit::Integer(n)))
                    if is_pointer =>
                {
                    let alignment = n.replace('_', "").parse::<u32>().map_err(|_| *right)?;
                    if !alignment.is_power_of_two() {
                        return Err(*right);
                    }
                    SignatureGuarantee::GhostAlignment(slot, alignment)
                }
                _ => return Err(expr),
            };
            fact.encode(out);
        }
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) => {
            if let Some((name, arity)) = resolve_expr_to_decl(pt, env.file, *head)
                .and_then(|decl| resource_predicate(pt.fcu, decl))
            {
                if args.len() != arity {
                    return Err(expr);
                }
                match (name, args.as_slice()) {
                    ("separated", [a, b]) => {
                        let mut lhs_slots = SmallVec::new();
                        let mut rhs_slots = SmallVec::new();
                        collect_sig_separated_side_slots(
                            exec,
                            pt,
                            env,
                            owned_arg_expr(a),
                            active_decls,
                            &mut lhs_slots,
                        );
                        collect_sig_separated_side_slots(
                            exec,
                            pt,
                            env,
                            owned_arg_expr(b),
                            active_decls,
                            &mut rhs_slots,
                        );
                        for &(pa, a_is_carried) in &lhs_slots {
                            for &(pb, b_is_carried) in &rhs_slots {
                                // Equal formal slots can designate different pointer
                                // fields. Preserve the requirement so the typed
                                // projections survive verification and image replay.
                                let mask =
                                    (u32::from(a_is_carried)) | (u32::from(b_is_carried) << 1);
                                if mask != 0 {
                                    SignatureGuarantee::SeparatedCarried(pa, pb, mask).encode(out);
                                } else {
                                    SignatureGuarantee::Separated(pa, pb).encode(out);
                                }
                            }
                        }
                        return Ok(());
                    }
                    ("repeatable" | "returns_only", [arg]) => {
                        if let Some(slot) = env_root_param(env, owned_arg_expr(arg)) {
                            if name == "returns_only" {
                                SignatureGuarantee::ReturnsOnly(slot).encode(out);
                            } else {
                                SignatureGuarantee::Repeatable(slot).encode(out);
                            }
                        }
                        return Ok(());
                    }
                    ("reach_static" | "reach_subset" | "sub_view" | "nonescaping_args", _) => {
                        let view_slot = |arg: &OwnedArg| -> Result<u32, OwnedExprId> {
                            let OwnedArg::Positional(id) = arg else {
                                return Err(expr);
                            };
                            let (a_env, a_id) = env_unwrap_transparent(env, *id);
                            let inner = match &a_env.file.expr(a_id).kind {
                                OwnedExprKind::TakeReach(e)
                                | OwnedExprKind::TakeCell(e)
                                | OwnedExprKind::TakeRefCell { target: e, .. } => *e,
                                _ => a_id,
                            };
                            let (i_env, inner) = env_unwrap_transparent(a_env, inner);
                            match &i_env.file.expr(inner).kind {
                                OwnedExprKind::ResolvedFnParam(..)
                                | OwnedExprKind::SelfValue
                                | OwnedExprKind::UnresolvedIdent(_)
                                | OwnedExprKind::ResolvedLocal(..)
                                | OwnedExprKind::ResolvedDef { .. }
                                | OwnedExprKind::Path { .. } => {
                                    env_root_param(i_env, inner).ok_or(*id)
                                }
                                _ => Err(*id),
                            }
                        };
                        match (name, args.as_slice()) {
                            ("reach_static", [a]) => SignatureGuarantee::SubViewRoot(
                                view_slot(a)?,
                                body_ir::MemoryRootKind::Immortal as u32,
                            )
                            .encode(out),
                            ("reach_subset", [a, b]) => {
                                SignatureGuarantee::SubView(view_slot(a)?, view_slot(b)?)
                                    .encode(out);
                            }
                            ("sub_view", [a, b]) => {
                                let OwnedArg::Positional(b_id) = b else {
                                    return Err(expr);
                                };
                                let lhs = view_slot(a)?;
                                let (b_env, b_u) = env_unwrap_transparent(env, *b_id);
                                if let Some(root) = sig_memory_root(b_env.file, b_u) {
                                    SignatureGuarantee::SubViewRoot(lhs, root).encode(out);
                                } else {
                                    SignatureGuarantee::SubView(lhs, view_slot(b)?).encode(out);
                                }
                            }
                            ("nonescaping_args", [f]) => {
                                SignatureGuarantee::NonescapingArgs(view_slot(f)?).encode(out);
                            }
                            _ => return Err(expr),
                        }
                        return Ok(());
                    }
                    _ => return Err(expr),
                }
            }
            if let Some((decl, spec_file, spec_item, param_args)) =
                resolve_expandable_spec_fn(exec, pt, env, *head, args, active_decls)
                && let OwnedItemKind::Fn(spec_sig, body_id) = &spec_item.kind
            {
                let bindings = build_spec_child_bindings(spec_sig, &param_args);
                let child_env = env.child(&spec_file, bindings);
                active_decls.push(decl);
                let res = collect_sig_requires_guarantees_env(
                    exec,
                    pt,
                    &child_env,
                    spec_file.body(*body_id).value,
                    active_decls,
                    out,
                );
                active_decls.pop();
                // Map any diagnostic span from inside the expanded spec fn back to the
                // caller's call expression so span indexing stays in Frame 0's file.
                if res.is_err() {
                    return Err(expr);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn sig_carried_view_operand(
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr: OwnedExprId,
) -> Option<OwnedExprId> {
    if expr.is_none() {
        return None;
    }
    if let OwnedExprKind::TakeReach(x) = &file.expr(expr).kind {
        return Some(*x);
    }
    let (OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args)) =
        &file.expr(expr).kind
    else {
        return None;
    };
    if args.len() != 1 {
        return None;
    }
    let is_carried = match resolve_expr_to_decl(pt, file, *head) {
        Some(decl) => {
            pt.fcu.protocols.carried_view == Some(decl)
                || (crate::ptc_bridge::is_builtin_package_decl(pt.fcu, decl)
                    && pt
                        .fcu
                        .decls
                        .meta(decl)
                        .is_some_and(|m| pt.fcu.pool.sym_str(m.name) == "carried_view"))
        }
        None => {
            pt.fcu.protocols.carried_view.is_none()
                && sig_expr_head_name(file, *head) == Some("carried_view")
        }
    };
    if !is_carried {
        return None;
    }
    match &args[0] {
        OwnedArg::Positional(e)
        | OwnedArg::Named(_, e)
        | OwnedArg::Property(_, e)
        | OwnedArg::Implicit(e)
        | OwnedArg::Expand(e)
        | OwnedArg::PostLambda(e) => Some(*e),
    }
}

fn collect_pattern_slot_bindings<'a>(
    file: &'a OwnedFileHir,
    pat: crate::hir_repr::OwnedPatId,
    slot: u32,
    out: &mut SmallVec<[(&'a str, u32); 4]>,
) {
    if pat.is_none() {
        return;
    }
    match &file.pat(pat).kind {
        crate::hir_repr::OwnedPatternKind::Binding { name, sub, .. } => {
            out.push((name.as_str(), slot));
            if let Some(inner) = sub {
                collect_pattern_slot_bindings(file, *inner, slot, out);
            }
        }
        crate::hir_repr::OwnedPatternKind::OptionSome(inner)
        | crate::hir_repr::OwnedPatternKind::ErrorOk(inner)
        | crate::hir_repr::OwnedPatternKind::ErrorErr(inner) => {
            collect_pattern_slot_bindings(file, *inner, slot, out);
        }
        crate::hir_repr::OwnedPatternKind::Tuple(ps)
        | crate::hir_repr::OwnedPatternKind::AppTuple(_, ps) => {
            for &p in ps {
                collect_pattern_slot_bindings(file, p, slot, out);
            }
        }
        crate::hir_repr::OwnedPatternKind::Struct { fields, .. }
        | crate::hir_repr::OwnedPatternKind::AppStruct(_, fields) => {
            for f in fields {
                collect_pattern_slot_bindings(file, f.pat, slot, out);
            }
        }
        _ => {}
    }
}

fn collect_refined_param_call_guarantees(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    req_expr: OwnedExprId,
    slot: u32,
    out: &mut Vec<u32>,
) {
    let root_env = SigSubstEnv::root_for_refinement(file);
    let mut active = Vec::new();
    collect_refined_param_call_guarantees_env(
        exec,
        pt,
        &root_env,
        req_expr,
        slot,
        &mut active,
        out,
    );
}

fn collect_refined_param_call_guarantees_env(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    req_expr: OwnedExprId,
    slot: u32,
    active_decls: &mut Vec<DeclId>,
    out: &mut Vec<u32>,
) {
    let (env, req_expr) = env_unwrap_transparent(env, req_expr);
    if req_expr.is_none() {
        return;
    }
    match &env.file.expr(req_expr).kind {
        OwnedExprKind::Block(b) => {
            if let Some(tail) = sig_block_value(env.file, b) {
                collect_refined_param_call_guarantees_env(
                    exec,
                    pt,
                    env,
                    tail,
                    slot,
                    active_decls,
                    out,
                );
            }
        }
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::And, l, r) => {
            collect_refined_param_call_guarantees_env(exec, pt, env, *l, slot, active_decls, out);
            collect_refined_param_call_guarantees_env(exec, pt, env, *r, slot, active_decls, out);
        }
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) => {
            match (sig_expr_head_name(env.file, *head), args.as_slice()) {
                (Some("repeatable"), [a]) if env_is_refinement_subject(env, owned_arg_expr(a)) => {
                    SignatureGuarantee::Repeatable(slot).encode(out);
                    return;
                }
                (Some("returns_only"), [a])
                    if env_is_refinement_subject(env, owned_arg_expr(a)) =>
                {
                    SignatureGuarantee::ReturnsOnly(slot).encode(out);
                    return;
                }
                (Some("nonescaping_args"), [a])
                    if env_is_refinement_subject(env, owned_arg_expr(a)) =>
                {
                    SignatureGuarantee::NonescapingArgs(slot).encode(out);
                    return;
                }
                (Some("reach_static"), [a])
                    if env_is_refinement_subject(env, owned_arg_expr(a)) =>
                {
                    SignatureGuarantee::SubViewRoot(slot, body_ir::MemoryRootKind::Immortal as u32)
                        .encode(out);
                    return;
                }
                (Some("sub_view"), [a, b]) if env_is_refinement_subject(env, owned_arg_expr(a)) => {
                    let (b_env, b_u) = env_unwrap_transparent(env, owned_arg_expr(b));
                    if let Some(root) = sig_memory_root(b_env.file, b_u) {
                        SignatureGuarantee::SubViewRoot(slot, root).encode(out);
                    }
                    return;
                }
                _ => {}
            }
            if let Some((decl, spec_file, spec_item, param_args)) =
                resolve_expandable_spec_fn(exec, pt, env, *head, args, active_decls)
                && let OwnedItemKind::Fn(spec_sig, body_id) = &spec_item.kind
            {
                let bindings = build_spec_child_bindings(spec_sig, &param_args);
                let child_env = env.child(&spec_file, bindings);
                active_decls.push(decl);
                collect_refined_param_call_guarantees_env(
                    exec,
                    pt,
                    &child_env,
                    spec_file.body(*body_id).value,
                    slot,
                    active_decls,
                    out,
                );
                active_decls.pop();
            }
        }
        _ => {}
    }
}

/// Extract HO-DOSL refined callback contract bits from a field type expression
/// (including single-hop `typealias` targets like `PanicHook = refines { ... } (...)`).
pub(crate) fn extract_refined_call_contract_bits(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    ty_expr: OwnedExprId,
) -> u8 {
    fn bits_from_req(
        exec: &FcuElabExecutor,
        pt: &mut PerThread<'_>,
        file: &OwnedFileHir,
        req: OwnedExprId,
    ) -> u8 {
        if req.is_none() {
            return 0;
        }
        let mut words = Vec::new();
        collect_refined_param_call_guarantees(exec, pt, file, req, 0, &mut words);
        let mut bits = 0u8;
        for g in SignatureGuarantee::decode(&words) {
            match g {
                SignatureGuarantee::Repeatable(0) => bits |= 1 << 0,
                SignatureGuarantee::ReturnsOnly(0) => bits |= 1 << 3,
                SignatureGuarantee::NonescapingArgs(0) => bits |= 1 << 1,
                SignatureGuarantee::SubViewRoot(0, root)
                    if root == body_ir::MemoryRootKind::Immortal as u32
                        || root == body_ir::MemoryRootKind::Constant as u32
                        || root == body_ir::MemoryRootKind::Global as u32 =>
                {
                    bits |= 1 << 2;
                }
                _ => {}
            }
        }
        bits
    }

    let mut reqs = Vec::new();
    collect_type_value_refinements(exec, pt, file, ty_expr, &mut reqs);
    let mut bits = 0u8;
    for req in reqs {
        bits |= bits_from_req(exec, pt, file, req);
    }
    if bits != 0 {
        return bits;
    }
    // Single-hop lookup into a `typealias` target (e.g. `PanicHook`).
    if let Some(alias_decl) = resolve_expr_to_decl(pt, file, ty_expr)
        && pt
            .fcu
            .decls
            .meta(alias_decl)
            .is_some_and(|m| m.kind == DeclKind::TypeAlias)
        && let Some((alias_file, alias_item)) = exec.load_decl_hir(pt.fcu, alias_decl)
        && let OwnedItemKind::TypeAlias { target, .. } = &alias_item.kind
    {
        let mut alias_reqs = Vec::new();
        collect_type_value_refinements(exec, pt, &alias_file, *target, &mut alias_reqs);
        for req in alias_reqs {
            bits |= bits_from_req(exec, pt, &alias_file, req);
        }
    }
    bits
}

// A helper may collect several different fields in a single kill. Only
// replace the conservative slot kill when every branch can be accounted
// for. The caller stages the resulting packet until this walk succeeds.
fn collect_projected_kills(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    expr: OwnedExprId,
    active: &mut Vec<DeclId>,
    out: &mut Vec<u32>,
) -> Option<()> {
    use OwnedExprKind::*;
    let (env, expr) = env_unwrap_transparent(env, expr);
    if expr.is_none() {
        return None;
    }
    match &env.file.expr(expr).kind {
        Application(head, args) | ExtendedApplication(head, args) => {
            if let Some(decl) = resolve_expr_to_decl(pt, env.file, *head) {
                if Some(decl) == pt.fcu.protocols.empty_view && args.is_empty() {
                    return Some(());
                }
                if Some(decl) == pt.fcu.protocols.union_view {
                    for arg in args {
                        let OwnedArg::Positional(target) = arg else {
                            return None;
                        };
                        collect_projected_kills(exec, pt, env, *target, active, out)?;
                    }
                    return Some(());
                }
            }
            let Projection(receiver, _) = env.file.expr(*head).kind else {
                return None;
            };
            if !args.is_empty() {
                return None;
            }
            if let Some((slot, path)) =
                env_param_path_inner(exec, pt, env, receiver, SigPathMode::AllocationOwner)
            {
                if storage_depth_env(exec, pt, env, expr, &mut Vec::new())
                    == Some(StorageDepth::Direct)
                {
                    SignatureGuarantee::KillAllocationPath(slot, &path).encode(out);
                } else {
                    SignatureGuarantee::KillInteriorPath(slot, &path).encode(out);
                }
                return Some(());
            }
            if !env_is_bare_root_param(env, receiver) {
                return None;
            }
            let (decl, source, item, actuals) =
                resolve_expandable_spec_fn(exec, pt, env, *head, args, active)?;
            let OwnedItemKind::Fn(sig, body) = &item.kind else {
                return None;
            };
            if sig.params.len() != 1
                || !matches!(
                    sig.params[0].ty.kind,
                    OwnedTyParamKind::Itself { is_ref: true }
                )
            {
                return None;
            }
            let child = env.child(&source, build_spec_child_bindings(sig, &actuals));
            active.push(decl);
            let result =
                collect_projected_kills(exec, pt, &child, source.body(*body).value, active, out);
            active.pop();
            result
        }
        Match(scrutinee, arms) => {
            // A pattern binding aliases the matched inline field. Retire
            // the entire interior of that field, never just the descriptor,
            // when all non-empty arms select a view through that binding.
            let (slot, path) =
                env_param_path_inner(exec, pt, env, *scrutinee, SigPathMode::LoadedValue)?;
            if path.is_empty()
                || !sig_path_is_inline_non_pointer(
                    exec,
                    pt,
                    env.root_domains.get(slot as usize).copied(),
                    &path,
                )
            {
                return None;
            }
            for arm in arms {
                let mut bindings = SmallVec::new();
                collect_pattern_slot_bindings(env.file, arm.pat, slot, &mut bindings);
                let mut value = arm.body;
                if !matches!(env.file.expr(value).kind, Application(..)) {
                    return None;
                }
                loop {
                    if value.is_none() {
                        return None;
                    }
                    match &env.file.expr(value).kind {
                        Block(block) if block.stmts.is_empty() => value = block.expr?,
                        Application(head, args) if args.is_empty() => {
                            if let Projection(base, _) = env.file.expr(*head).kind {
                                value = base;
                            } else if value == arm.body
                                && resolve_expr_to_decl(pt, env.file, *head)
                                    .is_some_and(|decl| Some(decl) == pt.fcu.protocols.empty_view)
                            {
                                break;
                            } else {
                                return None;
                            }
                        }
                        Projection(base, _) => value = *base,
                        ResolvedLocal(name, _) | UnresolvedIdent(name)
                            if bindings.iter().any(|(n, _)| *n == name.as_str()) =>
                        {
                            break;
                        }
                        _ => return None,
                    }
                }
            }
            SignatureGuarantee::KillInteriorPath(slot, &path).encode(out);
            Some(())
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_sig_kill_view_env(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    ae: OwnedExprId,
    active_decls: &mut Vec<DeclId>,
    out: &mut Vec<u32>,
    has_kill: &mut bool,
) {
    let (env, ae) = env_unwrap_transparent(env, ae);
    if ae.is_none() {
        return;
    }
    match &env.file.expr(ae).kind {
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) => {
            if sig_expr_head_name(env.file, *head) == Some("empty_view") {
                return;
            }
            if sig_expr_head_name(env.file, *head) == Some("union_view") {
                for a in args {
                    collect_sig_kill_view_env(
                        exec,
                        pt,
                        env,
                        owned_arg_expr(a),
                        active_decls,
                        out,
                        has_kill,
                    );
                }
                return;
            }
            if args.is_empty()
                && let OwnedExprKind::Projection(receiver, _) = env.file.expr(*head).kind
                && env_is_bare_root_param(env, receiver)
            {
                let mut packet = Vec::new();
                if collect_projected_kills(exec, pt, env, ae, active_decls, &mut packet).is_some()
                    && !packet.is_empty()
                {
                    out.extend_from_slice(&packet);
                    *has_kill = true;
                    return;
                }
            }
        }
        _ => {}
    }
    if let Some(root) = sig_memory_root(env.file, ae) {
        SignatureGuarantee::KillRegion(root).encode(out);
        *has_kill = true;
        return;
    }
    if let Some(slot) = env_root_param(env, ae) {
        if env_is_bare_root_param(env, ae) {
            SignatureGuarantee::Kill(slot).encode(out);
        } else {
            let inner = match &env.file.expr(ae).kind {
                OwnedExprKind::TakeRefCell { target, .. }
                | OwnedExprKind::TakeCell(target)
                | OwnedExprKind::TakeReach(target) => *target,
                _ => ae,
            };
            let (inner_env, inner) = env_unwrap_transparent(env, inner);
            let kill_prefix = match &inner_env.file.expr(inner).kind {
                OwnedExprKind::Application(head, _) => {
                    if let OwnedExprKind::Projection(recv, _) = &inner_env.file.expr(*head).kind {
                        env_param_path_inner(
                            exec,
                            pt,
                            inner_env,
                            *recv,
                            SigPathMode::AllocationOwner,
                        )
                        .filter(|(s, _)| *s == slot)
                        .map(|(_, p)| p)
                        .unwrap_or_default()
                    } else {
                        SmallVec::new()
                    }
                }
                _ => env_param_path(exec, pt, inner_env, inner)
                    .filter(|(s, _)| *s == slot)
                    .map(|(_, p)| p)
                    .unwrap_or_default(),
            };
            let is_direct_alloc =
                storage_depth_env(exec, pt, env, ae, &mut Vec::new()) == Some(StorageDepth::Direct);
            if kill_prefix.is_empty() {
                if is_direct_alloc {
                    SignatureGuarantee::KillAllocation(slot).encode(out);
                } else {
                    SignatureGuarantee::KillInterior(slot).encode(out);
                }
            } else if is_direct_alloc {
                SignatureGuarantee::KillAllocationPath(slot, &kill_prefix).encode(out);
            } else {
                SignatureGuarantee::KillInteriorPath(slot, &kill_prefix).encode(out);
            }
        }
        *has_kill = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_sig_outcome_guarantees_env(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    expr: OwnedExprId,
    active_decls: &mut Vec<DeclId>,
    out: &mut Vec<u32>,
    has_system: &mut bool,
    has_empty: &mut bool,
    has_kill: &mut bool,
    has_connect: &mut bool,
    has_call_outcomes: &mut bool,
) {
    let (env, expr) = env_unwrap_transparent(env, expr);
    if expr.is_none() {
        return;
    }
    match &env.file.expr(expr).kind {
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::And, l, r) => {
            collect_sig_outcome_guarantees_env(
                exec,
                pt,
                env,
                *l,
                active_decls,
                out,
                has_system,
                has_empty,
                has_kill,
                has_connect,
                has_call_outcomes,
            );
            collect_sig_outcome_guarantees_env(
                exec,
                pt,
                env,
                *r,
                active_decls,
                out,
                has_system,
                has_empty,
                has_kill,
                has_connect,
                has_call_outcomes,
            );
        }
        OwnedExprKind::Block(b) => {
            if let Some(tail) = sig_block_value(env.file, b) {
                collect_sig_outcome_guarantees_env(
                    exec,
                    pt,
                    env,
                    tail,
                    active_decls,
                    out,
                    has_system,
                    has_empty,
                    has_kill,
                    has_connect,
                    has_call_outcomes,
                );
            }
        }
        OwnedExprKind::If(_, tb, eb) => {
            if let Some(tail) = sig_block_value(env.file, tb) {
                collect_sig_outcome_guarantees_env(
                    exec,
                    pt,
                    env,
                    tail,
                    active_decls,
                    out,
                    has_system,
                    has_empty,
                    has_kill,
                    has_connect,
                    has_call_outcomes,
                );
            }
            if let Some(else_e) = eb {
                collect_sig_outcome_guarantees_env(
                    exec,
                    pt,
                    env,
                    *else_e,
                    active_decls,
                    out,
                    has_system,
                    has_empty,
                    has_kill,
                    has_connect,
                    has_call_outcomes,
                );
            }
        }
        OwnedExprKind::Match(scrutinee, arms) => {
            let scrut_slot = env_root_param(env, *scrutinee);
            for arm in arms {
                let mut pat_slots: SmallVec<[(&str, u32); 4]> = SmallVec::new();
                if let Some(slot) = scrut_slot {
                    collect_pattern_slot_bindings(env.file, arm.pat, slot, &mut pat_slots);
                }
                let extra: SmallVec<[(&str, SigArgBinding); 4]> = pat_slots
                    .into_iter()
                    .map(|(n, s)| (n, SigArgBinding::Slot(s)))
                    .collect();
                let arm_env = env.with_extra_bindings(&extra);
                collect_sig_outcome_guarantees_env(
                    exec,
                    pt,
                    &arm_env,
                    arm.body,
                    active_decls,
                    out,
                    has_system,
                    has_empty,
                    has_kill,
                    has_connect,
                    has_call_outcomes,
                );
            }
        }
        OwnedExprKind::TakeCallOutcomes(call) => {
            if let Some((fn_slot, arg_slots)) = env_extract_call_param_and_args(env, *call) {
                SignatureGuarantee::CallOutcomesParam(fn_slot, &arg_slots).encode(out);
                *has_call_outcomes = true;
            }
        }
        OwnedExprKind::TakeDropOutcomes(target) => {
            if let Some(slot) = env_root_param(env, *target) {
                SignatureGuarantee::DropOutcomesParam(slot).encode(out);
                *has_call_outcomes = true;
            }
        }
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) => {
            match sig_expr_head_name(env.file, *head) {
                Some("system" | "mem_system_eff") => {
                    *has_system = true;
                    return;
                }
                Some("empty_effect" | "mem_empty_eff") => {
                    *has_empty = true;
                    return;
                }
                Some("connect" | "mem_connect" | "mem_connect_eff") => {
                    if args.len() >= 2 {
                        let (src_env, arg0) = env_unwrap_transparent(env, owned_arg_expr(&args[0]));
                        let arg1 = owned_arg_expr(&args[1]);
                        if let Some(src_slot) = env_root_param(src_env, arg0) {
                            let dst_slot = env_root_param(env, arg1).unwrap_or(u32::MAX);
                            if let OwnedExprKind::Deref(base) = src_env.file.expr(arg0).kind
                                && let Some((root, path)) = env_param_path_inner(
                                    exec,
                                    pt,
                                    src_env,
                                    base,
                                    SigPathMode::LoadedValue,
                                )
                                && root == src_slot
                            {
                                SignatureGuarantee::ConnectDeref(src_slot, dst_slot, &path)
                                    .encode(out);
                            } else {
                                SignatureGuarantee::Connect(src_slot, dst_slot).encode(out);
                            }
                            *has_connect = true;
                        }
                    }
                    return;
                }
                Some("kill" | "mem_kill_eff") => {
                    for a in args {
                        collect_sig_kill_view_env(
                            exec,
                            pt,
                            env,
                            owned_arg_expr(a),
                            active_decls,
                            out,
                            has_kill,
                        );
                    }
                    return;
                }
                Some(
                    "read" | "mem_read_eff" | "write" | "mem_write_eff" | "modify"
                    | "mem_modify_eff" | "move" | "alloc" | "mem_alloc_eff",
                ) => {
                    return;
                }
                _ => {}
            }
            if let Some((decl, spec_file, spec_item, param_args)) =
                resolve_expandable_spec_fn(exec, pt, env, *head, args, active_decls)
                && let OwnedItemKind::Fn(spec_sig, body_id) = &spec_item.kind
            {
                let bindings = build_spec_child_bindings(spec_sig, &param_args);
                let child_env = env.child(&spec_file, bindings);
                active_decls.push(decl);
                collect_sig_outcome_guarantees_env(
                    exec,
                    pt,
                    &child_env,
                    spec_file.body(*body_id).value,
                    active_decls,
                    out,
                    has_system,
                    has_empty,
                    has_kill,
                    has_connect,
                    has_call_outcomes,
                );
                active_decls.pop();
            }
        }
        _ => {}
    }
}

/// Resolve field names against the declared nominal layout. Including the
/// instantiated field type at each step allows paths through generic records.
/// Calls to abstract view functions cannot be represented as structural paths.
fn env_param_path(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    expr: OwnedExprId,
) -> Option<(u32, SmallVec<[u32; 4]>)> {
    env_param_path_inner(exec, pt, env, expr, SigPathMode::General)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SigPathMode {
    General,
    InlineSlot,
    AllocationOwner,
    LoadedValue,
}

fn env_param_path_inner(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    mut env: &SigSubstEnv<'_>,
    mut expr: OwnedExprId,
    mode: SigPathMode,
) -> Option<(u32, SmallVec<[u32; 4]>)> {
    let inline_only = mode != SigPathMode::General;
    let mut names = SmallVec::<[&str; 4]>::new();
    for _ in 0..48 {
        let (e2, x2) = env_unwrap_transparent(env, expr);
        env = e2;
        expr = x2;
        if expr.is_none() {
            break;
        }
        match &env.file.expr(expr).kind {
            OwnedExprKind::Projection(base, name) => {
                names.push(name);
                expr = *base;
            }
            _ if inline_only => break,
            OwnedExprKind::TakeCell(base)
            | OwnedExprKind::TakeReach(base)
            | OwnedExprKind::TakeRefCell { target: base, .. }
            | OwnedExprKind::Ref(base)
            | OwnedExprKind::Deref(base) => expr = *base,
            OwnedExprKind::Application(..) | OwnedExprKind::ExtendedApplication(..) => {
                if let Some(inner) = sig_carried_view_operand(pt, env.file, expr) {
                    expr = inner;
                } else {
                    return None;
                }
            }
            _ => break,
        }
    }
    if inline_only && !env_is_bare_root_param(env, expr) {
        return None;
    }
    let slot = env_root_param(env, expr)?;
    let mut ty = *env.root_domains.get(slot as usize)?;
    let mut path = SmallVec::new();
    let mut through_pointer = false;
    for name in names.into_iter().rev() {
        while let TermData::Pointer(inner) | TermData::Lift(inner) = pt.fcu.pool.view(ty) {
            if inline_only && matches!(pt.fcu.pool.view(ty), TermData::Pointer(_)) {
                if through_pointer || !path.is_empty() {
                    return None;
                }
                through_pointer = true;
            }
            ty = inner;
        }
        let TermData::Nominal { decl, args } = pt.fcu.pool.view(ty) else {
            return None;
        };
        let args: SmallVec<[TermId; 4]> = args.into_iter().collect();
        let hdr = pt.ensure_nominal_header(decl, exec).ok().copied()?;
        let (index, field) = pt
            .fcu
            .pool
            .extra_slice(hdr.fields)
            .chunks_exact(2)
            .enumerate()
            .find(|(_, field)| pt.fcu.pool.sym_str(fcu::SymId(field[0])) == name)?;
        path.push(index as u32);
        ty = semantic_pool::subst_term(&pt.fcu.pool, pt.tid, TermId(field[1]), 0, &args);
    }
    match mode {
        SigPathMode::InlineSlot if path.is_empty() => {
            if !matches!(pt.fcu.pool.view(ty), TermData::Pointer(_)) {
                return None;
            }
        }
        SigPathMode::InlineSlot
            if !through_pointer || matches!(pt.fcu.pool.view(ty), TermData::Pointer(_)) =>
        {
            return None;
        }
        SigPathMode::AllocationOwner
            if path.is_empty() || !matches!(pt.fcu.pool.view(ty), TermData::Nominal { .. }) =>
        {
            return None;
        }
        SigPathMode::LoadedValue if path.is_empty() => {
            if !matches!(pt.fcu.pool.view(ty), TermData::Pointer(_)) {
                return None;
            }
        }
        SigPathMode::LoadedValue if !through_pointer => return None,
        _ => {}
    }
    Some((slot, path))
}

fn is_trait_cast_view_head(file: &OwnedFileHir, head: OwnedExprId) -> bool {
    let head = match &file.expr(head).kind {
        OwnedExprKind::NFApplication(inner, _) => *inner,
        _ => head,
    };
    let OwnedExprKind::Projection(base, _) = &file.expr(head).kind else {
        return false;
    };
    match &file.expr(*base).kind {
        OwnedExprKind::Cast(_, _) | OwnedExprKind::DynCast(_, _) => true,
        OwnedExprKind::Application(as_head, as_args) if as_args.len() == 1 => {
            matches!(&file.expr(*as_head).kind, OwnedExprKind::Projection(_, name) if name == "as")
        }
        _ => false,
    }
}

/// A pointer-valued specification may expose a subrange of its input through
/// a different pointee type. Attribute the access to the entire declared
/// origin, without inspecting a specification body or guessing from its name.
/// Ambiguous origins and abstract views keep the conservative bound.
fn env_access_path(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    expr: OwnedExprId,
) -> Option<(u32, SmallVec<[u32; 4]>)> {
    let (env, expr) = env_unwrap_transparent(env, expr);
    if expr.is_none() {
        return None;
    }
    let integer = |p: Primitive| {
        p.fixed_integer_layout().is_some() || matches!(p, Primitive::Isize | Primitive::Usize)
    };
    let is_index = |arg: &OwnedArg| {
        let OwnedArg::Positional(index) = arg else {
            return false;
        };
        let (idx_env, idx) = env_unwrap_transparent(env, *index);
        if idx.is_none() {
            return false;
        }
        match &idx_env.file.expr(idx).kind {
            OwnedExprKind::Lit(OwnedLit::Integer(_)) => true,
            OwnedExprKind::LiteralConversion { literal, suffix } => {
                !literal.is_none()
                    && matches!(
                        idx_env.file.expr(*literal).kind,
                        OwnedExprKind::Lit(OwnedLit::Integer(_))
                    )
                    && crate::ingest::builtin_name_to_primitive(suffix).is_some_and(integer)
            }
            OwnedExprKind::UnresolvedIdent(_)
            | OwnedExprKind::ResolvedFnParam(..)
            | OwnedExprKind::ResolvedLocal(..) => env_root_param(idx_env, idx)
                .and_then(|slot| idx_env.root_domains.get(slot as usize))
                .is_some_and(
                    |&ty| matches!(pt.fcu.pool.view(ty), TermData::Primitive(p) if integer(p)),
                ),
            _ => false,
        }
    };
    if let OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) =
        &env.file.expr(expr).kind
    {
        if args.iter().all(is_index)
            && let OwnedExprKind::Projection(receiver, _) = env.file.expr(*head).kind
            && let Some((slot, _)) = env_param_path(exec, pt, env, receiver)
        {
            return Some((slot, SmallVec::new()));
        }
        // Trait-projected single-receiver view call like `A.as(Allocator).alloc_state_view(alloc)`.
        if is_trait_cast_view_head(env.file, *head)
            && let [OwnedArg::Positional(actual)] = args.as_slice()
            && let Some(slot) = env_root_param(env, *actual)
        {
            return Some((slot, SmallVec::new()));
        }
        if let [OwnedArg::Positional(actual)] = args.as_slice()
            && let Some(decl) = resolve_expr_to_decl(pt, env.file, *head)
            && pt
                .fcu
                .decls
                .meta(decl)
                .is_some_and(|m| m.flags.contains(DeclFlags::IS_SPEC))
            && let Ok(sig) = pt.ensure_decl_sig(decl, exec).copied()
        {
            let pool = &pt.fcu.pool;
            let formal = pool.term_slice(sig.param_domains);
            if formal.len() == 1
                && matches!(pool.view(formal[0]), TermData::Primitive(p) if integer(p))
                && matches!(
                    pool.view(extract_fn_ret_ty(pool, sig.sig)),
                    TermData::Pointer(_)
                )
                && let Some(slot) = env_root_param(env, *actual)
            {
                return Some((slot, SmallVec::new()));
            }
        }
    }
    let OwnedExprKind::TakeRefCell { target, .. } = &env.file.expr(expr).kind else {
        return env_param_path(exec, pt, env, expr);
    };
    if target.is_none() {
        return None;
    }
    let (target_env, target_u) = env_unwrap_transparent(env, *target);
    let OwnedExprKind::Application(head, args) = &target_env.file.expr(target_u).kind else {
        return env_param_path(exec, pt, env, expr);
    };
    let [OwnedArg::Positional(actual)] = args.as_slice() else {
        return None;
    };
    let decl = resolve_expr_to_decl(pt, target_env.file, *head)?;
    if !pt.fcu.decls.meta(decl)?.flags.contains(DeclFlags::IS_SPEC) {
        return None;
    }
    let sig = *pt.ensure_decl_sig(decl, exec).ok()?;
    let pool = &pt.fcu.pool;
    let formal = pool.term_slice(sig.param_domains);
    if formal.len() != 1
        || !matches!(pool.view(formal[0]), TermData::Pointer(_))
        || !matches!(
            pool.view(extract_fn_ret_ty(pool, sig.sig)),
            TermData::Pointer(_)
        )
    {
        return None;
    }
    let mut origins =
        SignatureGuarantee::decode(pool.extra_slice(sig.result_guarantees)).filter(|g| {
            matches!(
                g,
                SignatureGuarantee::Reach(..) | SignatureGuarantee::ReachDeref(..)
            )
        });
    if origins.next() != Some(SignatureGuarantee::Reach(0, &[])) || origins.next().is_some() {
        return None;
    }
    env_param_path(exec, pt, target_env, *actual)
}

fn sig_memory_root(file: &OwnedFileHir, expr: OwnedExprId) -> Option<u32> {
    let OwnedExprKind::Lit(OwnedLit::Symbol(name)) = &file.expr(expr).kind else {
        return None;
    };
    body_ir::MemoryRootKind::from_symbol(name).map(|root| root as u32)
}

// Keep the member relative to its trait. No session-local DeclId enters
// the signature image, and the implementation can refine the view later.
fn trait_receiver_view(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr: OwnedExprId,
    members: &[DeclId],
    parent_trait: Option<DeclId>,
    params: &[&str],
) -> Option<(u32, u32)> {
    if members.is_empty() || expr.is_none() {
        return None;
    }
    let OwnedExprKind::Application(head, args) = &file.expr(expr).kind else {
        return None;
    };
    let OwnedExprKind::Projection(base, name) = &file.expr(*head).kind else {
        return None;
    };
    let receiver = match (&file.expr(*base).kind, args.as_slice()) {
        // `Self.view(self)`
        (OwnedExprKind::TySelf, [OwnedArg::Positional(receiver)])
            if matches!(file.expr(*receiver).kind, OwnedExprKind::SelfValue) =>
        {
            *receiver
        }
        // `Self.as(Trait).view(self)`
        (OwnedExprKind::Cast(subj, tr_expr), [OwnedArg::Positional(receiver)])
            if matches!(file.expr(*subj).kind, OwnedExprKind::TySelf)
                && matches!(file.expr(*receiver).kind, OwnedExprKind::SelfValue) =>
        {
            if let Some(pt_decl) = parent_trait {
                let resolved_tr = resolve_expr_to_decl(pt, file, *tr_expr);
                let name_matches = pt.fcu.decls.meta(pt_decl).is_some_and(|m| {
                    sig_expr_head_name(file, *tr_expr) == Some(pt.fcu.pool.sym_str(m.name))
                });
                if resolved_tr != Some(pt_decl) && !name_matches {
                    return None;
                }
            }
            *receiver
        }
        // `self.view()`
        (OwnedExprKind::SelfValue, []) => *base,
        _ => return None,
    };
    let slot = sig_expr_root_param(file, receiver, params)?;
    let index = members.iter().position(|&member| {
        pt.fcu.decls.meta(member).is_some_and(|m| {
            m.flags.contains(DeclFlags::IS_SPEC) && pt.fcu.pool.sym_str(m.name) == name.as_str()
        })
    })?;
    let item = &file.items[*file.decl_to_item.get(&members[index])? as usize];
    let (OwnedItemKind::Fn(sig, _) | OwnedItemKind::FnDeclaration(sig)) = &item.kind else {
        return None;
    };
    if sig.params.len() != 1
        || !matches!(
            sig.params[0].ty.kind,
            OwnedTyParamKind::Itself { is_ref: true }
        )
    {
        return None;
    }
    let signature = pt.ensure_decl_sig(members[index], exec).ok()?.sig;
    if extract_fn_ret_ty(&pt.fcu.pool, signature) != TermId::MEMORY_VIEW {
        return None;
    }
    Some((slot, index as u32))
}

/// Resolve an unguarded `W.as(Trait).hook(out, ...)` through the signature's
/// type bound. Require the actual receiver to be a direct `*W` parameter.
/// Projections and instantiated traits require richer substitution metadata.
fn bound_trait_effect(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    expr: OwnedExprId,
    capabilities: &[ClauseItem],
) -> Option<(u32, u32, SmallVec<[u32; 4]>)> {
    let file = env.file;
    let OwnedExprKind::Application(head, args) = &file.expr(expr).kind else {
        return None;
    };
    let OwnedExprKind::Projection(base, name) = &file.expr(*head).kind else {
        return None;
    };
    let (receiver, interface) = match &file.expr(*base).kind {
        OwnedExprKind::Cast(receiver, tr) => (*receiver, *tr),
        OwnedExprKind::Application(h, a) => {
            let OwnedExprKind::Projection(r, n) = &file.expr(*h).kind else {
                return None;
            };
            let [OwnedArg::Positional(t)] = a.as_slice() else {
                return None;
            };
            if n != "as" {
                return None;
            }
            (*r, *t)
        }
        _ => return None,
    };
    let subject_name = match &file.expr(receiver).kind {
        OwnedExprKind::ResolvedClauseParam(n, _) | OwnedExprKind::UnresolvedIdent(n) => n.as_str(),
        _ => return None,
    };
    let slots: SmallVec<[u32; 4]> = args
        .iter()
        .map(|arg| {
            let OwnedArg::Positional(e) = arg else {
                return None;
            };
            if !matches!(
                &file.expr(*e).kind,
                OwnedExprKind::SelfValue
                    | OwnedExprKind::UnresolvedIdent(_)
                    | OwnedExprKind::ResolvedLocal(..)
                    | OwnedExprKind::ResolvedFnParam(..)
            ) {
                return None;
            }
            env_root_param(env, *e)
        })
        .collect::<Option<_>>()?;
    let pool = &pt.fcu.pool;
    let TermData::Pointer(target) = pool.view(*env.root_domains.get(*slots.first()? as usize)?)
    else {
        return None;
    };
    let TermData::Bound {
        index,
        sort: Sort::Type,
        depth: 1,
    } = pool.view(target)
    else {
        return None;
    };
    if pool.sym_str(env.root_clauses.get(index as usize)?.name.get()?) != subject_name {
        return None;
    }
    let trait_decl = resolve_expr_to_decl(pt, file, interface)?;
    let bound = capabilities.iter().position(|c| {
        let ClauseItem::TraitBound {
            subject,
            trait_id,
            trait_args,
        } = c
        else {
            return false;
        };
        *trait_id == trait_decl
            && trait_args.is_empty()
            && matches!(pool.view(*subject), TermData::Bound {
                depth: 0, index: i, sort: Sort::Type
            } if i == index)
    })?;
    let hdr = *pt.ensure_trait_header(trait_decl, exec).ok()?;
    let members = fcu_tyres::decode_decl_slice(pool, hdr.members);
    let ordinal = members.iter().position(|&d| {
        pt.fcu.decls.meta(d).is_some_and(|m| {
            m.flags.contains(DeclFlags::IS_SPEC) && pool.sym_str(m.name) == name.as_str()
        })
    })?;
    let sig = pt.ensure_decl_sig(members[ordinal], exec).ok()?;
    if extract_fn_ret_ty(pool, sig.sig) != TermId::MEMORY_EFFECT
        || pool.extra_slice(sig.param_domains).len() != slots.len()
    {
        return None;
    }
    Some((bound as u32, ordinal as u32, slots))
}

/// Recognize an associated `spec fn` returning `MemoryEffect` in a trait method's `outcomes`
/// clause (e.g. `Self.as(Eq<.Rhs = Rhs>).eq_effect(self, other)` or
/// `Self.as(Splice).splice_effect()`), returning its member ordinal within `parent_trait`.
fn trait_effect_spec(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr: OwnedExprId,
    members: &[DeclId],
    parent_trait: Option<DeclId>,
) -> Option<u32> {
    if members.is_empty() || expr.is_none() {
        return None;
    }
    let OwnedExprKind::Application(head, _) = &file.expr(expr).kind else {
        return None;
    };
    let OwnedExprKind::Projection(base, name) = &file.expr(*head).kind else {
        return None;
    };
    let is_self_expr = |e: OwnedExprId| {
        matches!(
            &file.expr(e).kind,
            OwnedExprKind::TySelf | OwnedExprKind::SelfValue
        ) || matches!(&file.expr(e).kind, OwnedExprKind::UnresolvedIdent(n) if n == "Self")
    };
    let as_trait_expr: Option<OwnedExprId> = match &file.expr(*base).kind {
        OwnedExprKind::Cast(subj, tr_expr) | OwnedExprKind::DynCast(subj, tr_expr)
            if is_self_expr(*subj) =>
        {
            Some(*tr_expr)
        }
        OwnedExprKind::Application(as_head, as_args) if as_args.len() == 1 => {
            if let (OwnedExprKind::Projection(subj, as_name), OwnedArg::Positional(tr_expr)) =
                (&file.expr(*as_head).kind, &as_args[0])
                && as_name == "as"
                && is_self_expr(*subj)
            {
                Some(*tr_expr)
            } else {
                None
            }
        }
        _ => None,
    };
    let target_ok = if is_self_expr(*base) {
        true
    } else if let Some(tr_expr) = as_trait_expr {
        if let Some(pt_decl) = parent_trait {
            let mut tr_head = tr_expr;
            while let OwnedExprKind::NFApplication(h, _)
            | OwnedExprKind::Application(h, _)
            | OwnedExprKind::ExtendedApplication(h, _) = &file.expr(tr_head).kind
            {
                tr_head = *h;
            }
            let resolved_tr = resolve_expr_to_decl(pt, file, tr_head);
            let name_matches = pt.fcu.decls.meta(pt_decl).is_some_and(|m| {
                sig_expr_head_name(file, tr_head) == Some(pt.fcu.pool.sym_str(m.name))
            });
            resolved_tr == Some(pt_decl) || name_matches
        } else {
            true
        }
    } else {
        false
    };
    if !target_ok {
        return None;
    }
    let index = members.iter().position(|&member| {
        pt.fcu.decls.meta(member).is_some_and(|m| {
            m.flags.contains(DeclFlags::IS_SPEC) && pt.fcu.pool.sym_str(m.name) == name.as_str()
        })
    })?;
    let signature = pt.ensure_decl_sig(members[index], exec).ok()?.sig;
    if extract_fn_ret_ty(&pt.fcu.pool, signature) != TermId::MEMORY_EFFECT {
        return None;
    }
    Some(index as u32)
}

#[allow(clippy::too_many_arguments)]
fn collect_sig_access_view_env(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    ae: OwnedExprId,
    read: bool,
    write: bool,
    members: &[DeclId],
    parent_trait: Option<DeclId>,
    active_decls: &mut Vec<DeclId>,
    out: &mut Vec<u32>,
) -> bool {
    let (env, ae) = env_unwrap_transparent(env, ae);
    if ae.is_none() {
        return false;
    }
    match &env.file.expr(ae).kind {
        OwnedExprKind::Block(b) => {
            return sig_block_value(env.file, b).is_some_and(|e| {
                collect_sig_access_view_env(
                    exec,
                    pt,
                    env,
                    e,
                    read,
                    write,
                    members,
                    parent_trait,
                    active_decls,
                    out,
                )
            });
        }
        OwnedExprKind::If(_, tb, eb) => {
            let then_ok = sig_block_value(env.file, tb).is_some_and(|e| {
                collect_sig_access_view_env(
                    exec,
                    pt,
                    env,
                    e,
                    read,
                    write,
                    members,
                    parent_trait,
                    active_decls,
                    out,
                )
            });
            let else_ok = eb.is_none_or(|e| {
                collect_sig_access_view_env(
                    exec,
                    pt,
                    env,
                    e,
                    read,
                    write,
                    members,
                    parent_trait,
                    active_decls,
                    out,
                )
            });
            return then_ok && else_ok;
        }
        OwnedExprKind::Match(scrutinee, arms) => {
            let scrut_slot = env_root_param(env, *scrutinee);
            return arms.iter().all(|arm| {
                let mut pat_slots: SmallVec<[(&str, u32); 4]> = SmallVec::new();
                if let Some(slot) = scrut_slot {
                    collect_pattern_slot_bindings(env.file, arm.pat, slot, &mut pat_slots);
                }
                let extra: SmallVec<[(&str, SigArgBinding); 4]> = pat_slots
                    .into_iter()
                    .map(|(n, s)| (n, SigArgBinding::Slot(s)))
                    .collect();
                let arm_env = env.with_extra_bindings(&extra);
                collect_sig_access_view_env(
                    exec,
                    pt,
                    &arm_env,
                    arm.body,
                    read,
                    write,
                    members,
                    parent_trait,
                    active_decls,
                    out,
                )
            });
        }
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) => {
            if sig_expr_head_name(env.file, *head) == Some("empty_view") {
                return true;
            }
            if sig_expr_head_name(env.file, *head) == Some("union_view") {
                return args.iter().all(|a| {
                    collect_sig_access_view_env(
                        exec,
                        pt,
                        env,
                        owned_arg_expr(a),
                        read,
                        write,
                        members,
                        parent_trait,
                        active_decls,
                        out,
                    )
                });
            }
        }
        _ => {}
    }
    if let Some(root) = sig_memory_root(env.file, ae) {
        if read {
            SignatureGuarantee::ReadRegion(root).encode(out);
        }
        if write {
            SignatureGuarantee::WriteRegion(root).encode(out);
        }
        return true;
    }
    if env.parent.is_none()
        && let Some((slot, view)) = trait_receiver_view(
            exec,
            pt,
            env.file,
            ae,
            members,
            parent_trait,
            env.root_params,
        )
    {
        if read {
            SignatureGuarantee::ReadView(slot, view).encode(out);
        }
        if write {
            SignatureGuarantee::WriteView(slot, view).encode(out);
        }
        return true;
    }
    if let Some(slot) = env_env_view(&pt.fcu.pool, env, ae) {
        if read {
            SignatureGuarantee::ReadEnv(slot).encode(out);
        }
        if write {
            SignatureGuarantee::WriteEnv(slot).encode(out);
        }
        return true;
    }
    if let Some((slot, path)) = env_access_path(exec, pt, env, ae) {
        if read {
            SignatureGuarantee::Read(slot, &path).encode(out);
        }
        if write {
            SignatureGuarantee::Write(slot, &path).encode(out);
        }
        return true;
    }
    if let OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) =
        &env.file.expr(ae).kind
        && let Some((decl, spec_file, spec_item, param_args)) =
            resolve_expandable_spec_fn(exec, pt, env, *head, args, active_decls)
        && let OwnedItemKind::Fn(spec_sig, body_id) = &spec_item.kind
    {
        let bindings = build_spec_child_bindings(spec_sig, &param_args);
        let child_env = env.child(&spec_file, bindings);
        active_decls.push(decl);
        let ok = collect_sig_access_view_env(
            exec,
            pt,
            &child_env,
            spec_file.body(*body_id).value,
            read,
            write,
            members,
            parent_trait,
            active_decls,
            out,
        );
        active_decls.pop();
        return ok;
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn collect_sig_accesses_env(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    expr: OwnedExprId,
    members: &[DeclId],
    parent_trait: Option<DeclId>,
    active_decls: &mut Vec<DeclId>,
    out: &mut Vec<u32>,
) -> bool {
    let (env, expr) = env_unwrap_transparent(env, expr);
    if expr.is_none() {
        return false;
    }
    match &env.file.expr(expr).kind {
        OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::And, l, r) => {
            collect_sig_accesses_env(exec, pt, env, *l, members, parent_trait, active_decls, out)
                && collect_sig_accesses_env(
                    exec,
                    pt,
                    env,
                    *r,
                    members,
                    parent_trait,
                    active_decls,
                    out,
                )
        }
        OwnedExprKind::TakeCallOutcomes(_) | OwnedExprKind::TakeDropOutcomes(_) => true,
        OwnedExprKind::Block(b) => sig_block_value(env.file, b).is_some_and(|e| {
            collect_sig_accesses_env(exec, pt, env, e, members, parent_trait, active_decls, out)
        }),
        OwnedExprKind::If(_, tb, eb) => {
            let then_ok = sig_block_value(env.file, tb).is_some_and(|e| {
                collect_sig_accesses_env(exec, pt, env, e, members, parent_trait, active_decls, out)
            });
            let else_ok = eb.is_none_or(|e| {
                collect_sig_accesses_env(exec, pt, env, e, members, parent_trait, active_decls, out)
            });
            then_ok && else_ok
        }
        OwnedExprKind::Match(scrutinee, arms) => {
            let scrut_slot = env_root_param(env, *scrutinee);
            arms.iter().all(|arm| {
                let mut pat_slots: SmallVec<[(&str, u32); 4]> = SmallVec::new();
                if let Some(slot) = scrut_slot {
                    collect_pattern_slot_bindings(env.file, arm.pat, slot, &mut pat_slots);
                }
                let extra: SmallVec<[(&str, SigArgBinding); 4]> = pat_slots
                    .into_iter()
                    .map(|(n, s)| (n, SigArgBinding::Slot(s)))
                    .collect();
                let arm_env = env.with_extra_bindings(&extra);
                collect_sig_accesses_env(
                    exec,
                    pt,
                    &arm_env,
                    arm.body,
                    members,
                    parent_trait,
                    active_decls,
                    out,
                )
            })
        }
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) => {
            if env.parent.is_none()
                && let Some(ord) =
                    trait_effect_spec(exec, pt, env.file, expr, members, parent_trait)
            {
                SignatureGuarantee::TraitEffect(ord).encode(out);
                let slots: Option<SmallVec<[u32; 4]>> = args
                    .iter()
                    .map(|arg| {
                        let OwnedArg::Positional(e) = arg else {
                            return None;
                        };
                        if !matches!(
                            &env.file.expr(*e).kind,
                            OwnedExprKind::SelfValue
                                | OwnedExprKind::UnresolvedIdent(_)
                                | OwnedExprKind::ResolvedLocal(..)
                                | OwnedExprKind::ResolvedFnParam(..)
                        ) {
                            return None;
                        }
                        env_root_param(env, *e)
                    })
                    .collect();
                if let Some(slots) = slots {
                    SignatureGuarantee::TraitEffectArgs(ord, &slots).encode(out);
                }
                return true;
            }
            if matches!(
                sig_expr_head_name(env.file, *head),
                Some("connect" | "mem_connect" | "mem_connect_eff")
            ) {
                return true;
            }
            let (read, write) = match sig_expr_head_name(env.file, *head) {
                Some("read" | "mem_read_eff") => (true, false),
                Some("write" | "mem_write_eff") => (false, true),
                Some("modify" | "mem_modify_eff") => (true, true),
                Some(
                    "system" | "mem_system_eff" | "empty_effect" | "mem_empty_eff" | "kill"
                    | "mem_kill_eff",
                ) => return true,
                _ => {
                    if let Some((decl, spec_file, spec_item, param_args)) =
                        resolve_expandable_spec_fn(exec, pt, env, *head, args, active_decls)
                        && let OwnedItemKind::Fn(spec_sig, body_id) = &spec_item.kind
                    {
                        let bindings = build_spec_child_bindings(spec_sig, &param_args);
                        let child_env = env.child(&spec_file, bindings);
                        active_decls.push(decl);
                        let ok = collect_sig_accesses_env(
                            exec,
                            pt,
                            &child_env,
                            spec_file.body(*body_id).value,
                            members,
                            parent_trait,
                            active_decls,
                            out,
                        );
                        active_decls.pop();
                        return ok;
                    }
                    return false;
                }
            };
            for arg in args {
                let ae = match arg {
                    OwnedArg::Positional(e) | OwnedArg::Named(_, e) | OwnedArg::Property(_, e) => {
                        *e
                    }
                    _ => return false,
                };
                if !collect_sig_access_view_env(
                    exec,
                    pt,
                    env,
                    ae,
                    read,
                    write,
                    members,
                    parent_trait,
                    active_decls,
                    out,
                ) {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

// Count indirections to separately allocated storage in a specification.
// A projection of an inline field does not cross an allocation boundary.
// Recursive unions are solved at their least fixed point: a back edge adds
// no new storage, and any unresolved or mixed path loses precision.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StorageDepth {
    Empty,
    Direct,
    Nested,
}

// Follow only transparent spec forwarders to the centralized address
// conversion. A pointer return type alone proves no allocation boundary.
fn storage_address_argument(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    mut value: OwnedExprId,
    budget: usize,
) -> Option<OwnedExprId> {
    use OwnedExprKind::*;
    if budget == 0 || value.is_none() {
        return None;
    }
    while let Block(b) = &file.expr(value).kind {
        if !b.stmts.is_empty() {
            return None;
        }
        value = b.expr?;
    }
    let Application(head, args) = &file.expr(value).kind else {
        return None;
    };
    let [OwnedArg::Positional(arg)] = args.as_slice() else {
        return None;
    };
    let decl = resolve_expr_to_decl(pt, file, *head)?;
    let (source, item) = exec.load_decl_hir(pt.fcu, decl)?;
    match &item.kind {
        OwnedItemKind::Const { init, .. }
            if crate::ptc_bridge::is_verification_or_builtin_package_decl(pt.fcu, decl)
                && matches!(&source.expr(*init).kind, Builtin(name) if name == "mem_addr_ptr") =>
        {
            Some(*arg)
        }
        OwnedItemKind::Fn(sig, body) if sig.modifiers.is_spec && !body.is_none() => {
            let [param] = sig.params.as_slice() else {
                return None;
            };
            let forwarded =
                storage_address_argument(exec, pt, &source, source.body(*body).value, budget - 1)?;
            matches!(&source.expr(forwarded).kind,
                ResolvedFnParam(name, _) | ResolvedLocal(name, _) | UnresolvedIdent(name) if *name == param.name)
                .then_some(*arg)
        }
        _ => None,
    }
}

fn storage_pointer_result(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    subject: TermId,
    name: &str,
    budget: usize,
) -> Option<TermId> {
    let key = pt
        .fcu
        .canonicalize_type_head(fcu_tyres::type_head_key_of_term(&pt.fcu.pool, subject));
    let sym = pt.fcu.pool.intern_sym(pt.tid, name);
    let candidates = lookup_inherent_for_head(pt.fcu, pt.tid, key, sym);
    let [method] = candidates.as_slice() else {
        return None;
    };
    let (source, item) = exec.load_decl_hir(pt.fcu, *method)?;
    let OwnedItemKind::Fn(sig, body) = &item.kind else {
        return None;
    };
    if !sig.modifiers.is_spec
        || body.is_none()
        || sig.params.len() != 1
        || !sig.clause_params.is_empty()
    {
        return None;
    }
    let address = storage_address_argument(exec, pt, &source, source.body(*body).value, budget)?;
    let OwnedExprKind::Deref(field) = source.expr(address).kind else {
        return None;
    };
    let domains = [pt.fcu.pool.intern_term(pt.tid, &TermKey::Pointer(subject))];
    let env = SigSubstEnv::root(&source, &["self"], &domains, &[]);
    let (_, path) = env_param_path_inner(exec, pt, &env, field, SigPathMode::LoadedValue)?;
    if path.is_empty()
        || !sig_path_is_inline_non_pointer(exec, pt, Some(subject), &path)
        || storage_receiver_env(exec, pt, &env, field, budget)? != (TermId::USIZE, false)
    {
        return None;
    }
    // Substitute the matched impl parameters, which need not occur in
    // declaration order in the concrete receiver type.
    let parent = pt.fcu.decls.meta(*method)?.parent.get()?;
    let hdr = pt.ensure_impl_header(parent, exec).ok().copied()?;
    let mut bindings = SmallVec::new();
    if !match_impl_subject_with_variadic(exec, pt, hdr.subject, subject, &mut bindings) {
        return None;
    }
    let method_sig = pt.ensure_decl_sig(*method, exec).ok()?.sig;
    let result = function_result(&pt.fcu.pool, method_sig)?;
    // The result is already inside the function binder. Depth zero
    // denotes runtime parameters, depth one the impl's clause frame.
    let result = semantic_pool::subst_term(&pt.fcu.pool, pt.tid, result, 1, &bindings);
    let TermData::Pointer(element) = pt.fcu.pool.view(result) else {
        return None;
    };
    Some(element)
}

fn storage_receiver_env(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    e: OwnedExprId,
    budget: usize,
) -> Option<(TermId, bool)> {
    use OwnedExprKind::*;
    if budget == 0 {
        return None;
    }
    let (env, e) = env_unwrap_transparent(env, e);
    if e.is_none() {
        return None;
    }
    let (mut ty, nested) = match &env.file.expr(e).kind {
        Projection(base, name) => {
            let (ty, n) = storage_receiver_env(exec, pt, env, *base, budget - 1)?;
            let TermData::Nominal { decl, args } = pt.fcu.pool.view(ty) else {
                return None;
            };
            let args: SmallVec<[TermId; 4]> = args.into_iter().collect();
            let hdr = pt.ensure_nominal_header(decl, exec).ok().copied()?;
            let field = pt
                .fcu
                .pool
                .extra_slice(hdr.fields)
                .chunks_exact(2)
                .find(|f| pt.fcu.pool.sym_str(fcu::SymId(f[0])) == name)?;
            (
                semantic_pool::subst_term(&pt.fcu.pool, pt.tid, TermId(field[1]), 0, &args),
                n,
            )
        }
        Application(head, args) if args.is_empty() => {
            let Projection(base, name) = &env.file.expr(*head).kind else {
                return None;
            };
            let (ty, _) = storage_receiver_env(exec, pt, env, *base, budget - 1)?;
            (
                storage_pointer_result(exec, pt, ty, name, budget - 1)?,
                true,
            )
        }
        Index(base, args) if args.len() == 1 => {
            let (ty, _) = storage_receiver_env(exec, pt, env, *base, budget - 1)?;
            let tr = pt.fcu.protocols.trait_decl(fcu::BuiltinAttrId::LangIndex)?;
            let hdr = pt.ensure_trait_header(tr, exec).ok().copied()?;
            let member = fcu_tyres::decode_decl_slice(&pt.fcu.pool, hdr.members)
                .into_iter()
                .find(|&id| {
                    pt.fcu
                        .decls
                        .meta(id)
                        .is_some_and(|m| pt.fcu.pool.sym_str(m.name) == "Output")
                })?;
            (
                normalize_associated_type_term(exec, pt, tr, member, ty, &[TermId::USIZE], 0)?,
                true,
            )
        }
        SelfValue | ResolvedLocal(..) | ResolvedFnParam(..) | UnresolvedIdent(_) => (
            *env.root_domains.get(env_root_param(env, e)? as usize)?,
            false,
        ),
        _ => return None,
    };
    while let TermData::Pointer(t) | TermData::Lift(t) = pt.fcu.pool.view(ty) {
        ty = t;
    }
    Some((ty, nested))
}

fn storage_depth_env(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    e: OwnedExprId,
    stack: &mut Vec<DeclId>,
) -> Option<StorageDepth> {
    use OwnedExprKind::*;
    use StorageDepth::*;
    if stack.len() > 12 {
        return None;
    }
    let (env, e) = env_unwrap_transparent(env, e);
    if e.is_none() {
        return None;
    }
    let merge = |a, b| match (a, b) {
        (Empty, x) | (x, Empty) => Some(x),
        (x, y) if x == y => Some(x),
        _ => None,
    };
    match &env.file.expr(e).kind {
        Block(b) if b.stmts.is_empty() => storage_depth_env(exec, pt, env, b.expr?, stack),
        If(_, b, Some(other)) if b.stmts.is_empty() => merge(
            storage_depth_env(exec, pt, env, b.expr?, stack)?,
            storage_depth_env(exec, pt, env, *other, stack)?,
        ),
        TakeRefCell {
            target,
            range: None,
        } if !target.is_none() => {
            let Application(_, args) = &env.file.expr(*target).kind else {
                return None;
            };
            let [crate::hir_repr::OwnedArg::Positional(address)] = args.as_slice() else {
                return None;
            };
            let Deref(field) = env.file.expr(*address).kind else {
                return None;
            };
            let (ty, indexed) = storage_receiver_env(exec, pt, env, field, 12)?;
            (!indexed && ty == TermId::USIZE).then_some(Direct)
        }
        Application(head, args) => {
            match sig_expr_head_name(env.file, *head) {
                Some("empty_view") if args.is_empty() => return Some(Empty),
                Some("union_view") => {
                    let mut result = Empty;
                    for a in args {
                        let crate::hir_repr::OwnedArg::Positional(v) = a else {
                            return None;
                        };
                        result = merge(result, storage_depth_env(exec, pt, env, *v, stack)?)?;
                    }
                    return Some(result);
                }
                _ => {}
            }
            let Projection(base, name) = &env.file.expr(*head).kind else {
                return None;
            };
            let (ty, nested) = storage_receiver_env(exec, pt, env, *base, 12)?;
            let key = pt
                .fcu
                .canonicalize_type_head(fcu_tyres::type_head_key_of_term(&pt.fcu.pool, ty));
            let sym = pt.fcu.pool.intern_sym(pt.tid, name);
            let candidates = lookup_inherent_for_head(pt.fcu, pt.tid, key, sym);
            let [method] = candidates.as_slice() else {
                return None;
            };
            if stack.contains(method) {
                return Some(Empty);
            }
            let (source, item) = exec.load_decl_hir(pt.fcu, *method)?;
            let OwnedItemKind::Fn(sig, body) = &item.kind else {
                return None;
            };
            if !sig.modifiers.is_spec || body.is_none() {
                return None;
            }
            stack.push(*method);
            let depth = storage_depth(
                exec,
                pt,
                &source,
                source.body(*body).value,
                &["self"],
                &[ty],
                stack,
            );
            stack.pop();
            depth.map(|d| if nested && d == Direct { Nested } else { d })
        }
        _ => None,
    }
}

fn storage_depth(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    e: OwnedExprId,
    params: &[&str],
    domains: &[TermId],
    stack: &mut Vec<DeclId>,
) -> Option<StorageDepth> {
    let env = SigSubstEnv::root(file, params, domains, &[]);
    storage_depth_env(exec, pt, &env, e, stack)
}

fn is_non_provenance_primitive(pool: &semantic_pool::SemanticPool, ty: TermId) -> bool {
    matches!(
        pool.view(ty),
        TermData::Primitive(
            Primitive::Bool
                | Primitive::I8
                | Primitive::I16
                | Primitive::I32
                | Primitive::I64
                | Primitive::I128
                | Primitive::Isize
                | Primitive::U8
                | Primitive::U16
                | Primitive::U32
                | Primitive::U64
                | Primitive::U128
                | Primitive::Usize
                | Primitive::F32
                | Primitive::F64
                | Primitive::Char
                | Primitive::Unit
                | Primitive::Void
                | Primitive::SizedInt { .. }
        )
    )
}

fn sig_path_is_inline_non_pointer(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    root_ty: Option<TermId>,
    path: &[u32],
) -> bool {
    let mut cur = match root_ty {
        Some(ty) => ty,
        None => return false,
    };
    // Peel outer receiver pointer/lift wrappers (`*Self`, `lift *Self`).
    loop {
        match pt.fcu.pool.view(cur) {
            TermData::Pointer(inner) | TermData::Lift(inner) => cur = inner,
            _ => break,
        }
    }
    for &field_idx in path {
        let (decl, arg_vec) = match pt.fcu.pool.view(cur) {
            TermData::Nominal { decl, args } => {
                (decl, args.into_iter().collect::<SmallVec<[TermId; 4]>>())
            }
            _ => return false,
        };
        let Ok(hdr) = pt.ensure_nominal_header(decl, exec).copied() else {
            return false;
        };
        let fields = comptime_vm::decode_nominal_fields(&pt.fcu.pool, hdr.fields);
        let Some(field) = fields.get(field_idx as usize) else {
            return false;
        };
        let fty = if arg_vec.is_empty() {
            field.ty
        } else {
            semantic_pool::subst_term(&pt.fcu.pool, pt.tid, field.ty, 0, &arg_vec)
        };
        let mut unwrapped = fty;
        while let TermData::Lift(inner) = pt.fcu.pool.view(unwrapped) {
            unwrapped = inner;
        }
        if matches!(pt.fcu.pool.view(unwrapped), TermData::Pointer(_)) {
            return false;
        }
        cur = unwrapped;
    }
    true
}

// Keep a receiver's structural path through no-argument forwarding
// methods, including when only one nested view is returned. Without it
// a sibling's interior kill would retire every nested view on the slot.
fn allocation_view_owner(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    target: OwnedExprId,
    active: &mut Vec<DeclId>,
) -> Option<(u32, SmallVec<[u32; 4]>, StorageDepth)> {
    use OwnedExprKind::*;
    let (env, target) = env_unwrap_transparent(env, target);
    if target.is_none() {
        return None;
    }
    let Application(head, args) = &env.file.expr(target).kind else {
        return None;
    };
    if !args.is_empty() {
        return None;
    }
    let Projection(receiver, _) = env.file.expr(*head).kind else {
        return None;
    };
    let depth = storage_depth_env(exec, pt, env, target, &mut Vec::new())?;
    let (receiver_env, receiver) = env_unwrap_transparent(env, receiver);
    let owner = match (depth, &receiver_env.file.expr(receiver).kind) {
        (StorageDepth::Nested, Index(base, indices)) if indices.len() == 1 => *base,
        (StorageDepth::Nested, Application(h, a)) if a.is_empty() => {
            let Projection(base, _) = receiver_env.file.expr(*h).kind else {
                return None;
            };
            base
        }
        (StorageDepth::Direct | StorageDepth::Nested, _) => {
            // A forwarding accessor may name the allocation of an inline
            // field. Keep following its sole receiver so reachability and
            // separated(...) use the same leaf, even below another field.
            if let Some((decl, source, item, actuals)) =
                resolve_expandable_spec_fn(exec, pt, env, *head, args, active)
                && let OwnedItemKind::Fn(sig, body) = &item.kind
                && sig.params.len() == 1
            {
                let child = env.child(&source, build_spec_child_bindings(sig, &actuals));
                active.push(decl);
                let result =
                    allocation_view_owner(exec, pt, &child, source.body(*body).value, active);
                active.pop();
                if let Some(owner) = result.filter(|(_, _, d)| *d == depth) {
                    return Some(owner);
                }
            }
            if depth != StorageDepth::Direct {
                return None;
            }
            receiver
        }
        _ => return None,
    };
    let (slot, path) =
        env_param_path_inner(exec, pt, receiver_env, owner, SigPathMode::AllocationOwner)?;
    Some((slot, path, depth))
}

// A slot-wide nested marker is unsound when a result may borrow both
// an inline field's allocation and storage owned by another field's
// elements. Publish path-specific facts only after proving *every* arm.
// Otherwise the ordinary reachability walk conservatively joins them.
fn collect_allocation_union(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    targets: impl Iterator<Item = OwnedExprId>,
    out: &mut Vec<u32>,
) -> Option<()> {
    let mut roots: Vec<(u32, SmallVec<[u32; 4]>, StorageDepth)> = Vec::new();
    for target in targets {
        let (slot, path, depth) = allocation_view_owner(exec, pt, env, target, &mut Vec::new())?;
        if roots.iter().any(|(s, p, d)| {
            *s == slot && *d != depth && (p.starts_with(&path) || path.starts_with(p))
        }) {
            return None;
        }
        roots.push((slot, path, depth));
    }
    for (slot, path, depth) in roots {
        SignatureGuarantee::Reach(slot, &path).encode(out);
        if depth == StorageDepth::Nested {
            SignatureGuarantee::ReachNestedPath(slot, &path).encode(out);
        } else {
            SignatureGuarantee::ReachAllocation(slot, &path).encode(out);
        }
    }
    Some(())
}

#[allow(clippy::too_many_arguments)]
fn collect_sig_return_reach_target_env(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    env: &SigSubstEnv<'_>,
    t: OwnedExprId,
    single_target: bool,
    active_decls: &mut Vec<DeclId>,
    out: &mut Vec<u32>,
) {
    let (env, t) = env_unwrap_transparent(env, t);
    if t.is_none() {
        return;
    }
    match &env.file.expr(t).kind {
        OwnedExprKind::TakeCallView(call) => {
            if let Some((fn_slot, arg_slots)) = env_extract_call_param_and_args(env, *call) {
                SignatureGuarantee::CallViewParam(fn_slot, &arg_slots).encode(out);
            }
            return;
        }
        OwnedExprKind::Block(b) => {
            if let Some(tail) = sig_block_value(env.file, b) {
                collect_sig_return_reach_target_env(
                    exec,
                    pt,
                    env,
                    tail,
                    single_target,
                    active_decls,
                    out,
                );
            }
            return;
        }
        OwnedExprKind::If(_, tb, eb) => {
            if let Some(tail) = sig_block_value(env.file, tb) {
                collect_sig_return_reach_target_env(exec, pt, env, tail, false, active_decls, out);
            }
            if let Some(else_e) = eb {
                collect_sig_return_reach_target_env(
                    exec,
                    pt,
                    env,
                    *else_e,
                    false,
                    active_decls,
                    out,
                );
            }
            return;
        }
        OwnedExprKind::Match(scrutinee, arms) => {
            let scrut_slot = env_root_param(env, *scrutinee);
            for arm in arms {
                let mut pat_slots: SmallVec<[(&str, u32); 4]> = SmallVec::new();
                if let Some(slot) = scrut_slot {
                    collect_pattern_slot_bindings(env.file, arm.pat, slot, &mut pat_slots);
                }
                let extra: SmallVec<[(&str, SigArgBinding); 4]> = pat_slots
                    .into_iter()
                    .map(|(n, s)| (n, SigArgBinding::Slot(s)))
                    .collect();
                let arm_env = env.with_extra_bindings(&extra);
                collect_sig_return_reach_target_env(
                    exec,
                    pt,
                    &arm_env,
                    arm.body,
                    false,
                    active_decls,
                    out,
                );
            }
            return;
        }
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args)
            if sig_expr_head_name(env.file, *head) == Some("empty_view") =>
        {
            let _ = args;
            return;
        }
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args)
            if sig_expr_head_name(env.file, *head) == Some("union_view") =>
        {
            if single_target
                && resolve_expr_to_decl(pt, env.file, *head).is_some_and(|decl| {
                    crate::ptc_bridge::is_verification_or_builtin_package_decl(pt.fcu, decl)
                })
                && args.iter().all(|a| matches!(a, OwnedArg::Positional(_)))
                && collect_allocation_union(exec, pt, env, args.iter().map(owned_arg_expr), out)
                    .is_some()
            {
                return;
            }
            for a in args {
                collect_sig_return_reach_target_env(
                    exec,
                    pt,
                    env,
                    owned_arg_expr(a),
                    false,
                    active_decls,
                    out,
                );
            }
            return;
        }
        _ => {}
    }
    let carried = sig_carried_view_operand(pt, env.file, t);
    let (env, t) = if let Some(inner) = carried {
        env_unwrap_transparent(env, inner)
    } else {
        (env, t)
    };
    if carried.is_none()
        && let OwnedExprKind::Application(head, args)
        | OwnedExprKind::ExtendedApplication(head, args) = &env.file.expr(t).kind
    {
        if single_target && args.is_empty() {
            if collect_allocation_union(exec, pt, env, std::iter::once(t), out).is_some() {
                return;
            }
            // A mixed or opaque subview may have no precise field path.
            if let OwnedExprKind::Projection(receiver, _) = env.file.expr(*head).kind
                && let Some(depth) = storage_depth_env(exec, pt, env, t, &mut Vec::new())
                && matches!(depth, StorageDepth::Direct | StorageDepth::Nested)
                && let Some(slot) = env_root_param(env, receiver)
            {
                SignatureGuarantee::Reach(slot, &[]).encode(out);
                if depth == StorageDepth::Nested {
                    SignatureGuarantee::ReachNested(slot).encode(out);
                } else if depth == StorageDepth::Direct
                    && matches!(
                        env.file.expr(receiver).kind,
                        OwnedExprKind::SelfValue
                            | OwnedExprKind::ResolvedFnParam(..)
                            | OwnedExprKind::ResolvedLocal(..)
                            | OwnedExprKind::UnresolvedIdent(_)
                    )
                {
                    SignatureGuarantee::ReachAllocation(slot, &[]).encode(out);
                }
                return;
            }
        }
        // Expand `spec fn -> MemoryView` (both single-receiver and multi-arg, including
        // `match` + `'call_view`, across modules and packages).
        if let Some((decl, spec_file, spec_item, param_args)) =
            resolve_expandable_spec_fn(exec, pt, env, *head, args, active_decls)
            && let OwnedItemKind::Fn(spec_sig, body_id) = &spec_item.kind
        {
            let bindings = build_spec_child_bindings(spec_sig, &param_args);
            let child_env = env.child(&spec_file, bindings);
            active_decls.push(decl);
            let mut child_out = Vec::new();
            collect_sig_return_reach_target_env(
                exec,
                pt,
                &child_env,
                spec_file.body(*body_id).value,
                single_target && param_args.len() <= 1,
                active_decls,
                &mut child_out,
            );
            active_decls.pop();
            let collapse_to_whole_slot =
                if env.parent.is_none() && param_args.len() == 1 && !child_out.is_empty() {
                    let receiver = match param_args[0].1 {
                        SigArgBinding::ParentExpr(arg) => env_root_param(env, arg),
                        _ => None,
                    };
                    receiver.and_then(|recv_slot| {
                        let mut all_plain_inline_subfields = true;
                        let mut saw_non_empty_path = false;
                        for g in SignatureGuarantee::decode(&child_out) {
                            match g {
                                SignatureGuarantee::Reach(s, path) if s == recv_slot => {
                                    if !path.is_empty() {
                                        saw_non_empty_path = true;
                                        if !sig_path_is_inline_non_pointer(
                                            exec,
                                            pt,
                                            env.root_domains.get(recv_slot as usize).copied(),
                                            path,
                                        ) {
                                            all_plain_inline_subfields = false;
                                            break;
                                        }
                                    }
                                }
                                _ => {
                                    all_plain_inline_subfields = false;
                                    break;
                                }
                            }
                        }
                        if all_plain_inline_subfields && saw_non_empty_path {
                            Some(recv_slot)
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };
            if let Some(recv_slot) = collapse_to_whole_slot {
                SignatureGuarantee::Reach(recv_slot, &[]).encode(out);
            } else {
                out.extend_from_slice(&child_out);
            }
            return;
        }
        // Unexpandable multi-arg view call: conservatively collect reach from ALL non-scalar
        // arguments (and receiver if any), never silently dropping arguments after arg 0.
        if args.len() > 1 {
            if let OwnedExprKind::Projection(receiver, _) = env.file.expr(*head).kind
                && let Some(slot) = env_root_param(env, receiver)
            {
                SignatureGuarantee::Reach(slot, &[]).encode(out);
            }
            for a in args {
                let ae = owned_arg_expr(a);
                if let Some(slot) = env_root_param(env, ae) {
                    let is_scalar = env
                        .root_domains
                        .get(slot as usize)
                        .is_some_and(|&ty| is_non_provenance_primitive(&pt.fcu.pool, ty));
                    if !is_scalar {
                        SignatureGuarantee::Reach(slot, &[]).encode(out);
                    }
                } else if let Some(env_slot) = env_env_view(&pt.fcu.pool, env, ae) {
                    SignatureGuarantee::ReachEnv(env_slot).encode(out);
                }
            }
            return;
        }
    }
    if let Some(slot) = env_root_param(env, t) {
        let path = env_param_path(exec, pt, env, t)
            .map(|(_, path)| path)
            .unwrap_or_default();
        if matches!(env.file.expr(t).kind, OwnedExprKind::Deref(_)) {
            SignatureGuarantee::ReachDeref(slot, &path).encode(out);
        } else {
            let depth = if single_target && env.parent.is_none() {
                storage_depth(
                    exec,
                    pt,
                    env.file,
                    t,
                    env.root_params,
                    env.root_domains,
                    &mut Vec::new(),
                )
            } else {
                None
            };
            if depth == Some(StorageDepth::Direct)
                && let OwnedExprKind::Application(head, args) = &env.file.expr(t).kind
                && args.is_empty()
                && let OwnedExprKind::Projection(receiver, _) = env.file.expr(*head).kind
            {
                if let Some((_, owner)) =
                    env_param_path_inner(exec, pt, env, receiver, SigPathMode::AllocationOwner)
                {
                    SignatureGuarantee::Reach(slot, &owner).encode(out);
                    SignatureGuarantee::ReachAllocation(slot, &owner).encode(out);
                } else if path.is_empty() && env_root_param(env, receiver) == Some(slot) {
                    SignatureGuarantee::Reach(slot, &[]).encode(out);
                    SignatureGuarantee::ReachAllocation(slot, &[]).encode(out);
                } else {
                    SignatureGuarantee::Reach(slot, &path).encode(out);
                }
            } else {
                SignatureGuarantee::Reach(slot, &path).encode(out);
                if depth == Some(StorageDepth::Nested) {
                    SignatureGuarantee::ReachNested(slot).encode(out);
                }
            }
        }
    } else if let Some(env_slot) = env_env_view(&pt.fcu.pool, env, t) {
        SignatureGuarantee::ReachEnv(env_slot).encode(out);
    }
}

#[derive(Clone, Copy)]
enum ReturnReach {
    Implicit,
    Parameter,
    Other,
}

fn collect_callback_param_reach(
    file: &OwnedFileHir,
    mut ty_expr: OwnedExprId,
    param_slot: u32,
    out: &mut Vec<u32>,
) {
    loop {
        if ty_expr.is_none() {
            return;
        }
        match &file.expr(ty_expr).kind {
            OwnedExprKind::TyClosure(_, inner)
            | OwnedExprKind::EffectQualifiedType(_, inner)
            | OwnedExprKind::ErrorQualifiedType(_, inner)
            | OwnedExprKind::ReachabilityQualifiedType { inner, .. } => {
                ty_expr = *inner;
            }
            _ => break,
        }
    }
    let OwnedExprKind::TyFnArrow(lhs, rhs) = &file.expr(ty_expr).kind else {
        return;
    };
    let OwnedExprKind::TyFn { params, .. } = &file.expr(*lhs).kind else {
        return;
    };
    let mut cb_param_names: SmallVec<[Option<&str>; 8]> = SmallVec::with_capacity(params.len());
    for p in params {
        let name = match &p.kind {
            OwnedTyParamKind::PositionalDependencyCatched(n, _)
            | OwnedTyParamKind::Optional(n, _, _)
            | OwnedTyParamKind::Variadic(n, _) => Some(n.as_str()),
            _ => None,
        };
        cb_param_names.push(name);
    }
    let mut targets = SmallVec::<[OwnedExprId; 4]>::new();
    let mut cur = *rhs;
    while !cur.is_none() {
        match &file.expr(cur).kind {
            OwnedExprKind::ReachabilityQualifiedType {
                targets: group,
                inner,
            } => {
                targets.extend_from_slice(group);
                cur = *inner;
            }
            OwnedExprKind::ErrorQualifiedType(_, res)
            | OwnedExprKind::EffectQualifiedType(_, res) => {
                cur = *res;
            }
            _ => break,
        }
    }
    if targets.is_empty() {
        return;
    }
    let mut seen: SmallVec<[u32; 4]> = SmallVec::new();
    for target in targets {
        let mut root = target;
        while !root.is_none() {
            match &file.expr(root).kind {
                OwnedExprKind::Projection(base, _)
                | OwnedExprKind::Application(base, _)
                | OwnedExprKind::ExtendedApplication(base, _)
                | OwnedExprKind::Deref(base)
                | OwnedExprKind::TakeRefCell { target: base, .. }
                | OwnedExprKind::TakeCell(base) => {
                    root = *base;
                }
                _ => break,
            }
        }
        if root.is_none() {
            continue;
        }
        let matched = match &file.expr(root).kind {
            OwnedExprKind::UnresolvedIdent(name)
            | OwnedExprKind::ResolvedFnParam(name, _)
            | OwnedExprKind::ResolvedLocal(name, _) => cb_param_names
                .iter()
                .position(|n| *n == Some(name.as_str()))
                .map(|idx| idx as u32),
            _ => None,
        };
        if let Some(cb_idx) = matched
            && !seen.contains(&cb_idx)
        {
            seen.push(cb_idx);
            SignatureGuarantee::CallbackParamReach(param_slot, cb_idx).encode(out);
        }
    }
}

fn collect_sig_return_reachability(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    mut expr: OwnedExprId,
    params: &[&str],
    domains: &[TermId],
    clauses: &[ParamDecl],
    trait_members: &[DeclId],
    parent_trait: Option<DeclId>,
    out: &mut Vec<u32>,
) -> ReturnReach {
    let root_env = SigSubstEnv::root(file, params, domains, clauses);
    // Chained and grouped qualifiers are both a single union. Inspect
    // all targets before granting any fact about a whole parameter.
    let mut targets = SmallVec::<[OwnedExprId; 4]>::new();
    while !expr.is_none() {
        match &file.expr(expr).kind {
            OwnedExprKind::ReachabilityQualifiedType {
                targets: group,
                inner,
            } => {
                targets.extend_from_slice(group);
                expr = *inner;
            }
            OwnedExprKind::ErrorQualifiedType(_, res)
            | OwnedExprKind::EffectQualifiedType(_, res) => expr = *res,
            _ => break,
        }
    }

    // No recorded origin is also possible for an opaque result. Preserve
    // a positive proof only for the protocol declaration and the whole union.
    if let [target] = targets.as_slice()
        && !target.is_none()
        && let OwnedExprKind::Application(head, args)
        | OwnedExprKind::ExtendedApplication(head, args) = &file.expr(*target).kind
        && args.is_empty()
        && let Some(decl) = resolve_expr_to_decl(pt, file, *head)
        && Some(decl) == pt.fcu.protocols.empty_view
    {
        SignatureGuarantee::ReachEmpty.encode(out);
        return ReturnReach::Other;
    }

    if targets.len() > 1
        && collect_allocation_union(exec, pt, &root_env, targets.iter().copied(), out).is_some()
    {
        return ReturnReach::Other;
    }
    for &t in &targets {
        if let Some((slot, view)) =
            trait_receiver_view(exec, pt, file, t, trait_members, parent_trait, params)
        {
            SignatureGuarantee::ReachView(slot, view).encode(out);
            SignatureGuarantee::Reach(slot, &[]).encode(out);
            continue;
        }
        collect_sig_return_reach_target_env(
            exec,
            pt,
            &root_env,
            t,
            targets.len() == 1,
            &mut Vec::new(),
            out,
        );
    }

    // A range or loaded pointer may denote a backing allocation.
    if let [t] = targets.as_slice()
        && !t.is_none()
        && parent_trait.is_none()
        && let OwnedExprKind::TakeRefCell {
            target,
            range: None,
        } = &file.expr(*t).kind
        && let Some((slot, path)) =
            env_param_path_inner(exec, pt, &root_env, *target, SigPathMode::InlineSlot)
    {
        SignatureGuarantee::ReachSlot(slot, &path).encode(out);
    }

    // A projection, nested allocation, or opaque member of a union
    // can contribute the very same Reach(slot, []) summary. Certify
    // the whole source while we still have all the declared targets.
    match targets.as_slice() {
        [] => ReturnReach::Implicit,
        [target]
            if !target.is_none()
                && matches!(
                    &file.expr(*target).kind,
                    OwnedExprKind::SelfValue
                        | OwnedExprKind::ResolvedFnParam(..)
                        | OwnedExprKind::ResolvedLocal(..)
                        | OwnedExprKind::UnresolvedIdent(_)
                )
                && env_root_param(&root_env, *target).is_some() =>
        {
            ReturnReach::Parameter
        }
        _ => ReturnReach::Other,
    }
}

fn expr_contains_system_call(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr: OwnedExprId,
    active_decls: &mut Vec<DeclId>,
    depth: u32,
) -> bool {
    if depth > 16 || expr.is_none() {
        return false;
    }
    match &file.expr(expr).kind {
        OwnedExprKind::Application(head, args) | OwnedExprKind::ExtendedApplication(head, args) => {
            if matches!(
                sig_expr_head_name(file, *head),
                Some("system" | "mem_system_eff")
            ) {
                return true;
            }
            if active_decls.len() < 16
                && let Some(decl) = resolve_expr_to_decl(pt, file, *head)
                && !active_decls.contains(&decl)
                && pt
                    .fcu
                    .decls
                    .meta(decl)
                    .is_some_and(|m| m.flags.contains(DeclFlags::IS_SPEC))
                && let Some((spec_file, spec_item)) = exec.load_decl_hir(pt.fcu, decl)
                && let OwnedItemKind::Fn(spec_sig, body_id) = &spec_item.kind
                && spec_sig.modifiers.is_spec
                && !body_id.is_none()
            {
                active_decls.push(decl);
                let found = expr_contains_system_call(
                    exec,
                    pt,
                    &spec_file,
                    spec_file.body(*body_id).value,
                    active_decls,
                    depth + 1,
                );
                active_decls.pop();
                if found {
                    return true;
                }
            }
            args.iter().any(|a| {
                expr_contains_system_call(
                    exec,
                    pt,
                    file,
                    owned_arg_expr(a),
                    active_decls,
                    depth + 1,
                )
            })
        }
        OwnedExprKind::Binary(_, l, r) => {
            expr_contains_system_call(exec, pt, file, *l, active_decls, depth + 1)
                || expr_contains_system_call(exec, pt, file, *r, active_decls, depth + 1)
        }
        OwnedExprKind::Block(b) => {
            b.expr.is_some_and(|t| {
                expr_contains_system_call(exec, pt, file, t, active_decls, depth + 1)
            }) || b
                .stmts
                .iter()
                .any(|&s| expr_contains_system_call(exec, pt, file, s, active_decls, depth + 1))
        }
        OwnedExprKind::If(_, tb, eb) => {
            tb.expr.is_some_and(|t| {
                expr_contains_system_call(exec, pt, file, t, active_decls, depth + 1)
            }) || eb.is_some_and(|e| {
                expr_contains_system_call(exec, pt, file, e, active_decls, depth + 1)
            })
        }
        OwnedExprKind::Match(_, arms) => arms.iter().any(|arm| {
            expr_contains_system_call(exec, pt, file, arm.body, active_decls, depth + 1)
        }),
        OwnedExprKind::Return(Some(v)) | OwnedExprKind::Semi(v) => {
            expr_contains_system_call(exec, pt, file, *v, active_decls, depth + 1)
        }
        _ => false,
    }
}

fn collect_spec_effect_call_names<'a>(
    file: &'a OwnedFileHir,
    expr: OwnedExprId,
    out: &mut SmallVec<[&'a str; 4]>,
    depth: u32,
) {
    if depth > 12 || expr.is_none() {
        return;
    }
    match &file.expr(expr).kind {
        OwnedExprKind::Binary(_, l, r) => {
            collect_spec_effect_call_names(file, *l, out, depth + 1);
            collect_spec_effect_call_names(file, *r, out, depth + 1);
        }
        OwnedExprKind::Application(head, _) | OwnedExprKind::ExtendedApplication(head, _) => {
            if let Some(n) = sig_expr_head_name(file, *head) {
                out.push(n);
            }
        }
        _ => {}
    }
}

fn impl_method_inherits_trait_system_outcome(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    impl_file: &OwnedFileHir,
    imp: &crate::hir_repr::OwnedImplDef,
    trait_decl: DeclId,
    method_name: fcu::SymId,
) -> bool {
    let Some((tr_file, tr_item)) = exec.load_decl_hir(pt.fcu, trait_decl) else {
        return false;
    };
    let OwnedItemKind::Trait(tr_def) = &tr_item.kind else {
        return false;
    };
    let mut spec_names: SmallVec<[&str; 4]> = SmallVec::new();
    for &tm_decl in &tr_def.items {
        if pt.fcu.decls.meta(tm_decl).map(|m| m.name) != Some(method_name) {
            continue;
        }
        let Some(&tm_idx) = tr_file.decl_to_item.get(&tm_decl) else {
            continue;
        };
        let tm_sig = match &tr_file.items[tm_idx as usize].kind {
            OwnedItemKind::Fn(s, _) | OwnedItemKind::FnDeclaration(s) => s,
            _ => continue,
        };
        for c in &tm_sig.clause_constraints {
            match &c.kind {
                OwnedClauseConstraintKind::OutcomeUnconditional(e) => {
                    let mut active = Vec::new();
                    if expr_contains_system_call(exec, pt, &tr_file, *e, &mut active, 0) {
                        return true;
                    }
                    collect_spec_effect_call_names(&tr_file, *e, &mut spec_names, 0);
                }
                OwnedClauseConstraintKind::OutcomeCases(cases) => {
                    for oc in cases {
                        let mut active = Vec::new();
                        if expr_contains_system_call(exec, pt, &tr_file, oc.effect, &mut active, 0)
                        {
                            return true;
                        }
                        collect_spec_effect_call_names(&tr_file, oc.effect, &mut spec_names, 0);
                    }
                }
                _ => {}
            }
        }
    }
    if spec_names.is_empty() {
        return false;
    }
    for &im_decl in &imp.items {
        let Some(im_meta) = pt.fcu.decls.meta(im_decl) else {
            continue;
        };
        if !im_meta.flags.contains(DeclFlags::IS_SPEC) {
            continue;
        }
        let im_name = pt.fcu.pool.sym_str(im_meta.name);
        if !spec_names.iter().any(|&sn| sn == im_name) {
            continue;
        }
        if let Some(&im_idx) = impl_file.decl_to_item.get(&im_decl) {
            if let OwnedItemKind::Fn(_, body_id) = &impl_file.items[im_idx as usize].kind {
                let mut active = Vec::new();
                if expr_contains_system_call(
                    exec,
                    pt,
                    impl_file,
                    impl_file.body(*body_id).value,
                    &mut active,
                    0,
                ) {
                    return true;
                }
            }
        }
    }
    false
}

/// Structural overlap check for two impl subject patterns (used for `Copy`/`Drop`/`Linear`
/// mutual-exclusion checks so disjoint concrete impls like `Wrap<i32>` vs `Wrap<String>` do not
/// falsely conflict, while `Wrap<T>` and `Wrap<i32>` do).
fn subjects_can_overlap(
    pool: &semantic_pool::SemanticPool,
    a: TermId,
    b: TermId,
    depth: u32,
) -> bool {
    if depth > 12 || a == b {
        return true;
    }
    match (pool.view(a), pool.view(b)) {
        (TermData::Bound { .. } | TermData::Rigid { .. }, _)
        | (_, TermData::Bound { .. } | TermData::Rigid { .. }) => true,
        (TermData::Nominal { decl: d1, args: a1 }, TermData::Nominal { decl: d2, args: a2 }) => {
            if d1 != d2 {
                return false;
            }
            let v1: SmallVec<[TermId; 4]> = a1.into_iter().collect();
            let v2: SmallVec<[TermId; 4]> = a2.into_iter().collect();
            v1.len() == v2.len()
                && v1
                    .iter()
                    .zip(v2.iter())
                    .all(|(&x, &y)| subjects_can_overlap(pool, x, y, depth + 1))
        }
        (TermData::Pointer(x), TermData::Pointer(y))
        | (TermData::Optional(x), TermData::Optional(y)) => {
            subjects_can_overlap(pool, x, y, depth + 1)
        }
        (TermData::Tuple(x), TermData::Tuple(y)) => {
            let v1: SmallVec<[TermId; 4]> = x.into_iter().collect();
            let v2: SmallVec<[TermId; 4]> = y.into_iter().collect();
            v1.len() == v2.len()
                && v1
                    .iter()
                    .zip(v2.iter())
                    .all(|(&p, &q)| subjects_can_overlap(pool, p, q, depth + 1))
        }
        _ => false,
    }
}

/// Check whether a type term is `Linear` (directly via `impl Linear` or structurally
/// containing a linear component).
pub fn is_type_linear(fcu: &Fcu, ty: TermId, _depth: u32) -> bool {
    if matches!(
        fcu.pool.view(ty),
        TermData::Primitive(Primitive::Continuation)
    ) {
        return true;
    }
    fcu.requires_exact_use(ty, &[])
}

/// Build and validate a foreign function type once the attribute expression
/// has been evaluated by the same path used for declaration attachments.
pub(crate) fn eval_foreign_fn_type(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    target: OwnedExprId,
    scope: &TypeEvalScope,
    span: SourceSpan,
    abi: semantic_pool::AbiKind,
) -> ElabResult<TermId> {
    let pool = &pt.fcu.pool;
    let tid = pt.tid;
    // A foreign variadic tail belongs to the call ABI, not to the fixed
    // parameter list. Other function types use ordinary type elaboration.
    let (head, result) = match &file.expr(target).kind {
        OwnedExprKind::TyFnArrow(lhs, rhs) => (*lhs, Some(*rhs)),
        _ => (target, None),
    };
    let (inner_ty, variadic) = if let OwnedExprKind::TyFn {
        is_comptime: false,
        is_nf: false,
        is_pure,
        is_unsafe,
        params,
    } = &file.expr(head).kind
        && let Some((tail, fixed)) = params.split_last()
        && matches!(tail.kind, OwnedTyParamKind::Variadic(..))
    {
        let mut fn_scope = scope.shifted_by(pool, tid, 1);
        let mut specs = SmallVec::<[ParamSpec; 8]>::with_capacity(fixed.len());
        for (i, param) in fixed.iter().enumerate() {
            let (ty, sort) = elaborate_ty_param(exec, pt, file, param, &fn_scope)?;
            specs.push(ParamSpec { ty, sort });
            if let OwnedTyParamKind::PositionalDependencyCatched(name, _)
            | OwnedTyParamKind::Optional(name, _, _) = &param.kind
            {
                let term = pool.intern_term(
                    tid,
                    &TermKey::Bound {
                        depth: 0,
                        index: i as u32,
                        sort,
                    },
                );
                fn_scope.params.push((name.clone(), None, term, ty, sort));
            }
        }
        let result = match result {
            Some(rhs) => eval_type_expr(exec, pt, file, rhs, &fn_scope)?,
            None => TermId::VOID,
        };
        let mut ty = pool.intern_term(
            tid,
            &TermKey::Function {
                params: &specs,
                result,
            },
        );
        if *is_pure {
            ty = pool.intern_term(tid, &TermKey::PureFunction(ty));
        }
        if *is_unsafe {
            ty = pool.intern_term(tid, &TermKey::UnsafeFunction(ty));
        }
        (ty, true)
    } else {
        (eval_type_expr(exec, pt, file, target, scope)?, false)
    };
    let mut base = inner_ty;
    let mut fn_parts: Option<(SmallVec<[ParamSpec; 8]>, TermId)> = None;
    loop {
        match pt.fcu.pool.view(base) {
            TermData::PureFunction(inner) | TermData::UnsafeFunction(inner) => base = inner,
            TermData::AbiFunction { .. } => {
                return Err(sig_error(
                    pt.fcu,
                    pt.active_unit,
                    file.file_id,
                    span,
                    "duplicate ABI annotation on function type",
                ));
            }
            TermData::Function { params, result, .. } => {
                fn_parts = Some((params.iter().copied().collect(), result));
                break;
            }
            _ => break,
        }
    }
    if let Some((param_list, result)) = fn_parts {
        let stripped = check_foreign_result(pt.fcu, pt.active_unit, file.file_id, span, result)?;
        for p in &param_list {
            if p.sort != Sort::Runtime {
                return Err(sig_error(
                    pt.fcu,
                    pt.active_unit,
                    file.file_id,
                    span,
                    "C ABI function pointer cannot take comptime parameters",
                ));
            }
            check_foreign_abi_type(exec, pt, pt.active_unit, file.file_id, span, p.ty, false, 0)?;
        }
        check_foreign_abi_type(
            exec,
            pt,
            pt.active_unit,
            file.file_id,
            span,
            stripped,
            true,
            0,
        )?;
    } else {
        return Err(sig_error(
            pt.fcu,
            pt.active_unit,
            file.file_id,
            span,
            "ABI attribute requires a runtime function type",
        ));
    }
    return Ok(pt.fcu.pool.intern_term(
        tid,
        &TermKey::AbiFunction {
            abi,
            variadic,
            inner: inner_ty,
        },
    ));
}

/// Foreign entry points and function pointers have no Flurry evidence slots.
/// Check before ABI erasure. Do not descend into a function-valued result or
/// turn a user error row into an algebraic effect. Returns the result type with
/// empty outer `Computation` layers stripped.
fn check_foreign_result(
    fcu: &Fcu,
    unit: AnalUnit,
    file: fcu::FileId,
    span: fcu::SourceSpan,
    mut ty: TermId,
) -> ElabResult<TermId> {
    while let TermData::Computation { effects, result } = fcu.pool.view(ty) {
        if !effects.is_empty() {
            return Err(sig_error(
                fcu,
                unit,
                file,
                span,
                "C ABI requires an empty effect row; install handlers inside a Flurry wrapper",
            ));
        }
        ty = result;
    }
    Ok(ty)
}

#[allow(clippy::too_many_arguments)]
fn check_foreign_fn_signature(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    unit: AnalUnit,
    file: fcu::FileId,
    fn_span: fcu::SourceSpan,
    type_params: &[ParamDecl],
    clause_params: &[crate::hir_repr::OwnedClauseParam],
    param_specs: &[ParamSpec],
    hir_params: &[crate::hir_repr::OwnedFnParam],
    result_ty: TermId,
) -> ElabResult<()> {
    // 1. C ABI forbids implicit runtime-dependent `quote` environment parameters
    //    (`docs/algebraic-effect-and-delimited-continuation/effect-abi.md#L202`).
    for cp in clause_params {
        if cp.is_quote {
            return Err(sig_error(
                pt.fcu,
                unit,
                file,
                cp.span,
                "C ABI function cannot declare implicit `quote` runtime environment parameters",
            ));
        }
    }
    for pd in type_params {
        if pd.sort == Sort::Runtime {
            return Err(sig_error(
                pt.fcu,
                unit,
                file,
                fn_span,
                "C ABI function cannot declare implicit `quote` runtime environment parameters",
            ));
        }
    }

    // 2. Empty effect row on the result type.
    let stripped_res = check_foreign_result(pt.fcu, unit, file, fn_span, result_ty)?;

    // 3. Validate every fixed parameter type and return type for C ABI compatibility.
    for (idx, ps) in param_specs.iter().enumerate() {
        let pspan = hir_params.get(idx).map_or(fn_span, |p| p.span);
        if ps.sort != Sort::Runtime {
            return Err(sig_error(
                pt.fcu,
                unit,
                file,
                pspan,
                "C ABI function cannot take comptime parameters",
            ));
        }
        check_foreign_abi_type(exec, pt, unit, file, pspan, ps.ty, false, 0)?;
    }
    check_foreign_abi_type(exec, pt, unit, file, fn_span, stripped_res, true, 0)?;
    Ok(())
}

fn is_foreign_abi_fn_type(pool: &semantic_pool::SemanticPool, mut ty: TermId) -> bool {
    for _ in 0..4 {
        match pool.view(ty) {
            TermData::AbiFunction { .. } => return true,
            TermData::PureFunction(inner) | TermData::UnsafeFunction(inner) => ty = inner,
            _ => return false,
        }
    }
    false
}

fn is_ffi_nullable_pointer_inner(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    inner: TermId,
) -> bool {
    if (matches!(pt.fcu.pool.view(inner), TermData::Pointer(_))
        && pt.fcu.pool.borrowed_dyn_target(inner).is_none())
        || is_foreign_abi_fn_type(&pt.fcu.pool, inner)
    {
        return true;
    }
    let nom_info: Option<(DeclId, SmallVec<[TermId; 4]>)> = match pt.fcu.pool.view(inner) {
        TermData::Nominal { decl, args } => Some((decl, args.into_iter().collect())),
        _ => None,
    };
    if let Some((decl, args)) = nom_info {
        if let Some(opt_tr) = pt.fcu.protocols.option_case_trait {
            pt.ensure_trait_impl_headers_for_term(opt_tr, inner, exec);
        }
        if !pt.fcu.has_option_case_impl(inner) {
            return false;
        }
        if let Ok(nh) = pt.ensure_nominal_header(decl, exec).copied()
            && nh.packed_mode != semantic_pool::PackedMode::Bit as u8
            && matches!(
                nh.kind,
                DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype
            )
        {
            let raw_fty_opt = {
                let fw = pt.fcu.pool.extra_slice(nh.fields);
                (fw.len() == 2).then(|| TermId(fw[1]))
            };
            if let Some(raw_fty) = raw_fty_opt {
                let fty = if args.is_empty() {
                    raw_fty
                } else {
                    semantic_pool::subst_term(&pt.fcu.pool, pt.tid, raw_fty, 0, &args)
                };
                return pt.fcu.pool.borrowed_dyn_target(fty).is_none()
                    && matches!(
                        pt.fcu.pool.view(fty),
                        TermData::Pointer(_) | TermData::Primitive(Primitive::Usize)
                    )
                    || is_foreign_abi_fn_type(&pt.fcu.pool, fty);
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn check_foreign_abi_type(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    unit: AnalUnit,
    file: fcu::FileId,
    span: fcu::SourceSpan,
    ty: TermId,
    is_return: bool,
    depth: u32,
) -> ElabResult<()> {
    let reject = |fcu: &Fcu, detail: &str| {
        let ty_str = crate::type_display::format_term(fcu, ty);
        let pos = if is_return { "return" } else { "parameter" };
        Err(sig_error(
            fcu,
            unit,
            file,
            span,
            format!("non-C-ABI {pos} type `{ty_str}`: {detail}"),
        ))
    };

    if depth > 8 {
        return reject(pt.fcu, "type nesting exceeds C ABI inspection depth");
    }

    let view_kind = {
        match pt.fcu.pool.view(ty) {
            TermData::Nominal { decl, args } => {
                let args_owned: SmallVec<[TermId; 4]> = args.into_iter().collect();
                Some(Ok((decl, args_owned)))
            }
            TermData::Optional(inner) => Some(Err(inner)),
            _ => None,
        }
    };
    if let Some(special) = view_kind {
        return match special {
            Err(inner) => {
                if is_ffi_nullable_pointer_inner(exec, pt, inner) {
                    Ok(())
                } else {
                    reject(
                        pt.fcu,
                        "Flurry optional type `?T` is only C ABI compatible for nullable pointer niche types",
                    )
                }
            }
            Ok((decl, args)) => {
                let Ok(nh) = pt.ensure_nominal_header(decl, exec).copied() else {
                    return reject(
                        pt.fcu,
                        "nominal type header unavailable for C ABI validation",
                    );
                };
                if nh.is_comptime_only {
                    return reject(pt.fcu, "comptime-only type cannot cross a C ABI boundary");
                }
                if nh.packed_mode == semantic_pool::PackedMode::Bit as u8 {
                    return reject(
                        pt.fcu,
                        "`^attrs.packed.bit` type has no C ABI representation",
                    );
                }
                match nh.kind {
                    DeclKind::Union => {
                        let field_tys: SmallVec<[TermId; 8]> = {
                            let fw = pt.fcu.pool.extra_slice(nh.fields);
                            fw.chunks_exact(2).map(|pair| TermId(pair[1])).collect()
                        };
                        if field_tys.is_empty() {
                            reject(
                                pt.fcu,
                                "zero-sized union cannot be passed or returned by value across C ABI",
                            )
                        } else {
                            for raw_fty in field_tys {
                                let fty = if args.is_empty() {
                                    raw_fty
                                } else {
                                    semantic_pool::subst_term(
                                        &pt.fcu.pool,
                                        pt.tid,
                                        raw_fty,
                                        0,
                                        &args,
                                    )
                                };
                                check_foreign_abi_type(
                                    exec,
                                    pt,
                                    unit,
                                    file,
                                    span,
                                    fty,
                                    is_return,
                                    depth + 1,
                                )?;
                            }
                            Ok(())
                        }
                    }
                    DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype => {
                        let field_tys: SmallVec<[TermId; 8]> = {
                            let fw = pt.fcu.pool.extra_slice(nh.fields);
                            fw.chunks_exact(2).map(|pair| TermId(pair[1])).collect()
                        };
                        if field_tys.is_empty() {
                            reject(
                                pt.fcu,
                                "zero-sized struct cannot be passed or returned by value across C ABI",
                            )
                        } else if field_tys.len() > 1
                            && !pt.fcu.decls.checked_flags(decl).contains(DeclFlags::C_ABI)
                        {
                            reject(
                                pt.fcu,
                                "multi-field struct passed or returned by value across C ABI must be annotated with `^attrs.abi(.c)`",
                            )
                        } else {
                            for raw_fty in field_tys {
                                let fty = if args.is_empty() {
                                    raw_fty
                                } else {
                                    semantic_pool::subst_term(
                                        &pt.fcu.pool,
                                        pt.tid,
                                        raw_fty,
                                        0,
                                        &args,
                                    )
                                };
                                check_foreign_abi_type(
                                    exec,
                                    pt,
                                    unit,
                                    file,
                                    span,
                                    fty,
                                    false,
                                    depth + 1,
                                )?;
                            }
                            Ok(())
                        }
                    }
                    DeclKind::Enum | DeclKind::SyntheticEnum => reject(
                        pt.fcu,
                        "Flurry `enum` representation is not guaranteed C ABI compatible",
                    ),
                    _ => reject(pt.fcu, "nominal type is not C ABI compatible"),
                }
            }
        };
    }

    let comp_info: Option<(bool, TermId)> = match pt.fcu.pool.view(ty) {
        TermData::Computation { effects, result } => Some((!effects.is_empty(), result)),
        _ => None,
    };
    if let Some((has_effects, result)) = comp_info {
        if has_effects {
            return Err(sig_error(
                pt.fcu,
                unit,
                file,
                span,
                "C ABI requires an empty effect row; install handlers inside a Flurry wrapper",
            ));
        }
        return check_foreign_abi_type(exec, pt, unit, file, span, result, is_return, depth + 1);
    }

    match pt.fcu.pool.view(ty) {
        TermData::Primitive(p) => match p {
            Primitive::Void | Primitive::Unit | Primitive::Never => {
                if is_return {
                    Ok(())
                } else {
                    reject(
                        pt.fcu,
                        "`void` / `NoReturn` is only valid in C ABI return position",
                    )
                }
            }
            Primitive::Bool
            | Primitive::I8
            | Primitive::I16
            | Primitive::I32
            | Primitive::I64
            | Primitive::I128
            | Primitive::Isize
            | Primitive::U8
            | Primitive::U16
            | Primitive::U32
            | Primitive::U64
            | Primitive::U128
            | Primitive::Usize
            | Primitive::F32
            | Primitive::F64 => Ok(()),
            Primitive::SizedInt {
                width: 8 | 16 | 32 | 64 | 128,
                ..
            } => Ok(()),
            Primitive::SizedInt { width, .. } => reject(
                pt.fcu,
                &format!("non-C integer bitwidth ({width} bits) has no C ABI"),
            ),
            Primitive::BitVec(_) => reject(
                pt.fcu,
                "Flurry `BitVec` has no guaranteed C ABI representation",
            ),
            Primitive::Str => reject(
                pt.fcu,
                "Flurry `str` is a fat slice and not a C ABI type; use `*u8` / `c.ConstPtr<u8>`",
            ),
            _ => reject(pt.fcu, "primitive type is not C ABI compatible"),
        },
        TermData::Pointer(_) if pt.fcu.pool.borrowed_dyn_target(ty).is_some() => {
            reject(pt.fcu, "a borrowed dynamic interface has no C pointer ABI")
        }
        TermData::Pointer(_) => Ok(()),
        TermData::AbiFunction { .. } => Ok(()),
        TermData::PureFunction(_) | TermData::UnsafeFunction(_) => {
            if is_foreign_abi_fn_type(&pt.fcu.pool, ty) {
                Ok(())
            } else {
                reject(
                    pt.fcu,
                    "C ABI requires an explicit `^attrs.abi(...) fn(...)` function pointer type",
                )
            }
        }
        TermData::Function { .. }
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. } => reject(
            pt.fcu,
            "C ABI requires an explicit `^attrs.abi(...) fn(...)` function pointer type",
        ),
        TermData::Closure { .. } | TermData::ContextualClosure { .. } => {
            reject(pt.fcu, "Flurry closure types have no C ABI representation")
        }
        TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. } => reject(
            pt.fcu,
            "Flurry error-result type `!E T` has no C ABI representation",
        ),
        TermData::Tuple(_) | TermData::Record(_) | TermData::NormalForm { .. } => reject(
            pt.fcu,
            "Flurry tuple/record/normal-form aggregate is not C ABI compatible",
        ),
        TermData::TraitObject { .. } => reject(
            pt.fcu,
            "Flurry `dyn` trait object has no C ABI representation",
        ),
        TermData::Hole { .. } | TermData::Lift(_) => reject(
            pt.fcu,
            "runtime-dependent type cannot cross a C ABI boundary",
        ),
        TermData::DomainMarker(_) => reject(
            pt.fcu,
            "`Any` is only allowed in a trailing C variadic `...args: Any` parameter",
        ),
        TermData::Bound { .. } | TermData::Rigid { .. } => reject(
            pt.fcu,
            "generic type parameter cannot be passed or returned by value across C ABI; pass via pointer",
        ),
        _ => reject(pt.fcu, "type is not C ABI compatible"),
    }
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
