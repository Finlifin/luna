//! FCU-native bidirectional unification and static freeze barrier operating directly over
//! [`semantic_pool::InferenceArena`] and [`semantic_pool::SemanticPool`].
//!
//! Enforces `AGENTS.md` §5 and `docs/compilation/elaboration.md`:
//! - Zero global `AtomicU64` counters and zero `Arc<BTreeMap>` cloning — all trials use
//!   `InferenceArena::checkpoint()` / `rollback()` in O(writes).
//! - Definition-side `Rigid` parameters are NEVER solved or unified with distinct types.
//! - Runtime-dependent object identities (`RuntimeGlobal`, `RuntimeEnvId`, `Hole(_, Runtime)`,
//!   `RuntimeField`) NEVER rebind to another object even when their types match.
//! - `NormalForm` heads NEVER unfold (`Identity<T> != T`).
//! - `TypeRef { core, env }` equality and unification check BOTH `core` and `env`.
//! - `freeze_type_ref` rejects any unresolved or cyclic `MetaId` before mutating `SemanticPool`,
//!   and soundly merges argument `RuntimeEnvId`s when instantiating runtime-dependent templates.

use fcu::{DeclId, GlobalRuntimeId, RuntimeEnvId, Sort, TermId, ThreadId, TypeRef};
use semantic_pool::{
    InferTerm, InferTermId, InferenceArena, InferenceError, MetaId, RuntimeAtom, RuntimeAtomKind,
    SemanticPool, TermData, TermKey, shift_bound, subst_holes, subst_term,
};
use smallvec::SmallVec;

use crate::error::{Budget, UnifyError};
use crate::ptc_bridge::{NoPtcOracle, PtcDecision, PtcOracle};

/// Options controlling a unification pass.
#[derive(Clone, Copy, Debug)]
pub struct UnifyOptions {
    /// If true, permits assigning metas marked `reserved_for_producer`.
    pub allow_reserved_producer: bool,
    /// If true, decomposes two `NormalForm` terms with identical `(head, sort, arity)`.
    /// NEVER unfolds a `NormalForm` head against a non-matching term!
    pub decompose_same_normal_form_head: bool,
}

impl Default for UnifyOptions {
    #[inline]
    fn default() -> Self {
        Self {
            allow_reserved_producer: false,
            decompose_same_normal_form_head: true,
        }
    }
}

/// Follow assigned `MetaId` chains and trivial `Instantiate(Bound(0, idx), args)` projections
/// without mutating `SemanticPool`.
pub fn resolve_infer_term<'bump>(
    arena: &InferenceArena<'bump>,
    pool: &SemanticPool,
    mut id: InferTermId,
    max_hops: usize,
) -> InferTermId {
    for _ in 0..max_hops {
        match arena.term(id) {
            InferTerm::Meta(meta) => match arena.assigned(meta) {
                Some(next) => id = next,
                None => return id,
            },
            InferTerm::Instantiate {
                template,
                env,
                args,
            } => {
                if env == RuntimeEnvId::EMPTY {
                    if let TermData::Bound {
                        depth: 0, index, ..
                    } = pool.view(template)
                    {
                        if let Some(&arg) = args.get(index as usize) {
                            id = arg;
                            continue;
                        }
                    }
                }
                return id;
            }
            InferTerm::Frozen(_) => return id,
        }
    }
    id
}

/// Determine the semantic [`Sort`] of an [`InferTermId`].
pub fn infer_term_sort(arena: &InferenceArena<'_>, pool: &SemanticPool, id: InferTermId) -> Sort {
    match arena.term(id) {
        InferTerm::Frozen(tr) => pool.sort(tr.core),
        InferTerm::Meta(meta) => arena.meta_sort(meta),
        InferTerm::Instantiate { template, .. } => pool.sort(template),
    }
}

/// Collect all currently unassigned `MetaId`s reachable from `root` (deduplicated, deterministic).
pub fn collect_unresolved_metas(
    arena: &InferenceArena<'_>,
    pool: &SemanticPool,
    root: InferTermId,
) -> SmallVec<[MetaId; 4]> {
    let mut out = SmallVec::new();
    let mut visited_metas: SmallVec<[MetaId; 8]> = SmallVec::new();
    let mut stack: SmallVec<[InferTermId; 8]> = SmallVec::new();
    stack.push(root);

    while let Some(cur) = stack.pop() {
        match arena.term(cur) {
            InferTerm::Frozen(_) => {}
            InferTerm::Meta(meta) => {
                if visited_metas.contains(&meta) {
                    continue;
                }
                visited_metas.push(meta);
                match arena.assigned(meta) {
                    Some(target) => stack.push(target),
                    None => out.push(meta),
                }
            }
            InferTerm::Instantiate { template, args, .. } => {
                // Only inspect arguments whose `Bound(0, index)` actually appears in `template`.
                let used = collect_bound_indices(pool, template, 0);
                for idx in used {
                    if let Some(&arg) = args.get(idx as usize) {
                        stack.push(arg);
                    }
                }
            }
        }
    }
    out
}

/// Check whether `target` meta occurs anywhere inside `term` (occurs check).
pub fn occurs_in(
    arena: &InferenceArena<'_>,
    pool: &SemanticPool,
    target: MetaId,
    term: InferTermId,
) -> bool {
    let mut visited: SmallVec<[MetaId; 8]> = SmallVec::new();
    let mut stack: SmallVec<[InferTermId; 8]> = SmallVec::new();
    stack.push(term);

    while let Some(cur) = stack.pop() {
        match arena.term(cur) {
            InferTerm::Frozen(_) => {}
            InferTerm::Meta(meta) => {
                if meta == target {
                    return true;
                }
                if visited.contains(&meta) {
                    continue;
                }
                visited.push(meta);
                if let Some(next) = arena.assigned(meta) {
                    stack.push(next);
                }
            }
            InferTerm::Instantiate { template, args, .. } => {
                let used = collect_bound_indices(pool, template, 0);
                for idx in used {
                    if let Some(&arg) = args.get(idx as usize) {
                        stack.push(arg);
                    }
                }
            }
        }
    }
    false
}

/// Freeze an [`InferTermId`] into an immutable, meta-free [`TypeRef`] in `pool`.
///
/// Guarantees ZERO active `MetaId`s ever escape into `SemanticPool`:
/// - Any unresolved or cyclic `MetaId` returns `Err(InferenceError::Unresolved | Cycle)`
///   before writing outer composite terms into `pool`.
/// - Preserves and soundly merges `RuntimeEnvId`s across `Instantiate` arguments,
///   remapping `Hole` indices without colliding distinct runtime objects while preserving
///   aliasing when two arguments reference the exact same [`RuntimeAtom`].
pub fn freeze_type_ref(
    arena: &InferenceArena<'_>,
    pool: &SemanticPool,
    tid: ThreadId,
    root: InferTermId,
) -> Result<TypeRef, InferenceError> {
    let mut active_metas: SmallVec<[MetaId; 8]> = SmallVec::new();
    freeze_inner(arena, pool, tid, root, &mut active_metas)
}

fn freeze_inner(
    arena: &InferenceArena<'_>,
    pool: &SemanticPool,
    tid: ThreadId,
    node: InferTermId,
    active_metas: &mut SmallVec<[MetaId; 8]>,
) -> Result<TypeRef, InferenceError> {
    match arena.term(node) {
        InferTerm::Frozen(tr) => Ok(tr),
        InferTerm::Meta(meta) => {
            if active_metas.contains(&meta) {
                return Err(InferenceError::Cycle(meta));
            }
            let Some(target) = arena.assigned(meta) else {
                return Err(InferenceError::Unresolved(meta));
            };
            active_metas.push(meta);
            let res = freeze_inner(arena, pool, tid, target, active_metas);
            active_metas.pop();
            let tr = res?;
            let found_sort = pool.sort(tr.core);
            let expected_sort = arena.meta_sort(meta);
            if found_sort != expected_sort {
                return Err(InferenceError::SortMismatch {
                    meta,
                    expected: expected_sort,
                    found: found_sort,
                });
            }
            Ok(tr)
        }
        InferTerm::Instantiate {
            template,
            env,
            args,
        } => {
            // Fast path: bare `Bound(0, idx)` projection preserves the argument's exact TypeRef.
            if env == RuntimeEnvId::EMPTY {
                if let TermData::Bound {
                    depth: 0, index, ..
                } = pool.view(template)
                {
                    if let Some(&arg) = args.get(index as usize) {
                        return freeze_inner(arena, pool, tid, arg, active_metas);
                    }
                }
            }

            // Determine which argument slots are actually referenced by `template` (or `env`),
            // and freeze ALL used arguments before touching the pool for the outer term.
            let used_in_core = collect_bound_indices(pool, template, 0);
            let mut frozen_args: SmallVec<[Option<TypeRef>; 8]> =
                SmallVec::with_capacity(args.len());
            frozen_args.resize(args.len(), None);

            // Also mark any bound parameter referenced inside `env`.
            let env_atoms_orig = pool.env_atoms(env);
            let mut used_indices = used_in_core;
            for atom in &env_atoms_orig {
                if let RuntimeAtomKind::Bound {
                    depth: 0,
                    param_index,
                } = atom.as_entry()
                {
                    if !used_indices.contains(&param_index) {
                        used_indices.push(param_index);
                    }
                }
            }

            for &idx in &used_indices {
                if let Some(&arg) = args.get(idx as usize) {
                    frozen_args[idx as usize] =
                        Some(freeze_inner(arena, pool, tid, arg, active_metas)?);
                }
            }

            // Build combined RuntimeEnvId preserving aliasing and remapping Hole indices.
            let mut combined_atoms: SmallVec<[RuntimeAtom; 4]> = SmallVec::new();

            // 1. Seed with template's own env atoms (substituting Bound(0, i) if present).
            for &atom in &env_atoms_orig {
                let mapped = match atom.as_entry() {
                    RuntimeAtomKind::Bound { depth, param_index } => {
                        if depth == 0 {
                            if let Some(Some(arg_tr)) = frozen_args.get(param_index as usize) {
                                extract_single_runtime_atom(pool, *arg_tr).unwrap_or(atom)
                            } else {
                                atom
                            }
                        } else {
                            RuntimeAtom::bound(depth - 1, param_index)
                        }
                    }
                    _ => atom,
                };
                combined_atoms.push(mapped);
            }

            // 2. For each frozen argument, remap its non-empty env atoms into `combined_atoms`
            //    and rewrite its core `Hole`s to the new indices.
            let mut core_args: SmallVec<[TermId; 8]> = SmallVec::with_capacity(args.len());
            for slot in &frozen_args {
                match slot {
                    None => {
                        // Unused slot: placeholder (never substituted into `template`).
                        core_args.push(TermId::UNIT);
                    }
                    Some(arg_tr) => {
                        if arg_tr.env == RuntimeEnvId::EMPTY {
                            core_args.push(arg_tr.core);
                        } else {
                            let arg_atoms = pool.env_atoms(arg_tr.env);
                            let mut index_remap: SmallVec<[u16; 4]> =
                                SmallVec::with_capacity(arg_atoms.len());
                            for atom in &arg_atoms {
                                let remapped_atom = match atom.as_entry() {
                                    RuntimeAtomKind::Field {
                                        base_index,
                                        field_index,
                                    } => {
                                        let new_base = index_remap
                                            .get(base_index as usize)
                                            .copied()
                                            .unwrap_or(base_index as u16)
                                            as u32;
                                        RuntimeAtom::field(new_base, field_index)
                                    }
                                    _ => *atom,
                                };
                                let new_pos =
                                    intern_atom_in_vec(&mut combined_atoms, remapped_atom);
                                index_remap.push(new_pos);
                            }
                            let remapped_core =
                                subst_holes(pool, tid, arg_tr.core, &mut |old_idx, sort| {
                                    let new_idx = index_remap.get(old_idx as usize).copied()?;
                                    if new_idx == old_idx {
                                        None
                                    } else {
                                        Some(pool.intern_term(
                                            tid,
                                            &TermKey::Hole {
                                                index: new_idx,
                                                sort,
                                            },
                                        ))
                                    }
                                });
                            core_args.push(remapped_core);
                        }
                    }
                }
            }

            let new_core = subst_term(pool, tid, template, 0, &core_args);
            let new_env = if combined_atoms.is_empty() {
                RuntimeEnvId::EMPTY
            } else {
                pool.intern_env(tid, &combined_atoms)
            };
            Ok(TypeRef::new(new_core, new_env))
        }
    }
}

#[inline]
fn intern_atom_in_vec(atoms: &mut SmallVec<[RuntimeAtom; 4]>, atom: RuntimeAtom) -> u16 {
    if let Some(pos) = atoms.iter().position(|&a| a == atom) {
        pos as u16
    } else {
        let pos = atoms.len() as u16;
        atoms.push(atom);
        pos
    }
}

/// Extract a single [`RuntimeAtom`] from a runtime-sorted [`TypeRef`] if representable.
pub fn extract_single_runtime_atom(pool: &SemanticPool, tr: TypeRef) -> Option<RuntimeAtom> {
    match pool.view(tr.core) {
        TermData::RuntimeGlobal(g) => Some(RuntimeAtom::global(g)),
        TermData::Rigid {
            decl,
            sort: Sort::Runtime,
        } => Some(RuntimeAtom::rigid(decl)),
        TermData::Bound {
            depth,
            index,
            sort: Sort::Runtime,
        } => Some(RuntimeAtom::bound(depth, index)),
        TermData::Hole {
            index,
            sort: Sort::Runtime,
        } => pool.env_atoms(tr.env).get(index as usize).copied(),
        _ => None,
    }
}

/// Construct a closed or single-atom `TypeRef` representing a runtime object identity.
pub fn runtime_atom_to_type_ref(pool: &SemanticPool, tid: ThreadId, atom: RuntimeAtom) -> TypeRef {
    match atom.as_entry() {
        RuntimeAtomKind::Global(g) => {
            TypeRef::from_closed(pool.intern_term(tid, &TermKey::RuntimeGlobal(g)))
        }
        RuntimeAtomKind::Rigid(decl) => TypeRef::from_closed(pool.intern_term(
            tid,
            &TermKey::Rigid {
                decl,
                sort: Sort::Runtime,
            },
        )),
        RuntimeAtomKind::Bound { depth, param_index } => TypeRef::from_closed(pool.intern_term(
            tid,
            &TermKey::Bound {
                depth,
                index: param_index,
                sort: Sort::Runtime,
            },
        )),
        RuntimeAtomKind::Local { .. } | RuntimeAtomKind::Field { .. } => {
            let hole = pool.intern_term(
                tid,
                &TermKey::Hole {
                    index: 0,
                    sort: Sort::Runtime,
                },
            );
            let env = pool.intern_env(tid, &[atom]);
            TypeRef::new(hole, env)
        }
    }
}

// ── Bidirectional Unification Entry Points ──────────────────────────────────

/// Unify two [`InferTermId`]s without PTC fallback (pure structural + rigid/runtime guards).
pub fn unify<'bump>(
    arena: &mut InferenceArena<'bump>,
    pool: &SemanticPool,
    tid: ThreadId,
    left: InferTermId,
    right: InferTermId,
    budget: &mut Budget,
) -> Result<(), UnifyError> {
    let mut no_ptc = NoPtcOracle;
    unify_with_ptc(
        arena,
        pool,
        tid,
        left,
        right,
        &mut no_ptc,
        UnifyOptions::default(),
        budget,
    )
}

/// Unify two [`InferTermId`]s with [`PtcOracle`] semantic fallback when syntactic equality differs.
///
/// Atomic on error: rolls back any partial meta assignments made during the failed unification!
#[allow(clippy::too_many_arguments)]
pub fn unify_with_ptc<'bump>(
    arena: &mut InferenceArena<'bump>,
    pool: &SemanticPool,
    tid: ThreadId,
    left: InferTermId,
    right: InferTermId,
    ptc: &mut dyn PtcOracle,
    opts: UnifyOptions,
    budget: &mut Budget,
) -> Result<(), UnifyError> {
    let cp = arena.checkpoint();
    let res = unify_inner(arena, pool, tid, left, right, 0, ptc, opts, budget);
    match res {
        Ok(()) => {
            arena.commit(cp);
            Ok(())
        }
        Err(err) => {
            arena.rollback(cp);
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn unify_inner<'bump>(
    arena: &mut InferenceArena<'bump>,
    pool: &SemanticPool,
    tid: ThreadId,
    left: InferTermId,
    right: InferTermId,
    depth: usize,
    ptc: &mut dyn PtcOracle,
    opts: UnifyOptions,
    budget: &mut Budget,
) -> Result<(), UnifyError> {
    budget.tick(depth)?;

    let left = resolve_infer_term(arena, pool, left, 64);
    let right = resolve_infer_term(arena, pool, right, 64);
    if left == right {
        return Ok(());
    }

    match (arena.term(left), arena.term(right)) {
        (InferTerm::Meta(m1), InferTerm::Meta(m2)) if m1 == m2 => Ok(()),

        (InferTerm::Meta(meta), _) => assign_meta(arena, pool, meta, right, opts),
        (_, InferTerm::Meta(meta)) => assign_meta(arena, pool, meta, left, opts),

        (InferTerm::Frozen(tr1), InferTerm::Frozen(tr2)) => {
            unify_frozen(pool, tid, tr1, tr2, depth, ptc, opts, budget)
        }

        (
            InferTerm::Instantiate {
                template,
                env,
                args,
            },
            InferTerm::Frozen(actual),
        ) => unify_template_vs_frozen(
            arena,
            pool,
            tid,
            template,
            env,
            args,
            actual,
            0,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            InferTerm::Frozen(actual),
            InferTerm::Instantiate {
                template,
                env,
                args,
            },
        ) => unify_template_vs_frozen(
            arena,
            pool,
            tid,
            template,
            env,
            args,
            actual,
            0,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            InferTerm::Instantiate {
                template: t1,
                env: e1,
                args: a1,
            },
            InferTerm::Instantiate {
                template: t2,
                env: e2,
                args: a2,
            },
        ) => unify_template_vs_template(
            arena,
            pool,
            tid,
            t1,
            e1,
            a1,
            t2,
            e2,
            a2,
            0,
            depth + 1,
            ptc,
            opts,
            budget,
        ),
    }
}

fn assign_meta<'bump>(
    arena: &mut InferenceArena<'bump>,
    pool: &SemanticPool,
    meta: MetaId,
    value: InferTermId,
    opts: UnifyOptions,
) -> Result<(), UnifyError> {
    if !opts.allow_reserved_producer && arena.is_reserved_for_producer(meta) {
        return Err(UnifyError::ReservedMeta(meta));
    }
    let expected = arena.meta_sort(meta);
    let found = infer_term_sort(arena, pool, value);
    if expected != found {
        return Err(UnifyError::SortMismatch { expected, found });
    }
    if occurs_in(arena, pool, meta, value) {
        return Err(UnifyError::OccursCheck(meta));
    }
    arena.assign(meta, value)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn unify_frozen(
    pool: &SemanticPool,
    tid: ThreadId,
    tr1: TypeRef,
    tr2: TypeRef,
    depth: usize,
    ptc: &mut dyn PtcOracle,
    opts: UnifyOptions,
    budget: &mut Budget,
) -> Result<(), UnifyError> {
    budget.tick(depth)?;

    // Fast path: 64-bit exact equality of (core, env).
    if tr1 == tr2 {
        return Ok(());
    }

    // Same core, different runtime env: if `core` contains no `Hole`, the runtime env is vacuous
    // (e.g. `u8 @ EMPTY` vs `u8 @ [arena]` when projecting args out of `Vec<u8, A, Hole(0)>`).
    // If `core` DOES contain `Hole`s, check whether every referenced runtime `Hole(i)` resolves
    // to the exact same `RuntimeAtom` in both `tr1.env` and `tr2.env` (e.g. `Hole(0) @ [a, b]`
    // vs `Hole(0) @ [a]` refer to the identical runtime object `a`!).
    // Otherwise NEVER assume equal; ask PTC or fail with RuntimeIdentityMismatch!
    if tr1.core == tr2.core && tr1.env != tr2.env {
        if !has_any_hole(pool, tr1.core)
            && !matches!(
                pool.view(tr1.core),
                TermData::TraitObject { .. } | TermData::ContextualClosure { .. }
            )
        {
            return Ok(());
        }
        let mut referenced_holes = SmallVec::<[u16; 4]>::new();
        collect_runtime_hole_indices(pool, tr1.core, &mut referenced_holes, 0);
        if !referenced_holes.is_empty() {
            let atoms1 = pool.env_atoms(tr1.env);
            let atoms2 = pool.env_atoms(tr2.env);
            let resolve_hole =
                |env: RuntimeEnvId, atoms: &[RuntimeAtom], h: u16| -> Option<RuntimeAtom> {
                    if env.is_empty() {
                        Some(RuntimeAtom::bound(0, u32::from(h)))
                    } else {
                        atoms.get(h as usize).copied()
                    }
                };
            let all_same_atoms = referenced_holes.iter().all(|&h| {
                matches!(
                    (resolve_hole(tr1.env, &atoms1, h), resolve_hole(tr2.env, &atoms2, h)),
                    (Some(a1), Some(a2)) if a1 == a2
                )
            });
            if all_same_atoms {
                return Ok(());
            }
        }
        return match ptc.prove_type_eq(tr1, tr2, budget) {
            PtcDecision::Valid => Ok(()),
            PtcDecision::BudgetExhausted => Err(UnifyError::BudgetExhausted),
            PtcDecision::Refuted | PtcDecision::Unknown => {
                Err(UnifyError::RuntimeIdentityMismatch {
                    left: tr1,
                    right: tr2,
                })
            }
        };
    }

    // Check sort equality first.
    let s1 = pool.sort(tr1.core);
    let s2 = pool.sort(tr2.core);
    if s1 != s2 {
        return Err(UnifyError::SortMismatch {
            expected: s1,
            found: s2,
        });
    }

    // Runtime-sorted identity comparison: NEVER rebind distinct runtime objects!
    if s1 == Sort::Runtime {
        let resolve_rt = |tr: TypeRef| {
            extract_single_runtime_atom(pool, tr).or_else(|| {
                if tr.env.is_empty()
                    && let TermData::Hole {
                        index,
                        sort: Sort::Runtime,
                    } = pool.view(tr.core)
                {
                    Some(RuntimeAtom::bound(0, u32::from(index)))
                } else {
                    None
                }
            })
        };
        if let (Some(a1), Some(a2)) = (resolve_rt(tr1), resolve_rt(tr2)) {
            if a1 == a2 {
                return Ok(());
            }
        }
        return match ptc.prove_type_eq(tr1, tr2, budget) {
            PtcDecision::Valid => Ok(()),
            PtcDecision::BudgetExhausted => Err(UnifyError::BudgetExhausted),
            PtcDecision::Refuted | PtcDecision::Unknown => {
                Err(UnifyError::RuntimeIdentityMismatch {
                    left: tr1,
                    right: tr2,
                })
            }
        };
    }

    let d1 = pool.view(tr1.core);
    let d2 = pool.view(tr2.core);

    // Rigid parameters NEVER solve or unify with distinct terms unless PTC proves equality.
    match (&d1, &d2) {
        (TermData::Rigid { decl, .. }, _) => {
            return match ptc.prove_type_eq(tr1, tr2, budget) {
                PtcDecision::Valid => Ok(()),
                PtcDecision::BudgetExhausted => Err(UnifyError::BudgetExhausted),
                PtcDecision::Refuted | PtcDecision::Unknown => Err(UnifyError::RigidMismatch {
                    rigid: *decl,
                    other: tr2.core,
                }),
            };
        }
        (_, TermData::Rigid { decl, .. }) => {
            return match ptc.prove_type_eq(tr1, tr2, budget) {
                PtcDecision::Valid => Ok(()),
                PtcDecision::BudgetExhausted => Err(UnifyError::BudgetExhausted),
                PtcDecision::Refuted | PtcDecision::Unknown => Err(UnifyError::RigidMismatch {
                    rigid: *decl,
                    other: tr1.core,
                }),
            };
        }
        _ => {}
    }

    // Normal-form heads NEVER unfold (`Identity<T> != T`).
    match (&d1, &d2) {
        (
            TermData::NormalForm {
                head: h1,
                sort: ns1,
                args: args1,
            },
            TermData::NormalForm {
                head: h2,
                sort: ns2,
                args: args2,
            },
        ) => {
            if h1 == h2
                && ns1 == ns2
                && args1.len() == args2.len()
                && opts.decompose_same_normal_form_head
            {
                let mut all_ok = true;
                for (&a1, &a2) in args1.iter().zip(args2.iter()) {
                    if unify_frozen(
                        pool,
                        tid,
                        TypeRef::new(a1, tr1.env),
                        TypeRef::new(a2, tr2.env),
                        depth + 1,
                        ptc,
                        opts,
                        budget,
                    )
                    .is_err()
                    {
                        all_ok = false;
                        break;
                    }
                }
                if all_ok {
                    return Ok(());
                }
            }
            return match ptc.prove_type_eq(tr1, tr2, budget) {
                PtcDecision::Valid => Ok(()),
                PtcDecision::BudgetExhausted => Err(UnifyError::BudgetExhausted),
                PtcDecision::Refuted | PtcDecision::Unknown => {
                    Err(UnifyError::NormalFormMismatch {
                        left: tr1.core,
                        right: tr2.core,
                    })
                }
            };
        }
        (
            TermData::NormalForm {
                head,
                sort: semantic_pool::Sort::Type,
                args,
            },
            TermData::Primitive(semantic_pool::Primitive::BitVec(w)),
        ) if args.len() == 1 && ptc.is_builtin_bitvec_head(*head) => {
            let w_term = intern_bitvec_width(pool, tid, *w);
            return unify_frozen(
                pool,
                tid,
                TypeRef::new(args[0], tr1.env),
                TypeRef::new(w_term, tr2.env),
                depth + 1,
                ptc,
                opts,
                budget,
            );
        }
        (
            TermData::Primitive(semantic_pool::Primitive::BitVec(w)),
            TermData::NormalForm {
                head,
                sort: semantic_pool::Sort::Type,
                args,
            },
        ) if args.len() == 1 && ptc.is_builtin_bitvec_head(*head) => {
            let w_term = intern_bitvec_width(pool, tid, *w);
            return unify_frozen(
                pool,
                tid,
                TypeRef::new(w_term, tr1.env),
                TypeRef::new(args[0], tr2.env),
                depth + 1,
                ptc,
                opts,
                budget,
            );
        }
        (TermData::NormalForm { .. }, _) | (_, TermData::NormalForm { .. }) => {
            return match ptc.prove_type_eq(tr1, tr2, budget) {
                PtcDecision::Valid => Ok(()),
                PtcDecision::BudgetExhausted => Err(UnifyError::BudgetExhausted),
                PtcDecision::Refuted | PtcDecision::Unknown => {
                    Err(UnifyError::NormalFormMismatch {
                        left: tr1.core,
                        right: tr2.core,
                    })
                }
            };
        }
        _ => {}
    }

    // Structural recursion across injective type constructors.
    let structural = match (&d1, &d2) {
        (TermData::Optional(a), TermData::Optional(b))
        | (TermData::Pointer(a), TermData::Pointer(b))
        | (TermData::Lift(a), TermData::Lift(b))
        | (TermData::ComptimeFunction(a), TermData::ComptimeFunction(b))
        | (TermData::UnsafeFunction(a), TermData::UnsafeFunction(b))
        | (TermData::PureFunction(a), TermData::PureFunction(b)) => unify_frozen(
            pool,
            tid,
            TypeRef::new(*a, tr1.env),
            TypeRef::new(*b, tr2.env),
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            TermData::AbiFunction {
                abi: abi1,
                variadic: v1,
                inner: a,
            },
            TermData::AbiFunction {
                abi: abi2,
                variadic: v2,
                inner: b,
            },
        ) if abi1 == abi2 && v1 == v2 => unify_frozen(
            pool,
            tid,
            TypeRef::new(*a, tr1.env),
            TypeRef::new(*b, tr2.env),
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            TermData::NormalFormFunction {
                inner: a,
                collector_index: c1,
            },
            TermData::NormalFormFunction {
                inner: b,
                collector_index: c2,
            },
        ) if c1 == c2 => unify_frozen(
            pool,
            tid,
            TypeRef::new(*a, tr1.env),
            TypeRef::new(*b, tr2.env),
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            TermData::Nominal {
                decl: id1,
                args: args1,
            },
            TermData::Nominal {
                decl: id2,
                args: args2,
            },
        ) if id1 == id2 && args1.len() == args2.len() => unify_frozen_slices(
            pool,
            tid,
            args1,
            tr1.env,
            args2,
            tr2.env,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            TermData::TraitObject {
                interface: id1,
                args: args1,
            },
            TermData::TraitObject {
                interface: id2,
                args: args2,
            },
        ) if id1 == id2 && args1.len() == args2.len() => unify_frozen_slices(
            pool,
            tid,
            args1,
            tr1.env,
            args2,
            tr2.env,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (TermData::Tuple(items1), TermData::Tuple(items2)) if items1.len() == items2.len() => {
            unify_frozen_slices(
                pool,
                tid,
                items1,
                tr1.env,
                items2,
                tr2.env,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }

        (
            TermData::ValListConcat {
                ty: ty1,
                parts: parts1,
            },
            TermData::ValListConcat {
                ty: ty2,
                parts: parts2,
            },
        ) if parts1.len() == parts2.len() => {
            let ty_ok = if *ty1 != TermId::ANY_TYPE && *ty2 != TermId::ANY_TYPE && ty1 != ty2 {
                unify_frozen(
                    pool,
                    tid,
                    TypeRef::new(*ty1, tr1.env),
                    TypeRef::new(*ty2, tr2.env),
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )
            } else {
                Ok(())
            };
            ty_ok.and_then(|()| {
                unify_frozen_slices(
                    pool,
                    tid,
                    parts1,
                    tr1.env,
                    parts2,
                    tr2.env,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )
            })
        }

        (TermData::Record(f1), TermData::Record(f2))
            if f1.len() == f2.len()
                && f1.iter().zip(f2.iter()).all(|((n1, _), (n2, _))| n1 == n2) =>
        {
            let mut r = Ok(());
            for ((_, t1), (_, t2)) in f1.iter().zip(f2.iter()) {
                r = unify_frozen(
                    pool,
                    tid,
                    TypeRef::new(*t1, tr1.env),
                    TypeRef::new(*t2, tr2.env),
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                );
                if r.is_err() {
                    break;
                }
            }
            r
        }

        (
            TermData::Function {
                params: p1,
                result: r1,
            },
            TermData::Function {
                params: p2,
                result: r2,
            },
        ) if p1.len() == p2.len() && p1.iter().zip(p2.iter()).all(|(a, b)| a.sort == b.sort) => {
            let mut res = Ok(());
            for (a, b) in p1.iter().zip(p2.iter()) {
                res = unify_frozen(
                    pool,
                    tid,
                    TypeRef::new(a.ty, tr1.env),
                    TypeRef::new(b.ty, tr2.env),
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                );
                if res.is_err() {
                    break;
                }
            }
            if res.is_ok() {
                res = unify_frozen(
                    pool,
                    tid,
                    TypeRef::new(*r1, tr1.env),
                    TypeRef::new(*r2, tr2.env),
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                );
            }
            res
        }

        (
            TermData::Closure {
                environment: e1,
                signature: s1,
            },
            TermData::Closure {
                environment: e2,
                signature: s2,
            },
        ) if e1.len() == e2.len() => unify_frozen_slices(
            pool,
            tid,
            e1,
            tr1.env,
            e2,
            tr2.env,
            depth + 1,
            ptc,
            opts,
            budget,
        )
        .and_then(|()| {
            unify_frozen(
                pool,
                tid,
                TypeRef::new(*s1, tr1.env),
                TypeRef::new(*s2, tr2.env),
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }),

        (
            TermData::RefinedCallback {
                base: b1,
                guarantees: g1,
            },
            TermData::RefinedCallback {
                base: b2,
                guarantees: g2,
            },
        ) if g1 == g2 => unify_frozen(
            pool,
            tid,
            TypeRef::new(*b1, tr1.env),
            TypeRef::new(*b2, tr2.env),
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            TermData::ContextualClosure {
                context: c1,
                signature: s1,
            },
            TermData::ContextualClosure {
                context: c2,
                signature: s2,
            },
        ) => unify_frozen(
            pool,
            tid,
            TypeRef::new(*c1, tr1.env),
            TypeRef::new(*c2, tr2.env),
            depth + 1,
            ptc,
            opts,
            budget,
        )
        .and_then(|()| {
            unify_frozen(
                pool,
                tid,
                TypeRef::new(*s1, tr1.env),
                TypeRef::new(*s2, tr2.env),
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }),

        (
            TermData::ContextualClosure {
                context: c1,
                signature: s1,
            },
            TermData::Closure {
                environment: env2,
                signature: s2,
            },
        ) => {
            let ctx2 = pool.intern_term(tid, &TermKey::ClosureContextValue(&env2));
            unify_frozen(
                pool,
                tid,
                TypeRef::new(*c1, tr1.env),
                TypeRef::new(ctx2, tr2.env),
                depth + 1,
                ptc,
                opts,
                budget,
            )
            .and_then(|()| {
                unify_frozen(
                    pool,
                    tid,
                    TypeRef::new(*s1, tr1.env),
                    TypeRef::new(*s2, tr2.env),
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )
            })
        }

        (
            TermData::Closure {
                environment: env1,
                signature: s1,
            },
            TermData::ContextualClosure {
                context: c2,
                signature: s2,
            },
        ) => {
            let ctx1 = pool.intern_term(tid, &TermKey::ClosureContextValue(&env1));
            unify_frozen(
                pool,
                tid,
                TypeRef::new(ctx1, tr1.env),
                TypeRef::new(*c2, tr2.env),
                depth + 1,
                ptc,
                opts,
                budget,
            )
            .and_then(|()| {
                unify_frozen(
                    pool,
                    tid,
                    TypeRef::new(*s1, tr1.env),
                    TypeRef::new(*s2, tr2.env),
                    depth + 1,
                    ptc,
                    opts,
                    budget,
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
        ) if e1.len() == e2.len() => unify_frozen_slices(
            pool,
            tid,
            e1,
            tr1.env,
            e2,
            tr2.env,
            depth + 1,
            ptc,
            opts,
            budget,
        )
        .and_then(|()| {
            unify_frozen(
                pool,
                tid,
                TypeRef::new(*r1, tr1.env),
                TypeRef::new(*r2, tr2.env),
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }),

        (
            TermData::Computation {
                effects: ef1,
                result: r1,
            },
            TermData::Computation {
                effects: ef2,
                result: r2,
            },
        ) if ef1.len() == ef2.len()
            && ef1.iter().zip(ef2.iter()).all(|(a, b)| {
                a.decl == b.decl && a.layer == b.layer && a.args.len() == b.args.len()
            }) =>
        {
            let mut res = Ok(());
            for (a, b) in ef1.iter().zip(ef2.iter()) {
                res = unify_frozen_slices(
                    pool,
                    tid,
                    &a.args,
                    tr1.env,
                    &b.args,
                    tr2.env,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                );
                if res.is_err() {
                    break;
                }
            }
            if res.is_ok() {
                res = unify_frozen(
                    pool,
                    tid,
                    TypeRef::new(*r1, tr1.env),
                    TypeRef::new(*r2, tr2.env),
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                );
            }
            res
        }

        (
            TermData::CodeExpr {
                context: c1,
                result: r1,
            },
            TermData::CodeExpr {
                context: c2,
                result: r2,
            },
        ) if pool.is_code_expr_unsafe(tr1.core) == pool.is_code_expr_unsafe(tr2.core)
            && c1.len() == c2.len()
            && c1.iter().zip(c2.iter()).all(|((n1, _), (n2, _))| n1 == n2) =>
        {
            let mut res = Ok(());
            for ((_, t1), (_, t2)) in c1.iter().zip(c2.iter()) {
                res = unify_frozen(
                    pool,
                    tid,
                    TypeRef::new(*t1, tr1.env),
                    TypeRef::new(*t2, tr2.env),
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                );
                if res.is_err() {
                    break;
                }
            }
            if res.is_ok() {
                res = unify_frozen(
                    pool,
                    tid,
                    TypeRef::new(*r1, tr1.env),
                    TypeRef::new(*r2, tr2.env),
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                );
            }
            res
        }

        (
            TermData::CodePattern {
                subject: s1,
                context: c1,
            },
            TermData::CodePattern {
                subject: s2,
                context: c2,
            },
        ) if c1.len() == c2.len()
            && c1.iter().zip(c2.iter()).all(|((n1, _), (n2, _))| n1 == n2) =>
        {
            let mut res = unify_frozen(
                pool,
                tid,
                TypeRef::new(*s1, tr1.env),
                TypeRef::new(*s2, tr2.env),
                depth + 1,
                ptc,
                opts,
                budget,
            );
            if res.is_ok() {
                for ((_, t1), (_, t2)) in c1.iter().zip(c2.iter()) {
                    res = unify_frozen(
                        pool,
                        tid,
                        TypeRef::new(*t1, tr1.env),
                        TypeRef::new(*t2, tr2.env),
                        depth + 1,
                        ptc,
                        opts,
                        budget,
                    );
                    if res.is_err() {
                        break;
                    }
                }
            }
            res
        }

        _ => Err(UnifyError::Mismatch {
            left: tr1,
            right: tr2,
        }),
    };

    if structural.is_ok() {
        return Ok(());
    }

    // Fallback to PTC when syntactic structures differ.
    match ptc.prove_type_eq(tr1, tr2, budget) {
        PtcDecision::Valid => Ok(()),
        PtcDecision::BudgetExhausted => Err(UnifyError::BudgetExhausted),
        PtcDecision::Refuted | PtcDecision::Unknown => structural,
    }
}

#[allow(clippy::too_many_arguments)]
fn unify_frozen_slices(
    pool: &SemanticPool,
    tid: ThreadId,
    s1: &[TermId],
    e1: RuntimeEnvId,
    s2: &[TermId],
    e2: RuntimeEnvId,
    depth: usize,
    ptc: &mut dyn PtcOracle,
    opts: UnifyOptions,
    budget: &mut Budget,
) -> Result<(), UnifyError> {
    for (&a, &b) in s1.iter().zip(s2.iter()) {
        unify_frozen(
            pool,
            tid,
            TypeRef::new(a, e1),
            TypeRef::new(b, e2),
            depth,
            ptc,
            opts,
            budget,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn unify_template_vs_frozen<'bump>(
    arena: &mut InferenceArena<'bump>,
    pool: &SemanticPool,
    tid: ThreadId,
    template: TermId,
    tmpl_env: RuntimeEnvId,
    args: &'bump [InferTermId],
    actual: TypeRef,
    nesting: u32,
    depth: usize,
    ptc: &mut dyn PtcOracle,
    opts: UnifyOptions,
    budget: &mut Budget,
) -> Result<(), UnifyError> {
    budget.tick(depth)?;

    let td = pool.view(template);

    // Case 1: Template hits one of our own bound parameter slots at `depth == nesting`.
    if let TermData::Bound {
        depth: b_depth,
        index,
        sort,
    } = td
    {
        if b_depth == nesting {
            let arg_term = *args
                .get(index as usize)
                .ok_or(UnifyError::MissingBoundArg {
                    index,
                    arity: args.len(),
                })?;
            let actual_sort = pool.sort(actual.core);
            if actual_sort != sort {
                return Err(UnifyError::SortMismatch {
                    expected: sort,
                    found: actual_sort,
                });
            }
            // Strip `nesting` local binders; reject if `actual` references an inner binder < nesting.
            let exported_core = if nesting == 0 {
                actual.core
            } else {
                if has_bound_below(pool, actual.core, nesting) {
                    return Err(UnifyError::EscapingBound {
                        depth: nesting,
                        index,
                    });
                }
                shift_bound(pool, tid, actual.core, -(nesting as i32), nesting)
            };
            // Isolate runtime atom if this bound slot is Sort::Runtime and refers to a Hole in actual.env.
            let exported = if sort == Sort::Runtime {
                if let Some(atom) =
                    extract_single_runtime_atom(pool, TypeRef::new(exported_core, actual.env))
                {
                    runtime_atom_to_type_ref(pool, tid, atom)
                } else {
                    TypeRef::new(exported_core, actual.env)
                }
            } else if has_any_hole(pool, exported_core) {
                TypeRef::new(exported_core, actual.env)
            } else {
                TypeRef::from_closed(exported_core)
            };
            let frozen_id = arena.frozen(exported);
            return unify_inner(
                arena,
                pool,
                tid,
                arg_term,
                frozen_id,
                depth + 1,
                ptc,
                opts,
                budget,
            );
        }
    }

    // Fast path: if `template` has NO bound occurrences at `nesting`, it's already closed w.r.t. `args`!
    if !has_bound_at(pool, template, nesting) {
        let closed_tmpl = TypeRef::new(template, tmpl_env);
        return unify_frozen(pool, tid, closed_tmpl, actual, depth + 1, ptc, opts, budget);
    }

    let ad = pool.view(actual.core);

    match (&td, &ad) {
        (TermData::Optional(a), TermData::Optional(b))
        | (TermData::Pointer(a), TermData::Pointer(b))
        | (TermData::Lift(a), TermData::Lift(b))
        | (TermData::ComptimeFunction(a), TermData::ComptimeFunction(b))
        | (TermData::UnsafeFunction(a), TermData::UnsafeFunction(b))
        | (TermData::PureFunction(a), TermData::PureFunction(b)) => unify_template_vs_frozen(
            arena,
            pool,
            tid,
            *a,
            tmpl_env,
            args,
            TypeRef::new(*b, actual.env),
            nesting,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            TermData::AbiFunction {
                abi: abi1,
                variadic: v1,
                inner: a,
            },
            TermData::AbiFunction {
                abi: abi2,
                variadic: v2,
                inner: b,
            },
        ) if abi1 == abi2 && v1 == v2 => unify_template_vs_frozen(
            arena,
            pool,
            tid,
            *a,
            tmpl_env,
            args,
            TypeRef::new(*b, actual.env),
            nesting,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            TermData::NormalFormFunction {
                inner: a,
                collector_index: c1,
            },
            TermData::NormalFormFunction {
                inner: b,
                collector_index: c2,
            },
        ) if c1 == c2 => unify_template_vs_frozen(
            arena,
            pool,
            tid,
            *a,
            tmpl_env,
            args,
            TypeRef::new(*b, actual.env),
            nesting,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            TermData::Nominal {
                decl: id1,
                args: t_args,
            },
            TermData::Nominal {
                decl: id2,
                args: a_args,
            },
        ) if id1 == id2 && t_args.len() == a_args.len() => {
            for (&ta, &aa) in t_args.iter().zip(a_args.iter()) {
                unify_template_vs_frozen(
                    arena,
                    pool,
                    tid,
                    ta,
                    tmpl_env,
                    args,
                    TypeRef::new(aa, actual.env),
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }

        (
            TermData::TraitObject {
                interface: id1,
                args: t_args,
            },
            TermData::TraitObject {
                interface: id2,
                args: a_args,
            },
        ) if id1 == id2 && t_args.len() == a_args.len() => {
            for (&ta, &aa) in t_args.iter().zip(a_args.iter()) {
                unify_template_vs_frozen(
                    arena,
                    pool,
                    tid,
                    ta,
                    tmpl_env,
                    args,
                    TypeRef::new(aa, actual.env),
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }

        // NormalForm: NEVER unfold; decompose ONLY when head, sort, and arity match!
        (
            TermData::NormalForm {
                head: h1,
                sort: s1,
                args: t_args,
            },
            TermData::NormalForm {
                head: h2,
                sort: s2,
                args: a_args,
            },
        ) if h1 == h2
            && s1 == s2
            && t_args.len() == a_args.len()
            && opts.decompose_same_normal_form_head =>
        {
            for (&ta, &aa) in t_args.iter().zip(a_args.iter()) {
                unify_template_vs_frozen(
                    arena,
                    pool,
                    tid,
                    ta,
                    tmpl_env,
                    args,
                    TypeRef::new(aa, actual.env),
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }
        (
            TermData::NormalForm {
                head,
                sort: semantic_pool::Sort::Type,
                args: t_args,
            },
            TermData::Primitive(semantic_pool::Primitive::BitVec(w)),
        ) if t_args.len() == 1 && ptc.is_builtin_bitvec_head(*head) => {
            let w_term = intern_bitvec_width(pool, tid, *w);
            unify_template_vs_frozen(
                arena,
                pool,
                tid,
                t_args[0],
                tmpl_env,
                args,
                TypeRef::new(w_term, actual.env),
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }
        (
            TermData::Primitive(semantic_pool::Primitive::BitVec(w)),
            TermData::NormalForm {
                head,
                sort: semantic_pool::Sort::Type,
                args: a_args,
            },
        ) if a_args.len() == 1 && ptc.is_builtin_bitvec_head(*head) => {
            let w_term = intern_bitvec_width(pool, tid, *w);
            unify_template_vs_frozen(
                arena,
                pool,
                tid,
                w_term,
                tmpl_env,
                args,
                TypeRef::new(a_args[0], actual.env),
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }
        (TermData::NormalForm { .. }, _) | (_, TermData::NormalForm { .. }) => {
            Err(UnifyError::NormalFormMismatch {
                left: template,
                right: actual.core,
            })
        }

        (TermData::Tuple(t_items), TermData::Tuple(a_items)) if t_items.len() == a_items.len() => {
            for (&ta, &aa) in t_items.iter().zip(a_items.iter()) {
                unify_template_vs_frozen(
                    arena,
                    pool,
                    tid,
                    ta,
                    tmpl_env,
                    args,
                    TypeRef::new(aa, actual.env),
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }

        (
            TermData::ValListConcat {
                ty: t_ty,
                parts: t_parts,
            },
            TermData::ValListConcat {
                ty: a_ty,
                parts: a_parts,
            },
        ) if t_parts.len() == a_parts.len() => {
            if *t_ty != TermId::ANY_TYPE && *a_ty != TermId::ANY_TYPE && t_ty != a_ty {
                unify_template_vs_frozen(
                    arena,
                    pool,
                    tid,
                    *t_ty,
                    tmpl_env,
                    args,
                    TypeRef::new(*a_ty, actual.env),
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            for (&tp, &ap) in t_parts.iter().zip(a_parts.iter()) {
                unify_template_vs_frozen(
                    arena,
                    pool,
                    tid,
                    tp,
                    tmpl_env,
                    args,
                    TypeRef::new(ap, actual.env),
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }

        (TermData::Record(t_fields), TermData::Record(a_fields))
            if t_fields.len() == a_fields.len()
                && t_fields
                    .iter()
                    .zip(a_fields.iter())
                    .all(|((n1, _), (n2, _))| n1 == n2) =>
        {
            for ((_, ta), (_, aa)) in t_fields.iter().zip(a_fields.iter()) {
                unify_template_vs_frozen(
                    arena,
                    pool,
                    tid,
                    *ta,
                    tmpl_env,
                    args,
                    TypeRef::new(*aa, actual.env),
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }

        (
            TermData::Function {
                params: tp,
                result: tr,
            },
            TermData::Function {
                params: ap,
                result: ar,
            },
        ) if tp.len() == ap.len() && tp.iter().zip(ap.iter()).all(|(a, b)| a.sort == b.sort) => {
            for (p1, p2) in tp.iter().zip(ap.iter()) {
                unify_template_vs_frozen(
                    arena,
                    pool,
                    tid,
                    p1.ty,
                    tmpl_env,
                    args,
                    TypeRef::new(p2.ty, actual.env),
                    nesting + 1,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            unify_template_vs_frozen(
                arena,
                pool,
                tid,
                *tr,
                tmpl_env,
                args,
                TypeRef::new(*ar, actual.env),
                nesting + 1,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }

        (
            TermData::Closure {
                environment: te,
                signature: ts,
            },
            TermData::Closure {
                environment: ae,
                signature: asig,
            },
        ) if te.len() == ae.len() => {
            for (&t_item, &a_item) in te.iter().zip(ae.iter()) {
                unify_template_vs_frozen(
                    arena,
                    pool,
                    tid,
                    t_item,
                    tmpl_env,
                    args,
                    TypeRef::new(a_item, actual.env),
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            unify_template_vs_frozen(
                arena,
                pool,
                tid,
                *ts,
                tmpl_env,
                args,
                TypeRef::new(*asig, actual.env),
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }

        (
            TermData::RefinedCallback {
                base: tb,
                guarantees: tg,
            },
            TermData::RefinedCallback {
                base: ab,
                guarantees: ag,
            },
        ) if tg == ag => unify_template_vs_frozen(
            arena,
            pool,
            tid,
            *tb,
            tmpl_env,
            args,
            TypeRef::new(*ab, actual.env),
            nesting,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (TermData::RefinedCallback { base: tb, .. }, _) if depth == 0 => unify_template_vs_frozen(
            arena,
            pool,
            tid,
            *tb,
            tmpl_env,
            args,
            actual,
            nesting,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (_, TermData::RefinedCallback { base: ab, .. }) if depth == 0 => unify_template_vs_frozen(
            arena,
            pool,
            tid,
            template,
            tmpl_env,
            args,
            TypeRef::new(*ab, actual.env),
            nesting,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            TermData::ContextualClosure {
                context: tc,
                signature: ts,
            },
            TermData::ContextualClosure {
                context: ac,
                signature: asig,
            },
        ) => {
            unify_template_vs_frozen(
                arena,
                pool,
                tid,
                *tc,
                tmpl_env,
                args,
                TypeRef::new(*ac, actual.env),
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )?;
            unify_template_vs_frozen(
                arena,
                pool,
                tid,
                *ts,
                tmpl_env,
                args,
                TypeRef::new(*asig, actual.env),
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }

        (
            TermData::ContextualClosure {
                context: tc,
                signature: ts,
            },
            TermData::Closure {
                environment: aenv,
                signature: asig,
            },
        ) => {
            let actx = pool.intern_term(tid, &TermKey::ClosureContextValue(&aenv));
            unify_template_vs_frozen(
                arena,
                pool,
                tid,
                *tc,
                tmpl_env,
                args,
                TypeRef::new(actx, actual.env),
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )?;
            unify_template_vs_frozen(
                arena,
                pool,
                tid,
                *ts,
                tmpl_env,
                args,
                TypeRef::new(*asig, actual.env),
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }

        (
            TermData::ErrorResult {
                errors: te,
                result: tr,
            },
            TermData::ErrorResult {
                errors: ae,
                result: ar,
            },
        ) if te.len() == ae.len() => {
            for (&t_err, &a_err) in te.iter().zip(ae.iter()) {
                unify_template_vs_frozen(
                    arena,
                    pool,
                    tid,
                    t_err,
                    tmpl_env,
                    args,
                    TypeRef::new(a_err, actual.env),
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            unify_template_vs_frozen(
                arena,
                pool,
                tid,
                *tr,
                tmpl_env,
                args,
                TypeRef::new(*ar, actual.env),
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }

        (
            TermData::Computation {
                effects: te,
                result: tr,
            },
            TermData::Computation {
                effects: ae,
                result: ar,
            },
        ) if te.len() == ae.len()
            && te.iter().zip(ae.iter()).all(|(a, b)| {
                a.decl == b.decl && a.layer == b.layer && a.args.len() == b.args.len()
            }) =>
        {
            for (op1, op2) in te.iter().zip(ae.iter()) {
                for (&ta, &aa) in op1.args.iter().zip(op2.args.iter()) {
                    unify_template_vs_frozen(
                        arena,
                        pool,
                        tid,
                        ta,
                        tmpl_env,
                        args,
                        TypeRef::new(aa, actual.env),
                        nesting,
                        depth + 1,
                        ptc,
                        opts,
                        budget,
                    )?;
                }
            }
            unify_template_vs_frozen(
                arena,
                pool,
                tid,
                *tr,
                tmpl_env,
                args,
                TypeRef::new(*ar, actual.env),
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }

        // Rigid on the actual side can still match a template if template freezes to the same rigid
        // or PTC proves equality once frozen.
        _ => {
            if nesting == 0 {
                let tmpl_infer = arena.instantiate(template, tmpl_env, args);
                if let Ok(frozen_tmpl) = freeze_type_ref(arena, pool, tid, tmpl_infer) {
                    return unify_frozen(
                        pool,
                        tid,
                        frozen_tmpl,
                        actual,
                        depth + 1,
                        ptc,
                        opts,
                        budget,
                    );
                }
            }
            Err(UnifyError::Mismatch {
                left: TypeRef::new(template, tmpl_env),
                right: actual,
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn unify_template_vs_template<'bump>(
    arena: &mut InferenceArena<'bump>,
    pool: &SemanticPool,
    tid: ThreadId,
    t1: TermId,
    e1: RuntimeEnvId,
    a1: &'bump [InferTermId],
    t2: TermId,
    e2: RuntimeEnvId,
    a2: &'bump [InferTermId],
    nesting: u32,
    depth: usize,
    ptc: &mut dyn PtcOracle,
    opts: UnifyOptions,
    budget: &mut Budget,
) -> Result<(), UnifyError> {
    budget.tick(depth)?;

    let d1 = pool.view(t1);
    let d2 = pool.view(t2);

    if let TermData::Bound {
        depth: b_depth,
        index,
        sort,
    } = d1
    {
        if b_depth == nesting {
            let lhs = *a1.get(index as usize).ok_or(UnifyError::MissingBoundArg {
                index,
                arity: a1.len(),
            })?;
            let rhs_sort = pool.sort(t2);
            if rhs_sort != sort {
                return Err(UnifyError::SortMismatch {
                    expected: sort,
                    found: rhs_sort,
                });
            }
            let shifted = if nesting == 0 {
                t2
            } else {
                if has_bound_below(pool, t2, nesting) {
                    return Err(UnifyError::EscapingBound {
                        depth: nesting,
                        index,
                    });
                }
                shift_bound(pool, tid, t2, -(nesting as i32), nesting)
            };
            let rhs = arena.instantiate(shifted, e2, a2);
            return unify_inner(arena, pool, tid, lhs, rhs, depth + 1, ptc, opts, budget);
        }
    }

    if let TermData::Bound {
        depth: b_depth,
        index,
        sort,
    } = d2
    {
        if b_depth == nesting {
            let rhs = *a2.get(index as usize).ok_or(UnifyError::MissingBoundArg {
                index,
                arity: a2.len(),
            })?;
            let lhs_sort = pool.sort(t1);
            if lhs_sort != sort {
                return Err(UnifyError::SortMismatch {
                    expected: sort,
                    found: lhs_sort,
                });
            }
            let shifted = if nesting == 0 {
                t1
            } else {
                if has_bound_below(pool, t1, nesting) {
                    return Err(UnifyError::EscapingBound {
                        depth: nesting,
                        index,
                    });
                }
                shift_bound(pool, tid, t1, -(nesting as i32), nesting)
            };
            let lhs = arena.instantiate(shifted, e1, a1);
            return unify_inner(arena, pool, tid, lhs, rhs, depth + 1, ptc, opts, budget);
        }
    }

    if !has_bound_at(pool, t1, nesting) {
        return unify_template_vs_frozen(
            arena,
            pool,
            tid,
            t2,
            e2,
            a2,
            TypeRef::new(t1, e1),
            nesting,
            depth + 1,
            ptc,
            opts,
            budget,
        );
    }
    if !has_bound_at(pool, t2, nesting) {
        return unify_template_vs_frozen(
            arena,
            pool,
            tid,
            t1,
            e1,
            a1,
            TypeRef::new(t2, e2),
            nesting,
            depth + 1,
            ptc,
            opts,
            budget,
        );
    }

    match (&d1, &d2) {
        (TermData::Optional(x), TermData::Optional(y))
        | (TermData::Pointer(x), TermData::Pointer(y))
        | (TermData::Lift(x), TermData::Lift(y))
        | (TermData::ComptimeFunction(x), TermData::ComptimeFunction(y))
        | (TermData::UnsafeFunction(x), TermData::UnsafeFunction(y))
        | (TermData::PureFunction(x), TermData::PureFunction(y)) => unify_template_vs_template(
            arena,
            pool,
            tid,
            *x,
            e1,
            a1,
            *y,
            e2,
            a2,
            nesting,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            TermData::AbiFunction {
                abi: abi1,
                variadic: v1,
                inner: x,
            },
            TermData::AbiFunction {
                abi: abi2,
                variadic: v2,
                inner: y,
            },
        ) if abi1 == abi2 && v1 == v2 => unify_template_vs_template(
            arena,
            pool,
            tid,
            *x,
            e1,
            a1,
            *y,
            e2,
            a2,
            nesting,
            depth + 1,
            ptc,
            opts,
            budget,
        ),

        (
            TermData::Nominal {
                decl: id1,
                args: s1,
            },
            TermData::Nominal {
                decl: id2,
                args: s2,
            },
        ) if id1 == id2 && s1.len() == s2.len() => {
            for (&x, &y) in s1.iter().zip(s2.iter()) {
                unify_template_vs_template(
                    arena,
                    pool,
                    tid,
                    x,
                    e1,
                    a1,
                    y,
                    e2,
                    a2,
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }

        (
            TermData::TraitObject {
                interface: id1,
                args: s1,
            },
            TermData::TraitObject {
                interface: id2,
                args: s2,
            },
        ) if id1 == id2 && s1.len() == s2.len() => {
            for (&x, &y) in s1.iter().zip(s2.iter()) {
                unify_template_vs_template(
                    arena,
                    pool,
                    tid,
                    x,
                    e1,
                    a1,
                    y,
                    e2,
                    a2,
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }

        (
            TermData::NormalForm {
                head: h1,
                sort: ns1,
                args: s1,
            },
            TermData::NormalForm {
                head: h2,
                sort: ns2,
                args: s2,
            },
        ) if h1 == h2
            && ns1 == ns2
            && s1.len() == s2.len()
            && opts.decompose_same_normal_form_head =>
        {
            for (&x, &y) in s1.iter().zip(s2.iter()) {
                unify_template_vs_template(
                    arena,
                    pool,
                    tid,
                    x,
                    e1,
                    a1,
                    y,
                    e2,
                    a2,
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }
        (
            TermData::NormalForm {
                head,
                sort: semantic_pool::Sort::Type,
                args: s1,
            },
            TermData::Primitive(semantic_pool::Primitive::BitVec(w)),
        ) if s1.len() == 1 && ptc.is_builtin_bitvec_head(*head) => {
            let w_term = intern_bitvec_width(pool, tid, *w);
            unify_template_vs_template(
                arena,
                pool,
                tid,
                s1[0],
                e1,
                a1,
                w_term,
                e2,
                a2,
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }
        (
            TermData::Primitive(semantic_pool::Primitive::BitVec(w)),
            TermData::NormalForm {
                head,
                sort: semantic_pool::Sort::Type,
                args: s2,
            },
        ) if s2.len() == 1 && ptc.is_builtin_bitvec_head(*head) => {
            let w_term = intern_bitvec_width(pool, tid, *w);
            unify_template_vs_template(
                arena,
                pool,
                tid,
                w_term,
                e1,
                a1,
                s2[0],
                e2,
                a2,
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }
        (TermData::NormalForm { .. }, _) | (_, TermData::NormalForm { .. }) => {
            Err(UnifyError::NormalFormMismatch {
                left: t1,
                right: t2,
            })
        }

        (TermData::Tuple(s1), TermData::Tuple(s2)) if s1.len() == s2.len() => {
            for (&x, &y) in s1.iter().zip(s2.iter()) {
                unify_template_vs_template(
                    arena,
                    pool,
                    tid,
                    x,
                    e1,
                    a1,
                    y,
                    e2,
                    a2,
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }

        (
            TermData::ValListConcat { ty: ty1, parts: s1 },
            TermData::ValListConcat { ty: ty2, parts: s2 },
        ) if s1.len() == s2.len() => {
            if *ty1 != TermId::ANY_TYPE && *ty2 != TermId::ANY_TYPE && ty1 != ty2 {
                unify_template_vs_template(
                    arena,
                    pool,
                    tid,
                    *ty1,
                    e1,
                    a1,
                    *ty2,
                    e2,
                    a2,
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            for (&x, &y) in s1.iter().zip(s2.iter()) {
                unify_template_vs_template(
                    arena,
                    pool,
                    tid,
                    x,
                    e1,
                    a1,
                    y,
                    e2,
                    a2,
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }

        (TermData::Record(f1), TermData::Record(f2))
            if f1.len() == f2.len()
                && f1.iter().zip(f2.iter()).all(|((n1, _), (n2, _))| n1 == n2) =>
        {
            for ((_, x), (_, y)) in f1.iter().zip(f2.iter()) {
                unify_template_vs_template(
                    arena,
                    pool,
                    tid,
                    *x,
                    e1,
                    a1,
                    *y,
                    e2,
                    a2,
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            Ok(())
        }

        (
            TermData::Function {
                params: p1,
                result: r1,
            },
            TermData::Function {
                params: p2,
                result: r2,
            },
        ) if p1.len() == p2.len() && p1.iter().zip(p2.iter()).all(|(a, b)| a.sort == b.sort) => {
            for (x, y) in p1.iter().zip(p2.iter()) {
                unify_template_vs_template(
                    arena,
                    pool,
                    tid,
                    x.ty,
                    e1,
                    a1,
                    y.ty,
                    e2,
                    a2,
                    nesting + 1,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            unify_template_vs_template(
                arena,
                pool,
                tid,
                *r1,
                e1,
                a1,
                *r2,
                e2,
                a2,
                nesting + 1,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }

        (
            TermData::ErrorResult {
                errors: er1,
                result: r1,
            },
            TermData::ErrorResult {
                errors: er2,
                result: r2,
            },
        ) if er1.len() == er2.len() => {
            for (&x, &y) in er1.iter().zip(er2.iter()) {
                unify_template_vs_template(
                    arena,
                    pool,
                    tid,
                    x,
                    e1,
                    a1,
                    y,
                    e2,
                    a2,
                    nesting,
                    depth + 1,
                    ptc,
                    opts,
                    budget,
                )?;
            }
            unify_template_vs_template(
                arena,
                pool,
                tid,
                *r1,
                e1,
                a1,
                *r2,
                e2,
                a2,
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }

        (
            TermData::Computation {
                effects: ef1,
                result: r1,
            },
            TermData::Computation {
                effects: ef2,
                result: r2,
            },
        ) if ef1.len() == ef2.len()
            && ef1.iter().zip(ef2.iter()).all(|(a, b)| {
                a.decl == b.decl && a.layer == b.layer && a.args.len() == b.args.len()
            }) =>
        {
            for (op1, op2) in ef1.iter().zip(ef2.iter()) {
                for (&x, &y) in op1.args.iter().zip(op2.args.iter()) {
                    unify_template_vs_template(
                        arena,
                        pool,
                        tid,
                        x,
                        e1,
                        a1,
                        y,
                        e2,
                        a2,
                        nesting,
                        depth + 1,
                        ptc,
                        opts,
                        budget,
                    )?;
                }
            }
            unify_template_vs_template(
                arena,
                pool,
                tid,
                *r1,
                e1,
                a1,
                *r2,
                e2,
                a2,
                nesting,
                depth + 1,
                ptc,
                opts,
                budget,
            )
        }

        _ => Err(UnifyError::Mismatch {
            left: TypeRef::new(t1, e1),
            right: TypeRef::new(t2, e2),
        }),
    }
}

// ── Term Bound Inspection Helpers ───────────────────────────────────────────

/// Collect all distinct `Bound { depth == target_depth, index }` indices reachable in `root`.
pub fn collect_bound_indices(
    pool: &SemanticPool,
    root: TermId,
    target_depth: u32,
) -> SmallVec<[u32; 8]> {
    let mut out = SmallVec::new();
    let mut stack: SmallVec<[(TermId, u32); 16]> = SmallVec::new();
    stack.push((root, target_depth));

    while let Some((term, depth)) = stack.pop() {
        if term.is_preinterned() {
            continue;
        }
        match pool.view(term) {
            TermData::Bound {
                depth: bd, index, ..
            } => {
                if bd == depth && !out.contains(&index) {
                    out.push(index);
                }
            }
            other => push_children(other, depth, &mut stack),
        }
    }
    out
}

/// Returns true if `root` contains any `Bound { depth == target_depth, .. }`.
pub fn has_bound_at(pool: &SemanticPool, root: TermId, target_depth: u32) -> bool {
    if root.is_preinterned() {
        return false;
    }
    let mut stack: SmallVec<[(TermId, u32); 16]> = SmallVec::new();
    stack.push((root, target_depth));
    while let Some((term, depth)) = stack.pop() {
        if term.is_preinterned() {
            continue;
        }
        match pool.view(term) {
            TermData::Bound { depth: bd, .. } if bd == depth => return true,
            other => push_children(other, depth, &mut stack),
        }
    }
    false
}

/// Returns true if `root` contains any `Bound { depth < cutoff, .. }` (relative to outer binders).
pub fn has_bound_below(pool: &SemanticPool, root: TermId, cutoff: u32) -> bool {
    if cutoff == 0 || root.is_preinterned() {
        return false;
    }
    let mut stack: SmallVec<[(TermId, u32); 16]> = SmallVec::new();
    stack.push((root, 0));
    while let Some((term, extra)) = stack.pop() {
        if term.is_preinterned() {
            continue;
        }
        match pool.view(term) {
            TermData::Bound { depth: bd, .. } => {
                if bd >= extra && (bd - extra) < cutoff {
                    return true;
                }
            }
            other => push_children(other, extra, &mut stack),
        }
    }
    false
}

/// Returns true if `root` mentions any rigid declaration parameter (`TermData::Rigid`).
pub fn contains_rigid(pool: &SemanticPool, root: TermId) -> Option<DeclId> {
    if root.is_preinterned() {
        return None;
    }
    let mut stack: SmallVec<[(TermId, u32); 16]> = SmallVec::new();
    stack.push((root, 0));
    while let Some((term, depth)) = stack.pop() {
        if term.is_preinterned() {
            continue;
        }
        match pool.view(term) {
            TermData::Rigid { decl, .. } => return Some(decl),
            other => push_children(other, depth, &mut stack),
        }
    }
    None
}

/// Returns true if `root` mentions a specific global runtime singleton (`GlobalRuntimeId`).
pub fn contains_global_runtime(pool: &SemanticPool, root: TermId, target: GlobalRuntimeId) -> bool {
    if root.is_preinterned() {
        return false;
    }
    let mut stack: SmallVec<[(TermId, u32); 16]> = SmallVec::new();
    stack.push((root, 0));
    while let Some((term, depth)) = stack.pop() {
        if term.is_preinterned() {
            continue;
        }
        match pool.view(term) {
            TermData::RuntimeGlobal(g) if g == target => return true,
            other => push_children(other, depth, &mut stack),
        }
    }
    false
}

fn has_any_hole(pool: &SemanticPool, root: TermId) -> bool {
    let mut stack: SmallVec<[(TermId, u32); 16]> = SmallVec::new();
    stack.push((root, 0));
    let mut visited = 0usize;
    while let Some((term, depth)) = stack.pop() {
        visited += 1;
        if visited > 4096 {
            return true;
        }
        match pool.view(term) {
            TermData::Hole { .. } => return true,
            other => push_children(other, depth, &mut stack),
        }
    }
    false
}

fn collect_runtime_hole_indices(
    pool: &SemanticPool,
    root: TermId,
    out: &mut SmallVec<[u16; 4]>,
    _depth: u32,
) {
    let mut stack: SmallVec<[(TermId, u32); 16]> = SmallVec::new();
    stack.push((root, 0));
    let mut visited = 0usize;
    while let Some((term, depth)) = stack.pop() {
        visited += 1;
        if visited > 4096 {
            out.clear();
            return;
        }
        match pool.view(term) {
            TermData::Hole {
                index,
                sort: Sort::Runtime,
            } => {
                if !out.contains(&index) {
                    out.push(index);
                }
            }
            other => push_children(other, depth, &mut stack),
        }
    }
}

pub(crate) fn push_children(data: TermData, depth: u32, stack: &mut SmallVec<[(TermId, u32); 16]>) {
    match data {
        TermData::Primitive(_)
        | TermData::DomainMarker(_)
        | TermData::Hole { .. }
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

        TermData::Optional(a)
        | TermData::Pointer(a)
        | TermData::Lift(a)
        | TermData::ComptimeFunction(a)
        | TermData::UnsafeFunction(a)
        | TermData::PureFunction(a)
        | TermData::AbiFunction { inner: a, .. }
        | TermData::NormalFormFunction { inner: a, .. }
        | TermData::RuntimeField { base: a, .. } => stack.push((a, depth)),

        TermData::Nominal { args, .. }
        | TermData::TraitObject { args, .. }
        | TermData::NormalForm { args, .. }
        | TermData::ClosureContextValue(args)
        | TermData::Tuple(args)
        | TermData::ValTuple(args)
        | TermData::ValFunction { args, .. }
        | TermData::ValClosureSnapshot { args, .. } => {
            for a in args {
                stack.push((a, depth));
            }
        }
        TermData::RefinedTrait { base, args, .. } => {
            stack.push((base, depth));
            for a in args {
                stack.push((a, depth));
            }
        }
        TermData::RefinedCallback { base, .. } => {
            stack.push((base, depth));
        }

        TermData::Function { params, result } => {
            for p in params {
                stack.push((p.ty, depth + 1));
            }
            stack.push((result, depth + 1));
        }

        TermData::TypeCore { holes, body } => {
            for h in holes {
                stack.push((h.ty, depth + 1));
            }
            stack.push((body, depth + 1));
        }

        TermData::ErrorResult { errors, result } => {
            for e in errors {
                stack.push((e, depth));
            }
            stack.push((result, depth));
        }

        TermData::DeferredErrorResult { errors, result } => {
            stack.push((errors, depth));
            stack.push((result, depth));
        }

        TermData::Computation { effects, result } => {
            for op in effects {
                for a in op.args {
                    stack.push((a, depth));
                }
            }
            stack.push((result, depth));
        }

        TermData::ContextualClosure { context, signature } => {
            stack.push((context, depth));
            stack.push((signature, depth));
        }

        TermData::Closure {
            environment,
            signature,
        } => {
            for e in environment {
                stack.push((e, depth));
            }
            stack.push((signature, depth));
        }

        TermData::Record(fields) | TermData::ValRecord(fields) => {
            for (_, ty) in fields {
                stack.push((ty, depth));
            }
        }

        TermData::FieldType { subject, field } => {
            stack.push((subject, depth));
            stack.push((field, depth));
        }

        TermData::VariantFieldType {
            subject,
            variant,
            field,
        } => {
            stack.push((subject, depth));
            stack.push((variant, depth));
            stack.push((field, depth));
        }

        TermData::AssociatedType { subject, args, .. }
        | TermData::AssociatedValue { subject, args, .. } => {
            stack.push((subject, depth));
            for a in args {
                stack.push((a, depth));
            }
        }

        TermData::AssociatedTypeCall {
            subject,
            args,
            call_args,
            ..
        } => {
            stack.push((subject, depth));
            for a in args {
                stack.push((a, depth));
            }
            for a in call_args {
                stack.push((a, depth));
            }
        }

        TermData::ComptimeCall {
            ty,
            type_args,
            args,
            ..
        } => {
            stack.push((ty, depth));
            for a in type_args {
                stack.push((a, depth));
            }
            for a in args {
                stack.push((a, depth));
            }
        }

        TermData::CodeExpr { context, result } => {
            for (_, t) in context {
                stack.push((t, depth));
            }
            stack.push((result, depth));
        }

        TermData::CodePattern { subject, context } => {
            stack.push((subject, depth));
            for (_, t) in context {
                stack.push((t, depth));
            }
        }

        TermData::ValNominal { ty, fields, .. } => {
            stack.push((ty, depth));
            for f in fields {
                stack.push((f, depth));
            }
        }

        TermData::ValListConcat { ty, parts } => {
            stack.push((ty, depth));
            for p in parts {
                stack.push((p, depth));
            }
        }

        TermData::ValOptional { ty, value } => {
            stack.push((ty, depth));
            if let Some(v) = value {
                stack.push((v, depth));
            }
        }

        TermData::ValError { ty, label, value } => {
            stack.push((ty, depth));
            if let Some(l) = label {
                stack.push((l, depth));
            }
            stack.push((value, depth));
        }

        TermData::ValMethod {
            subject,
            interface_args,
            method_args,
            ..
        } => {
            stack.push((subject, depth));
            for a in interface_args {
                stack.push((a, depth));
            }
            for a in method_args {
                stack.push((a, depth));
            }
        }

        TermData::ValClosure { ty, captures, .. } => {
            stack.push((ty, depth));
            for c in captures {
                stack.push((c, depth));
            }
        }
        TermData::ValBuiltinAttr { payload, .. } => {
            stack.push((payload, depth));
        }
    }
}

#[inline]
fn intern_bitvec_width(pool: &SemanticPool, tid: ThreadId, w: u32) -> TermId {
    if let Ok(small) = i32::try_from(w) {
        pool.intern_term(tid, &semantic_pool::TermKey::ValIntI32(small))
    } else {
        pool.intern_term(
            tid,
            &semantic_pool::TermKey::ValIntBig {
                negative: false,
                limbs: &[w],
            },
        )
    }
}
