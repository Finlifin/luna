//! Recover the physical carriers of runtime holes from their declaring domains.
//! A local atom alone identifies storage, not whether to pass its address or value.

use semantic_pool::{ExtraSlice, TermData, ThreadId};

use crate::{DeclId, Fcu, Sort, TermId};

pub fn quote_carrier(fcu: &Fcu, domain: TermId) -> TermId {
    let raw = match fcu.pool.view(domain) {
        TermData::Lift(inner) => inner,
        _ => domain,
    };
    if raw == TermId::ANY_TYPE
        || matches!(
            fcu.pool.view(raw),
            TermData::FieldType { .. } | TermData::AssociatedType { .. }
        )
    {
        TermId::TY_PTR_U8
    } else {
        raw
    }
}

fn collect_decl_param_holes(
    fcu: &Fcu,
    tid: ThreadId,
    type_params: ExtraSlice,
    args: &[TermId],
    out: &mut Vec<(u32, TermId)>,
) {
    let pool = &fcu.pool;
    // Param declarations are encoded as 4-word tuples: [sort, domain, default, name].
    for (param, &arg) in pool
        .extra_slice(type_params)
        .chunks_exact(4)
        .zip(args.iter())
    {
        if param[0] == Sort::Runtime as u32
            && let TermData::Hole {
                index,
                sort: Sort::Runtime,
            } = pool.view(arg)
        {
            let h = u32::from(index);
            let domain = semantic_pool::subst_term(pool, tid, TermId(param[1]), 0, args);
            let carrier = quote_carrier(fcu, domain);
            if let Some((_, existing)) = out.iter_mut().find(|(existing_h, _)| *existing_h == h) {
                if *existing == TermId::TY_PTR_U8 && carrier != TermId::TY_PTR_U8 {
                    *existing = carrier;
                }
            } else {
                out.push((h, carrier));
            }
        }
    }
}

#[inline]
fn trait_type_params(fcu: &Fcu, interface: DeclId) -> Option<ExtraSlice> {
    fcu.decls
        .traits
        .get(interface.0)
        .map(|t| t.type_params)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            fcu.decls
                .sigs
                .get(interface.0)
                .map(|s| s.type_params)
                .filter(|s| !s.is_empty())
        })
}

/// Collect one carrier per referenced hole, in the same order for a specialized
/// body, its callers and drop glue. Global arguments need no physical slot.
pub fn collect_carried_runtime_holes(
    fcu: &Fcu,
    tid: ThreadId,
    term: TermId,
    out: &mut Vec<(u32, TermId)>,
) {
    let pool = &fcu.pool;
    let mut pending: smallvec::SmallVec<[TermId; 16]> = smallvec::smallvec![term];
    let mut seen = rustc_hash::FxHashSet::default();
    let mut bare_holes: smallvec::SmallVec<[u32; 4]> = smallvec::SmallVec::new();

    while let Some(term) = pending.pop() {
        if term.is_preinterned() || !seen.insert(term) {
            continue;
        }
        match pool.view(term) {
            TermData::Nominal { decl, args } => {
                if let Some(tp) = fcu
                    .decls
                    .sigs
                    .get(decl.0)
                    .map(|s| s.type_params)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        fcu.decls
                            .nominals
                            .get(decl.0)
                            .map(|n| n.type_params)
                            .filter(|s| !s.is_empty())
                    })
                {
                    collect_decl_param_holes(fcu, tid, tp, &args, out);
                }
                pending.extend(args.into_iter().rev());
            }
            TermData::NormalForm {
                head: decl,
                sort: _,
                args,
            } => {
                if let Some(sig) = fcu.decls.sigs.get(decl.0) {
                    collect_decl_param_holes(fcu, tid, sig.type_params, &args, out);
                }
                pending.extend(args.into_iter().rev());
            }
            TermData::TraitObject { interface, args } => {
                if let Some(tp) = trait_type_params(fcu, interface) {
                    collect_decl_param_holes(fcu, tid, tp, &args, out);
                }
                pending.extend(args.into_iter().rev());
            }
            TermData::RefinedTrait {
                base,
                interface,
                args,
            } => {
                if let Some(tp) = trait_type_params(fcu, interface) {
                    collect_decl_param_holes(fcu, tid, tp, &args, out);
                }
                pending.extend(args.into_iter().rev());
                pending.push(base);
            }
            TermData::RefinedCallback { base, .. } => {
                pending.push(base);
            }
            TermData::Function { params, result } => {
                pending.push(result);
                for p in params.into_iter().rev() {
                    pending.push(p.ty);
                }
            }
            TermData::Closure {
                environment,
                signature,
            } => {
                pending.push(signature);
                pending.extend(environment.into_iter().rev());
            }
            TermData::ContextualClosure { context, signature } => {
                pending.push(signature);
                pending.push(context);
            }
            TermData::ClosureContextValue(elems)
            | TermData::Tuple(elems)
            | TermData::ValTuple(elems) => {
                pending.extend(elems.into_iter().rev());
            }
            TermData::Record(fields) | TermData::ValRecord(fields) => {
                for (_, fty) in fields.into_iter().rev() {
                    pending.push(fty);
                }
            }
            TermData::ValNominal {
                ty,
                variant: _,
                fields,
            } => {
                pending.extend(fields.into_iter().rev());
                pending.push(ty);
            }
            TermData::ValListConcat { ty, parts } => {
                pending.extend(parts.into_iter().rev());
                pending.push(ty);
            }
            TermData::ValOptional { ty, value } => {
                if let Some(v) = value {
                    pending.push(v);
                }
                pending.push(ty);
            }
            TermData::ValError { ty, label, value } => {
                pending.push(value);
                if let Some(l) = label {
                    pending.push(l);
                }
                pending.push(ty);
            }
            TermData::ValFunction { decl, args } => {
                if let Some(sig) = fcu.decls.sigs.get(decl.0) {
                    collect_decl_param_holes(fcu, tid, sig.type_params, &args, out);
                }
                pending.extend(args.into_iter().rev());
            }
            TermData::ValMethod {
                interface,
                member: _,
                subject,
                interface_args,
                method_args,
            } => {
                if let Some(tp) = trait_type_params(fcu, interface) {
                    collect_decl_param_holes(fcu, tid, tp, &interface_args, out);
                }
                pending.extend(method_args.into_iter().rev());
                pending.extend(interface_args.into_iter().rev());
                pending.push(subject);
            }
            TermData::ValClosureSnapshot { factory, args } => {
                if let Some(sig) = fcu.decls.sigs.get(factory.0) {
                    collect_decl_param_holes(fcu, tid, sig.type_params, &args, out);
                }
                pending.extend(args.into_iter().rev());
            }
            TermData::ValClosure {
                ty,
                body_sexpr: _,
                captures,
            } => {
                pending.extend(captures.into_iter().rev());
                pending.push(ty);
            }
            TermData::Optional(inner)
            | TermData::Pointer(inner)
            | TermData::Lift(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::PureFunction(inner)
            | TermData::AbiFunction {
                abi: _,
                variadic: _,
                inner,
            }
            | TermData::NormalFormFunction {
                inner,
                collector_index: _,
            }
            | TermData::RuntimeField {
                base: inner,
                field_index: _,
            } => pending.push(inner),
            TermData::ErrorResult { errors, result } => {
                pending.push(result);
                pending.extend(errors.into_iter().rev());
            }
            TermData::DeferredErrorResult { errors, result } => {
                pending.push(result);
                pending.push(errors);
            }
            TermData::Computation { effects, result } => {
                pending.push(result);
                for eff in effects.into_iter().rev() {
                    pending.extend(eff.args.into_iter().rev());
                }
            }
            TermData::FieldType { subject, field } => {
                pending.push(field);
                pending.push(subject);
            }
            TermData::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                pending.push(field);
                pending.push(variant);
                pending.push(subject);
            }
            TermData::TupleAppend { tuple, element } => {
                pending.push(element);
                pending.push(tuple);
            }
            TermData::AssociatedType {
                interface,
                member: _,
                subject,
                args,
            }
            | TermData::AssociatedValue {
                interface,
                member: _,
                subject,
                args,
            } => {
                if let Some(tp) = trait_type_params(fcu, interface) {
                    collect_decl_param_holes(fcu, tid, tp, &args, out);
                }
                pending.extend(args.into_iter().rev());
                pending.push(subject);
            }
            TermData::AssociatedTypeCall {
                interface,
                member: _,
                subject,
                args,
                call_args,
            } => {
                if let Some(tp) = trait_type_params(fcu, interface) {
                    collect_decl_param_holes(fcu, tid, tp, &args, out);
                }
                pending.extend(call_args.into_iter().rev());
                pending.extend(args.into_iter().rev());
                pending.push(subject);
            }
            TermData::ComptimeCall {
                decl,
                ty,
                type_args,
                args,
            } => {
                if let Some(sig) = fcu.decls.sigs.get(decl.0) {
                    collect_decl_param_holes(fcu, tid, sig.type_params, &type_args, out);
                }
                pending.extend(args.into_iter().rev());
                pending.extend(type_args.into_iter().rev());
                pending.push(ty);
            }
            TermData::CodeExpr { context, result } => {
                pending.push(result);
                for (_, ty) in context.into_iter().rev() {
                    pending.push(ty);
                }
            }
            TermData::CodePattern { subject, context } => {
                for (_, ty) in context.into_iter().rev() {
                    pending.push(ty);
                }
                pending.push(subject);
            }
            TermData::TypeCore { holes, body } => {
                pending.push(body);
                for h in holes.into_iter().rev() {
                    pending.push(h.ty);
                }
            }
            TermData::Hole { index, sort } => {
                if sort == Sort::Runtime {
                    bare_holes.push(u32::from(index));
                }
            }
            TermData::Primitive(_)
            | TermData::DomainMarker(_)
            | TermData::Bound { .. }
            | TermData::Rigid { .. }
            | TermData::RuntimeGlobal(_)
            | TermData::ValUnit
            | TermData::ValBool(_)
            | TermData::ValChar(_)
            | TermData::ValFloat16(_)
            | TermData::ValBFloat16(_)
            | TermData::ValFloat32(_)
            | TermData::ValFloat64(_)
            | TermData::ValInt(_)
            | TermData::ValDecimal(_)
            | TermData::ValBitVec(_)
            | TermData::ValString(_)
            | TermData::ValSymbol(_)
            | TermData::ValStoreHandle { .. } => {}
        }
    }

    for h in bare_holes {
        if !out.iter().any(|&(existing, _)| existing == h) {
            out.push((h, TermId::TY_PTR_U8));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ContractBoundary, DeclAttrBits, DeclFlags, DeclKind, DeclMeta, DeclSigData, FileId,
        GlobalRuntimeOrigin, ModuleId, OptDeclId, OptSymId, PackageEntry, PackageFlags, PackageId,
        SafetyLevel, StableDefHash128, TraitHeaderData,
    };
    use semantic_pool::{EffectOpRef, ParamSpec, TermKey};

    fn setup_allocator_nominal(fcu: &Fcu, tid: ThreadId) -> (DeclId, DeclId, TermId) {
        let pkg_sym = fcu.pool.intern_sym(tid, "test_pkg");
        let pkg = fcu.packages.push_package(PackageEntry {
            id: PackageId(0),
            name: pkg_sym,
            semantic_id: 1,
            flags: PackageFlags::IS_PRIMARY,
            merkle_key: [0u8; 32],
            root_module: ModuleId(0),
            tests: Box::new([]),
            mounted_flimg: None,
        });
        let root = fcu.modules.add_module(pkg, None, true, pkg_sym);

        let alloc_sym = fcu.pool.intern_sym(tid, "Arena");
        let alloc_decl = fcu.decls.alloc_static_decl(DeclMeta {
            pkg,
            kind: DeclKind::Struct,
            boundary: ContractBoundary::Public,
            file: FileId(0),
            module: root,
            flags: DeclFlags::empty(),
            hir_item: 0,
            name: alloc_sym,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128::ZERO,
        });
        let arena_ty = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: alloc_decl,
                args: &[],
            },
        );
        let ptr_arena = fcu.pool.intern_term(tid, &TermKey::Pointer(arena_ty));
        let lift_ptr_arena = fcu.pool.intern_term(tid, &TermKey::Lift(ptr_arena));

        // `struct Boxed where quote alloc: lift *Arena`
        let boxed_sym = fcu.pool.intern_sym(tid, "Boxed");
        let boxed_decl = fcu.decls.alloc_static_decl(DeclMeta {
            pkg,
            kind: DeclKind::Struct,
            boundary: ContractBoundary::Public,
            file: FileId(0),
            module: root,
            flags: DeclFlags::empty(),
            hir_item: 1,
            name: boxed_sym,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128::ZERO,
        });
        let param_name = fcu.pool.intern_sym(tid, "alloc");
        let tp = fcu.pool.alloc_extra(
            tid,
            &[
                Sort::Runtime as u32,
                lift_ptr_arena.0,
                TermId::ANY_TYPE.0,
                param_name.0,
            ],
        );
        fcu.decls.sigs.publish(
            boxed_decl.0,
            DeclSigData {
                sig: TermId::TYPE,
                type_params: tp,
                normal_params: ExtraSlice::EMPTY,
                param_domains: ExtraSlice::EMPTY,
                capabilities: ExtraSlice::EMPTY,
                requirements: ExtraSlice::EMPTY,
                result_guarantees: ExtraSlice::EMPTY,
                defaults: ExtraSlice::EMPTY,
                lexical_plan_id: 0,
                safety_level: SafetyLevel::Safe,
                attrs: DeclAttrBits::empty(),
            },
        );

        // `trait Reader where quote alloc: lift *Arena`
        let trait_sym = fcu.pool.intern_sym(tid, "Reader");
        let trait_decl = fcu.decls.alloc_static_decl(DeclMeta {
            pkg,
            kind: DeclKind::Trait,
            boundary: ContractBoundary::Public,
            file: FileId(0),
            module: root,
            flags: DeclFlags::empty(),
            hir_item: 2,
            name: trait_sym,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128::ZERO,
        });
        let self_param = fcu.pool.intern_term(
            tid,
            &TermKey::Rigid {
                decl: trait_decl,
                sort: Sort::Type,
            },
        );
        fcu.decls.traits.publish(
            trait_decl.0,
            TraitHeaderData {
                self_param,
                type_params: tp,
                members: ExtraSlice::EMPTY,
                member_phases: ExtraSlice::EMPTY,
                super_capabilities: ExtraSlice::EMPTY,
            },
        );

        (boxed_decl, trait_decl, ptr_arena)
    }

    #[test]
    fn collects_holes_from_function_closure_and_trait_object_types() {
        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;
        let (boxed_decl, trait_decl, ptr_arena) = setup_allocator_nominal(&fcu, tid);

        let h0 = fcu.pool.intern_term(
            tid,
            &TermKey::Hole {
                index: 0,
                sort: Sort::Runtime,
            },
        );
        let h1 = fcu.pool.intern_term(
            tid,
            &TermKey::Hole {
                index: 1,
                sort: Sort::Runtime,
            },
        );
        let h2 = fcu.pool.intern_term(
            tid,
            &TermKey::Hole {
                index: 2,
                sort: Sort::Runtime,
            },
        );
        let boxed_h0 = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: boxed_decl,
                args: &[h0],
            },
        );
        let boxed_h1 = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: boxed_decl,
                args: &[h1],
            },
        );
        let boxed_h2 = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: boxed_decl,
                args: &[h2],
            },
        );

        // 1. Function type: `fn(Boxed<h0>) -> Boxed<h1>` wrapped in `pure fn(...)`
        let fn_ty = fcu.pool.intern_term(
            tid,
            &TermKey::Function {
                params: &[ParamSpec {
                    ty: boxed_h0,
                    sort: Sort::Runtime,
                }],
                result: boxed_h1,
            },
        );
        let pure_fn_ty = fcu.pool.intern_term(tid, &TermKey::PureFunction(fn_ty));
        let mut out = Vec::new();
        collect_carried_runtime_holes(&fcu, tid, pure_fn_ty, &mut out);
        assert_eq!(out, vec![(0, ptr_arena), (1, ptr_arena)]);

        // 2. Closure type: `%{ Boxed<h2> } fn(Boxed<h0>) -> Boxed<h1>`
        let clos_ty = fcu.pool.intern_term(
            tid,
            &TermKey::Closure {
                environment: &[boxed_h2],
                signature: fn_ty,
            },
        );
        out.clear();
        collect_carried_runtime_holes(&fcu, tid, clos_ty, &mut out);
        assert_eq!(out, vec![(2, ptr_arena), (0, ptr_arena), (1, ptr_arena)]);

        // 3. ContextualClosure type: `%{ Boxed<h2> } dyn Reader<h0>`
        let ctx_val = fcu
            .pool
            .intern_term(tid, &TermKey::ClosureContextValue(&[boxed_h2]));
        let dyn_reader = fcu.pool.intern_term(
            tid,
            &TermKey::TraitObject {
                interface: trait_decl,
                args: &[h0],
            },
        );
        let ctx_clos = fcu.pool.intern_term(
            tid,
            &TermKey::ContextualClosure {
                context: ctx_val,
                signature: dyn_reader,
            },
        );
        out.clear();
        collect_carried_runtime_holes(&fcu, tid, ctx_clos, &mut out);
        assert_eq!(out, vec![(2, ptr_arena), (0, ptr_arena)]);
    }

    #[test]
    fn collects_holes_from_associated_comptime_computation_and_code_types() {
        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;
        let (boxed_decl, trait_decl, ptr_arena) = setup_allocator_nominal(&fcu, tid);

        let h0 = fcu.pool.intern_term(
            tid,
            &TermKey::Hole {
                index: 0,
                sort: Sort::Runtime,
            },
        );
        let h1 = fcu.pool.intern_term(
            tid,
            &TermKey::Hole {
                index: 1,
                sort: Sort::Runtime,
            },
        );
        let h_type = fcu.pool.intern_term(
            tid,
            &TermKey::Hole {
                index: 9,
                sort: Sort::Type,
            },
        );
        let gid = fcu
            .runtime_origins
            .get_or_intern(GlobalRuntimeOrigin::StaticAddr(boxed_decl));
        let global_term = fcu.pool.intern_term(tid, &TermKey::RuntimeGlobal(gid));
        let boxed_global = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: boxed_decl,
                args: &[global_term],
            },
        );
        let boxed_h0 = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: boxed_decl,
                args: &[h0],
            },
        );

        // Global + non-runtime holes must NOT produce carried runtime slots.
        let mut out = Vec::new();
        collect_carried_runtime_holes(&fcu, tid, boxed_global, &mut out);
        collect_carried_runtime_holes(&fcu, tid, h_type, &mut out);
        assert!(out.is_empty());

        // AssociatedType: `(Boxed<h0>).as(Reader<h1>).Assoc`
        let assoc_ty = fcu.pool.intern_term(
            tid,
            &TermKey::AssociatedType {
                interface: trait_decl,
                member: DeclId(99),
                subject: boxed_h0,
                args: &[h1],
            },
        );
        out.clear();
        collect_carried_runtime_holes(&fcu, tid, assoc_ty, &mut out);
        assert_eq!(out, vec![(1, ptr_arena), (0, ptr_arena)]);

        // Computation with effect args carrying runtime holes
        let comp_ty = fcu.pool.intern_term(
            tid,
            &TermKey::Computation {
                effects: &[EffectOpRef {
                    decl: trait_decl,
                    args: &[boxed_h0],
                }],
                result: TermId::VOID,
            },
        );
        out.clear();
        collect_carried_runtime_holes(&fcu, tid, comp_ty, &mut out);
        assert_eq!(out, vec![(0, ptr_arena)]);

        // CodeExpr carrying runtime hole in context and bare runtime hole in RuntimeField
        let sym_x = fcu.pool.intern_sym(tid, "x");
        let rf_h1 = fcu.pool.intern_term(
            tid,
            &TermKey::RuntimeField {
                base: h1,
                field_index: 0,
            },
        );
        let code_ty = fcu.pool.intern_term(
            tid,
            &TermKey::CodeExpr {
                context: &[(sym_x, boxed_h0)],
                result: rf_h1,
            },
        );
        out.clear();
        collect_carried_runtime_holes(&fcu, tid, code_ty, &mut out);
        assert_eq!(out, vec![(0, ptr_arena), (1, TermId::TY_PTR_U8)]);

        // ValClosure carrying runtime hole in captures
        let body_sym = fcu.pool.intern_sym(tid, "(body)");
        let val_clos = fcu.pool.intern_term(
            tid,
            &TermKey::ValClosure {
                ty: TermId::VOID,
                body_sexpr: body_sym,
                captures: &[boxed_h0],
            },
        );
        out.clear();
        collect_carried_runtime_holes(&fcu, tid, val_clos, &mut out);
        assert_eq!(out, vec![(0, ptr_arena)]);

        // Bare hole upgraded when a typed nominal referencing the same hole is also present
        let tup = fcu
            .pool
            .intern_term(tid, &TermKey::Tuple(&[rf_h1, boxed_h0]));
        let _ = OptSymId::NONE;
        out.clear();
        collect_carried_runtime_holes(&fcu, tid, tup, &mut out);
        assert_eq!(out, vec![(0, ptr_arena), (1, TermId::TY_PTR_U8)]);
    }
}

/// Definition-side identity of a clause binder in its owner's telescope.
pub fn clause_rigid(owner: crate::DeclId, index: usize) -> crate::DeclId {
    crate::DeclId(owner.0.wrapping_mul(1024).wrapping_add(index as u32 + 1))
}
