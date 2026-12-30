//! Hole-canonical `OpenInstanceKey` specialization & single-flight instantiation
//! (`01-semantic-pool.md` §5.2, `02-fcu-and-concurrency.md` §2.2.4, `AGENTS.md` §5).
//!
//! Guarantees:
//! - Call sites with distinct local runtime dependencies (`arena_a`, `arena_b`) alpha-canonicalize
//!   both to `Hole(0, Runtime)` and share ONE content-addressed `OpenInstanceId` (>90% hit rate),
//!   while preserving full `TypeRef { core, env }` distinction at each call site!
//! - `DefaultAllocator.default` (`RuntimeGlobal(DEFAULT_ALLOC)`) is preserved VERBATIM (never
//!   abstracted into a `Hole`), enabling `is_default_allocator(allocator) == true` and
//!   `DecideAllocErr(allocator) == []` (zero-`AllocErr` paradigm).

use std::sync::Arc;

use body_ir::{BodyFlags, ContractBoundary, FunctionPhase, SafetyLevel};
use fcu::{
    AnalUnit, BodyIrHandle, DeclFlags, DeclId, ElabError, ElabResult, Fcu, GlobalRuntimeOrigin,
    OpenInstanceId, OptSymId, PerThread, RuntimeEnvId, Sort, TermId, ThreadId, TypeRef,
};
use fcu_tyres::decode_param_decls;
use semantic_pool::{
    CanonicalizedOpenInstance, OpenInstanceCanonicalizer, RuntimeAtom, TermData, TermKey,
    subst_term,
};
use smallvec::SmallVec;

use crate::executor::FcuElabExecutor;
use crate::exprs::elaborate_body_in_unit;
use crate::hir_repr::OwnedItemKind;
use crate::unit_elab::UnitElab;

/// Canonicalize an open-function or runtime-dependent call site into a content-addressed
/// [`OpenInstanceId`] and call-site [`RuntimeEnvId`].
///
/// Distinct call-site allocators (`arena_a` vs `arena_b`) canonicalize to identical
/// `OpenInstanceKey`s (`Hole(0, Runtime)`) and share a single `OpenInstanceId`, whereas
/// `DefaultAllocator.default` stays `RuntimeGlobal` for zero-`AllocErr` specialization.
pub fn canonicalize_and_intern_open_instance(
    pt: &PerThread<'_>,
    owner: DeclId,
    decl_inputs: &[TypeRef],
    ordinary_inputs: &[Option<TypeRef>],
    signature: TypeRef,
    domain_of: impl FnMut(RuntimeAtom) -> TypeRef,
) -> (OpenInstanceId, CanonicalizedOpenInstance) {
    let canon = OpenInstanceCanonicalizer::new(&pt.fcu.pool, pt.tid).canonicalize(
        owner,
        decl_inputs,
        ordinary_inputs,
        signature,
        domain_of,
    );
    let id = pt
        .fcu
        .open_instances
        .get_or_intern_in(&pt.fcu.pool, canon.key);
    (id, canon)
}

/// Demand single-flight elaboration of an open-function specialization and return its `BodyIrHandle`.
pub fn ensure_open_instance_for_call(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    owner: DeclId,
    decl_inputs: &[TypeRef],
    ordinary_inputs: &[Option<TypeRef>],
    signature: TypeRef,
    domain_of: impl FnMut(RuntimeAtom) -> TypeRef,
) -> ElabResult<(OpenInstanceId, CanonicalizedOpenInstance, BodyIrHandle)> {
    let (inst_id, canon) = canonicalize_and_intern_open_instance(
        pt,
        owner,
        decl_inputs,
        ordinary_inputs,
        signature,
        domain_of,
    );
    let handle = pt.ensure_open_instance(inst_id, exec)?;
    Ok((inst_id, canon, handle))
}

/// Returns `true` iff `term` is the canonical global `std.mem.DefaultAllocator.default` singleton
/// (`Id<allocator> == Id<DefaultAllocator.default>`).
pub fn is_default_allocator_term(fcu: &Fcu, term: TermId) -> bool {
    match fcu.pool.view(term) {
        TermData::RuntimeGlobal(gid) => {
            gid == fcu::GlobalRuntimeId(0)
                || fcu.runtime_origins.origin(gid) == Some(GlobalRuntimeOrigin::DefaultAllocator)
                || fcu
                    .pool
                    .global_runtime_info(gid)
                    .is_some_and(|d| d.label == "std.mem.DefaultAllocator.default")
        }
        _ => false,
    }
}

/// Apply Flurry's `DecideAllocErr(allocator)` contract (`AGENTS.md` §5):
/// - If `allocator` is `DefaultAllocator.default`: eliminates `AllocErr` (`![] result` => `result`).
/// - Otherwise (custom allocator / `Hole(_, Runtime)`): preserves `![AllocErr]` alongside any
///   existing domain error row in `result_ty`.
pub fn apply_decide_alloc_err(
    fcu: &Fcu,
    tid: ThreadId,
    allocator_term: TermId,
    alloc_err_ty: TermId,
    result_ty: TermId,
) -> TermId {
    if is_default_allocator_term(fcu, allocator_term) {
        // Default allocator eliminates `AllocErr` (OOM aborts via `runtime_abort()`).
        result_ty
    } else {
        // Custom allocator preserves `AllocErr` (SemanticPool flattens & deduplicates nested rows).
        fcu.pool.intern_term(
            tid,
            &TermKey::ErrorResult {
                errors: &[alloc_err_ty],
                result: result_ty,
            },
        )
    }
}

/// Construct a canonical `TypeRef` referencing a local runtime object (`arena`) as `Hole(0)`
/// in `core` and `[RuntimeAtom::local(owner_unit, local_idx)]` in `env`.
///
/// Two containers with different local allocators (`arena_a` vs `arena_b`) share the exact
/// same `core: TermId` while having distinct `env: RuntimeEnvId` (`ty_a != ty_b`)!
pub fn make_runtime_dependent_type_ref(
    fcu: &Fcu,
    tid: ThreadId,
    nominal_decl: DeclId,
    type_args_before_alloc: &[TermId],
    allocator_atom: RuntimeAtom,
) -> TypeRef {
    let pool = &fcu.pool;
    match allocator_atom.as_entry() {
        semantic_pool::RuntimeAtomKind::Global(gid) => {
            // Global singletons (e.g. `DefaultAllocator.default`) embed directly into `core`
            // with `env = RuntimeEnvId::EMPTY` (zero overhead!).
            let gterm = pool.intern_term(tid, &TermKey::RuntimeGlobal(gid));
            let mut args: SmallVec<[TermId; 8]> = SmallVec::from_slice(type_args_before_alloc);
            args.push(gterm);
            let core = pool.intern_term(
                tid,
                &TermKey::Nominal {
                    decl: nominal_decl,
                    args: &args,
                },
            );
            TypeRef::from_closed(core)
        }
        _ => {
            let hole = pool.intern_term(
                tid,
                &TermKey::Hole {
                    index: 0,
                    sort: Sort::Runtime,
                },
            );
            let mut args: SmallVec<[TermId; 8]> = SmallVec::from_slice(type_args_before_alloc);
            args.push(hole);
            let core = pool.intern_term(
                tid,
                &TermKey::Nominal {
                    decl: nominal_decl,
                    args: &args,
                },
            );
            let env = pool.intern_env(tid, &[allocator_atom]);
            TypeRef::new(core, env)
        }
    }
}

/// Elaborate `AnalUnit::OpenInstance(inst_id)` once under single-flight semantics, producing
/// a canonical specialized [`body_ir::BodyIr`] stored in `Fcu::body_store`.
pub fn elaborate_open_instance(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    inst_id: OpenInstanceId,
) -> ElabResult<u32> {
    if let Some(existing) = exec.open_instance_body(inst_id) {
        return Ok(existing.0);
    }

    let unit = AnalUnit::open_instance(inst_id);
    let Some(key) = pt.fcu.open_instances.key(inst_id).copied() else {
        return Err(ElabError::MissingData(unit));
    };

    let owner = key.owner;
    let Some((file, item)) = exec.load_decl_hir(pt.fcu, owner) else {
        return Err(ElabError::MissingData(unit));
    };

    let meta = pt.fcu.decls.meta(owner).copied();
    let pkg = meta.map_or(file.pkg, |m| m.pkg);
    let file_id = meta.map_or(file.file_id, |m| m.file);
    let module = meta.map_or(file.module, |m| m.module);
    let boundary = meta.map_or(ContractBoundary::Private, |m| match m.boundary {
        fcu::ContractBoundary::Private => ContractBoundary::Private,
        fcu::ContractBoundary::Public => ContractBoundary::Public,
        fcu::ContractBoundary::CaseDef => ContractBoundary::CaseDef,
        fcu::ContractBoundary::TraitMethod => ContractBoundary::TraitMethod,
    });

    let mut _open_tmpl_file_holder: Option<std::sync::Arc<crate::hir_repr::OwnedFileHir>> = None;
    let (fn_sig, body_id): (&crate::hir_repr::OwnedFnSig, crate::hir_repr::OwnedBodyId) =
        match &item.kind {
            OwnedItemKind::Fn(sig, b) | OwnedItemKind::Case(sig, b) => (sig, *b),
            OwnedItemKind::FunctionTemplateInstance { template, body, .. } => {
                let head_expr = match &file.expr(*template).kind {
                    crate::hir_repr::OwnedExprKind::NFApplication(h, _) => *h,
                    _ => *template,
                };
                let Some(tmpl_decl) = crate::sigs::resolve_expr_to_decl(pt, &file, head_expr)
                else {
                    return Err(ElabError::MissingData(unit));
                };
                let Some((tf, _)) = exec.load_decl_hir(pt.fcu, tmpl_decl) else {
                    return Err(ElabError::MissingData(unit));
                };
                _open_tmpl_file_holder = Some(tf);
                let tf_ref = _open_tmpl_file_holder.as_ref().unwrap();
                let tidx = tf_ref.decl_to_item.get(&tmpl_decl).copied().unwrap_or(0) as usize;
                let s = match &tf_ref.items[tidx].kind {
                    OwnedItemKind::Fn(s, _) | OwnedItemKind::FnDeclaration(s) => s,
                    _ => return Err(ElabError::MissingData(unit)),
                };
                (s, *body)
            }
            OwnedItemKind::FnDeclaration(_) => return Ok(BodyIrHandle::NONE.0),
            _ => return Err(ElabError::MissingData(unit)),
        };

    let phase = if fn_sig.modifiers.is_normal_form_head {
        FunctionPhase::NormalForm
    } else if fn_sig.modifiers.is_comptime {
        FunctionPhase::Comptime
    } else {
        FunctionPhase::Runtime
    };
    let safety = if fn_sig.modifiers.is_unsafe {
        SafetyLevel::Unsafe
    } else if fn_sig.modifiers.is_spec {
        SafetyLevel::Spec
    } else if fn_sig.modifiers.is_verified {
        SafetyLevel::Verified
    } else {
        SafetyLevel::Safe
    };

    let sig_data = *pt.ensure_decl_sig(owner, exec)?;
    let type_param_decls = decode_param_decls(&pt.fcu.pool, sig_data.type_params);

    let decl_inputs = pt.fcu.pool.term_slice(key.decl_inputs);
    let ordinary_input_words = pt.fcu.pool.extra_slice(key.ordinary_inputs);
    let ordinary_inputs: SmallVec<[Option<TermId>; 8]> = pt
        .fcu
        .pool
        .extra_slice(key.ordinary_inputs)
        .iter()
        .map(|&raw| fcu::OptTermId(raw).get())
        .collect();
    let hole_domains = pt.fcu.pool.term_slice(key.hole_domains);

    let inf_bump = semantic_pool::BumpArena::new();
    let mut elab = UnitElab::new(
        pt,
        &inf_bump,
        unit,
        owner,
        pkg,
        file_id,
        module,
        phase,
        safety,
        boundary,
        UnitElab::to_range(item.span),
    );

    if fn_sig.modifiers.is_pure {
        elab.body.header.flags |= BodyFlags::PURE;
    }
    if fn_sig.modifiers.is_inline {
        elab.body.header.flags |= BodyFlags::INLINE | BodyFlags::TRANSPARENT_BODY;
    }
    if meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_TRANSPARENT)) {
        elab.body.header.flags |= BodyFlags::TRANSPARENT_BODY;
    }

    // Collect enclosing declaration parameters first (matching
    // `elaborate_decl_sig` order: `[parent_clauses..., fn_clauses...]`), then bind from `decl_inputs`.
    let parent_decl_opt = meta.and_then(|m| m.parent.get());
    let parent_item = parent_decl_opt
        .and_then(|p| file.decl_to_item.get(&p))
        .map(|&pidx| &file.items[pidx as usize]);
    let parent_clauses = parent_item
        .map(|pi| pi.member_clause_params())
        .unwrap_or_default();

    let parent_is_deriver = parent_item
        .is_some_and(|pi| matches!(pi.kind, OwnedItemKind::Deriver { .. }))
        || parent_decl_opt
            .and_then(|p| elab.pt.fcu.decls.meta(p))
            .is_some_and(|pm| pm.kind == fcu::DeclKind::CodeGenerator);
    let parent_is_trait = parent_item.is_some_and(|pi| matches!(pi.kind, OwnedItemKind::Trait(_)))
        || parent_decl_opt
            .and_then(|p| elab.pt.fcu.decls.meta(p))
            .is_some_and(|pm| pm.kind == fcu::DeclKind::Trait);
    let (parent_open, parent_fixed) = if let Some(pdecl) = parent_decl_opt {
        crate::sigs::collect_effective_clauses_for_decl(
            elab.pt.fcu,
            pdecl,
            parent_clauses,
            &type_param_decls,
            usize::from(parent_is_deriver),
        )
    } else {
        (Vec::new(), Vec::new())
    };
    let (fn_open, fn_fixed) = crate::sigs::collect_effective_clauses_for_decl(
        elab.pt.fcu,
        owner,
        &fn_sig.clause_params,
        &type_param_decls,
        usize::from(parent_is_deriver) + parent_open.len(),
    );
    let trait_has_prepended_self =
        parent_is_trait && decl_inputs.len() > parent_open.len() + fn_open.len();
    let has_prepended_self = parent_is_deriver || trait_has_prepended_self;
    let self_offset = usize::from(has_prepended_self);
    let mut open_cap_inputs: SmallVec<[TermId; 8]> = SmallVec::new();
    if has_prepended_self {
        let self_term = decl_inputs.first().copied().unwrap_or(TermId::ANY_TYPE);
        let self_sym = elab.intern_sym("Self");
        elab.clause_scope
            .push((self_sym, None, self_term, TermId::TYPE));
        open_cap_inputs.push(self_term);
    }

    for (raw_idx, oc) in parent_open.iter().chain(fn_open.iter()).enumerate() {
        let idx = self_offset + raw_idx;
        let pd = type_param_decls
            .get(idx)
            .copied()
            .unwrap_or(fcu_tyres::ParamDecl::ty());
        let bound_term = decl_inputs.get(idx).copied().unwrap_or(TermId::ANY_TYPE);
        let sym = elab.intern_sym(&oc.name);
        let inst_dom = if decl_inputs.is_empty() {
            pd.domain
        } else {
            subst_term(elab.pool(), elab.tid(), pd.domain, 0, &decl_inputs)
        };
        elab.clause_scope
            .push((sym, oc.def_id, bound_term, inst_dom));
        open_cap_inputs.push(bound_term);
    }
    for fc in parent_fixed.iter().chain(fn_fixed.iter()) {
        let inst_term = if decl_inputs.is_empty() {
            fc.term
        } else {
            subst_term(elab.pool(), elab.tid(), fc.term, 0, &decl_inputs)
        };
        let inst_dom = if decl_inputs.is_empty() {
            fc.domain
        } else {
            subst_term(elab.pool(), elab.tid(), fc.domain, 0, &decl_inputs)
        };
        let sym = elab.intern_sym(&fc.name);
        elab.clause_scope
            .push((sym, fc.def_id, inst_term, inst_dom));
    }

    // Canonical open-instance runtime environment matching the `ENV_PARAM` slots allocated
    // immediately after the explicit parameters (`[param_count..param_count + hole_domains.len())`).
    // Use unit-local `RuntimeAtom::local(owner, slot)` (matching `executor.rs`) rather than
    // `RuntimeAtom::bound(0, hole_idx)` so nested callee `InferTerm::Instantiate` substitutions
    // never capture the caller's own env atoms as callee de Bruijn `Bound` clause arguments.
    let open_body_params: SmallVec<[(&str, u32); 8]> =
        if let OwnedItemKind::FunctionTemplateInstance { parameters, .. } = &item.kind {
            parameters
                .iter()
                .map(|(n, lid)| (n.as_str(), *lid))
                .collect()
        } else if body_id.is_none() {
            SmallVec::new()
        } else {
            file.body(body_id)
                .params
                .iter()
                .map(|bp| (bp.name.as_str(), bp.local_id))
                .collect()
        };
    let explicit_param_count = open_body_params.len();
    let open_env_atoms: SmallVec<[RuntimeAtom; 4]> = (0..hole_domains.len())
        .map(|hole_idx| RuntimeAtom::local(owner.0, (explicit_param_count + hole_idx) as u32))
        .collect();
    let open_env = if open_env_atoms.is_empty() {
        fcu::RuntimeEnvId::EMPTY
    } else {
        elab.intern_runtime_env(&open_env_atoms)
    };

    // Extract canonical signature parameter/return types from `key.signature` (already Hole-canonical!).
    // Inside the opened `Function` binder, clause parameters sit at de Bruijn `depth = 1`.
    let (sig_params, sig_ret) = extract_fn_sig_parts(elab.pool(), key.signature);
    let mut inst_ret = if decl_inputs.is_empty() {
        sig_ret
    } else {
        subst_term(elab.pool(), elab.tid(), sig_ret, 1, &decl_inputs)
    };
    // Allocate explicit function parameters first (matching BodyIr convention `[0..param_count)`).
    let mut dep_param_rigids: SmallVec<[TermId; 8]> = SmallVec::new();
    let mut has_dep_rigid = false;
    if !body_id.is_none() {
        dep_param_rigids.reserve(open_body_params.len());
        for (i, &(bp_name, bp_local_id)) in open_body_params.iter().enumerate() {
            let pty = sig_params.get(i).copied().unwrap_or(TermId::ANY_TYPE);
            let mut pty_subst = if decl_inputs.is_empty() {
                pty
            } else {
                subst_term(elab.pool(), elab.tid(), pty, 1, &decl_inputs)
            };
            if pty_subst == TermId::ANY_TYPE
                && let Some(&raw_ord) = ordinary_input_words.get(i)
                && raw_ord != fcu::OptTermId::NONE.0
            {
                pty_subst = TermId(raw_ord);
            }
            if has_dep_rigid {
                pty_subst = subst_term(elab.pool(), elab.tid(), pty_subst, 0, &dep_param_rigids);
            }
            let pty_subst = crate::sigs::normalize_deferred_error_result(exec, elab.pt, pty_subst);
            let name_sym = elab.intern_sym(bp_name);
            let is_ct_param = fn_sig.params.get(i).is_some_and(|fp| fp.ty.is_comptime());
            let param_env = if crate::exprs::term_contains_hole(elab.pool(), pty_subst, 0) {
                open_env
            } else {
                fcu::RuntimeEnvId::EMPTY
            };
            let loc = elab.alloc_param(
                TypeRef::new(pty_subst, param_env),
                false,
                bp_local_id,
                OptSymId::some(name_sym),
            );
            if is_ct_param {
                if let Some(slot) = elab.locals.get_mut(loc) {
                    slot.flags |= crate::locals::LocalSlotFlags::COMPTIME;
                }
                if let Some(concrete_val) = ordinary_inputs
                    .get(i)
                    .copied()
                    .flatten()
                    .filter(|&v| v != TermId::ANY_TYPE)
                {
                    elab.locals.extra_mut(loc).comptime_const_val = Some(concrete_val);
                    elab.clause_scope
                        .push((name_sym, None, concrete_val, pty_subst));
                    dep_param_rigids.push(concrete_val);
                    has_dep_rigid = true;
                } else {
                    let dep_rigid = elab.pool().intern_term(
                        elab.tid(),
                        &TermKey::Rigid {
                            decl: DeclId(key.owner.0.wrapping_mul(1024).wrapping_add(512 + loc.0)),
                            sort: if pty_subst == TermId::TYPE {
                                semantic_pool::Sort::Type
                            } else {
                                semantic_pool::Sort::ComptimeValue
                            },
                        },
                    );
                    elab.locals.extra_mut(loc).dep_rigid = Some(dep_rigid);
                    elab.clause_scope
                        .push((name_sym, None, dep_rigid, pty_subst));
                    dep_param_rigids.push(dep_rigid);
                    has_dep_rigid = true;
                }
            } else {
                let keep_bound = elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::Bound {
                        depth: 0,
                        index: i as u32,
                        sort: semantic_pool::Sort::Runtime,
                    },
                );
                dep_param_rigids.push(keep_bound);
            }
        }
        if has_dep_rigid {
            inst_ret = subst_term(elab.pool(), elab.tid(), inst_ret, 0, &dep_param_rigids);
        }
    }

    // Both binders can introduce canonical holes. Attach the instance
    // environment only after opening the ordinary parameter binder too.
    inst_ret = crate::sigs::normalize_deferred_error_result(exec, elab.pt, inst_ret);
    let ret_env = if crate::exprs::term_contains_hole(elab.pool(), inst_ret, 0) {
        open_env
    } else {
        fcu::RuntimeEnvId::EMPTY
    };
    let contract_ret_ty = TypeRef::new(inst_ret, ret_env);
    elab.expected_return_ty = Some(contract_ret_ty);

    // Seed `elab.ptc` with signature-level `requires T == U` / `T != U` type equalities
    // and `elab.capabilities` with `requires T :- Trait` / `requires A :- Trait` bounds
    // (covering both `where` clause params and regular `comptime` params via `clause_scope`).
    if !sig_data.capabilities.is_empty() {
        let mut cap_inputs: SmallVec<[TermId; 8]> = open_cap_inputs;
        if has_dep_rigid {
            cap_inputs.extend_from_slice(&dep_param_rigids);
        }
        let caps = fcu_tyres::decode_clauses(elab.pool(), sig_data.capabilities);
        for cap in caps {
            match cap {
                fcu_tyres::ClauseItem::TypeEq {
                    left: lhs,
                    right: rhs,
                } => {
                    let l = if cap_inputs.is_empty() {
                        lhs
                    } else {
                        subst_term(elab.pool(), elab.tid(), lhs, 0, &cap_inputs)
                    };
                    let r = if cap_inputs.is_empty() {
                        rhs
                    } else {
                        subst_term(elab.pool(), elab.tid(), rhs, 0, &cap_inputs)
                    };
                    elab.ptc.assume(fcu_ptc::Formula::type_eq(
                        TypeRef::from_closed(l),
                        TypeRef::from_closed(r),
                    ));
                }
                fcu_tyres::ClauseItem::TypeNeq {
                    left: lhs,
                    right: rhs,
                } => {
                    let l = if cap_inputs.is_empty() {
                        lhs
                    } else {
                        subst_term(elab.pool(), elab.tid(), lhs, 0, &cap_inputs)
                    };
                    let r = if cap_inputs.is_empty() {
                        rhs
                    } else {
                        subst_term(elab.pool(), elab.tid(), rhs, 0, &cap_inputs)
                    };
                    elab.ptc.assume(fcu_ptc::Formula::type_neq(
                        TypeRef::from_closed(l),
                        TypeRef::from_closed(r),
                    ));
                }
                fcu_tyres::ClauseItem::TraitBound {
                    subject,
                    trait_id,
                    trait_args,
                } => {
                    let s = if cap_inputs.is_empty() {
                        subject
                    } else {
                        subst_term(elab.pool(), elab.tid(), subject, 0, &cap_inputs)
                    };
                    let targs: SmallVec<[TermId; 4]> = trait_args
                        .into_iter()
                        .map(|a| {
                            if cap_inputs.is_empty() {
                                a
                            } else {
                                subst_term(elab.pool(), elab.tid(), a, 0, &cap_inputs)
                            }
                        })
                        .collect();
                    let qphase =
                        if matches!(phase, FunctionPhase::Comptime | FunctionPhase::NormalForm) {
                            fcu_tyres::QueryPhase::Comptime
                        } else {
                            fcu_tyres::QueryPhase::Runtime
                        };
                    // A bound imported by `where use` has no predicate in the
                    // host HIR. Seed it from the instantiated signature, like
                    // an ordinary body. PTC atoms cannot carry a use-site
                    // environment, so keep holed bounds in the lexical solver.
                    let has_holes = crate::exprs::term_contains_hole(elab.pool(), s, 0)
                        || targs
                            .iter()
                            .any(|&a| crate::exprs::term_contains_hole(elab.pool(), a, 0));
                    let subject = if has_holes {
                        TypeRef::new(s, open_env)
                    } else {
                        let args = elab.pool().alloc_term_slice(elab.tid(), &targs);
                        elab.ptc.assume_trait(s, trait_id, args);
                        TypeRef::from_closed(s)
                    };
                    elab.capabilities
                        .push(fcu_tyres::TraitGoal::new(subject, trait_id, targs, qphase));
                }
                _ => {}
            }
        }
    }

    // Seed `elab.ptc` from HIR `requires` predicates on both the enclosing impl/trait/deriver
    // and the function itself (e.g. `requires Type.predicates.is_tuple(Tup)` -> `HasKind(Tup, Tuple)`).
    let parent_constraints: &[crate::hir_repr::OwnedClauseConstraint] = parent_item
        .map(|pi| match &pi.kind {
            OwnedItemKind::Impl(imp) => imp.clause_constraints.as_slice(),
            OwnedItemKind::Trait(tr) => tr.clause_constraints.as_slice(),
            OwnedItemKind::Deriver {
                clause_constraints, ..
            } => clause_constraints.as_slice(),
            _ => &[],
        })
        .unwrap_or(&[]);
    for cc in parent_constraints
        .iter()
        .chain(fn_sig.clause_constraints.iter())
    {
        if let crate::hir_repr::OwnedClauseConstraintKind::Requires(req_expr) = cc.kind {
            crate::exprs::apply_occurrence_refinement(exec, &mut elab, &file, req_expr, true);
        }
    }

    // Allocate canonical runtime env parameters `[param_count..param_count + hole_domains.len())`
    // for each abstracted `Hole(i, Runtime)`, using the same `open_env_atoms` registered above.
    for (hole_idx, &dom_ty) in hole_domains.iter().enumerate() {
        let stripped_ty = match elab.pool().view(dom_ty) {
            TermData::Lift(inner) => inner,
            _ => dom_ty,
        };
        let name_sym = elab.intern_sym(&format!("env_hole_{hole_idx}"));
        let atom = open_env_atoms[hole_idx];
        let env_loc = elab.alloc_env_param(
            owner,
            hole_idx as u32,
            if crate::exprs::term_contains_hole(elab.pool(), stripped_ty, 0) {
                TypeRef::new(stripped_ty, open_env)
            } else {
                TypeRef::from_closed(stripped_ty)
            },
            crate::locals::NO_HIR_LOCAL,
            OptSymId::some(name_sym),
            atom,
        );
        debug_assert_eq!(env_loc.0, (explicit_param_count + hole_idx) as u32);
    }

    // Bind enclosing parameterized `derive fn` configuration parameters (e.g. `.max_depth`,
    // `.deny_unknown_fields`, `.wrap_key`) as read-only comptime locals!
    if let Some(pi) = parent_item {
        if let OwnedItemKind::Deriver { params, .. } = &pi.kind {
            let mut scope = crate::sigs::TypeEvalScope::new();
            for &(csym, cdid, term, dom) in &elab.clause_scope {
                let cname = elab.pool().sym_str(csym).to_string();
                let sort = elab.pool().sort(term);
                scope.params.push((cname, cdid, term, dom, sort));
            }
            for dp in params {
                let dty_expr = match &dp.ty.kind {
                    crate::hir_repr::OwnedTyParamKind::Positional(e)
                    | crate::hir_repr::OwnedTyParamKind::PositionalDependencyCatched(_, e)
                    | crate::hir_repr::OwnedTyParamKind::Optional(_, e, _)
                    | crate::hir_repr::OwnedTyParamKind::Variadic(_, e) => Some(*e),
                    _ => None,
                };
                let dty = dty_expr
                    .and_then(|e| crate::sigs::eval_type_expr(exec, elab.pt, &file, e, &scope).ok())
                    .unwrap_or(TermId::ANY_TYPE);
                let name_sym = elab.intern_sym(&dp.name);
                let hir_id = if elab.locals.lookup_hir(dp.local_id).is_none() {
                    dp.local_id
                } else {
                    crate::locals::NO_HIR_LOCAL
                };
                let _ = elab.alloc_local(
                    TypeRef::from_closed(dty),
                    crate::locals::LocalSlotFlags::IMMUTABLE
                        | crate::locals::LocalSlotFlags::COMPTIME
                        | crate::locals::LocalSlotFlags::ENV_PARAM,
                    hir_id,
                    OptSymId::some(name_sym),
                );
            }
        }
    }

    // Elaborate return `&r T` reachability targets and `requires` / `ensures` / `decreases` /
    // `outcomes` contracts so `verify_instance_claimed` sees the full declared contract surface.
    exec.elaborate_fn_contracts(&mut elab, &file, fn_sig, contract_ret_ty, body_id, true)?;

    // Elaborate the body directly into flat SoA `BodyIr`!
    elab.modal
        .insert(crate::undo::UnitModalFlags::ALLOW_OPEN_DEFER);
    let root_expr = if !body_id.is_none() {
        elaborate_body_in_unit(exec, &mut elab, &file, body_id)?
    } else {
        elab.emit_void_unit(item.span)
    };

    if let Some(diag) = elab.had_body_error {
        return Err(ElabError::Failed(diag));
    }
    let _ = elab.drive_comptime_continuations(exec);
    elab.validate_and_emit_freeze_boundary()?;
    elab.flush_warnings();
    let _synth_commit = elab.staged_synth.commit_to_fcu(elab.pt.fcu, elab.pt.tid);
    let body_ir = Arc::new(elab.body.finish(root_expr));
    let handle = elab.pt.fcu.body_store.insert(body_ir);
    exec.record_open_instance_body(inst_id, handle);

    Ok(handle.0)
}

fn extract_fn_sig_parts(
    pool: &semantic_pool::SemanticPool,
    sig: TermId,
) -> (SmallVec<[TermId; 8]>, TermId) {
    let mut cur = sig;
    loop {
        match pool.view(cur) {
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::NormalFormFunction { inner, .. } => cur = inner,
            TermData::Function { params, result } => {
                let ps = params.iter().map(|p| p.ty).collect();
                return (ps, result);
            }
            _ => return (SmallVec::new(), cur),
        }
    }
}

/// Helper: check whether a `TypeRef` contains any non-empty runtime environment.
#[inline]
pub const fn has_local_runtime_env(tr: TypeRef) -> bool {
    tr.env.0 != RuntimeEnvId::EMPTY.0
}
