//! Termination dependencies after dispatch and drop glue have concrete targets.

use fcu::{DeclId, Fcu, PurityTier, StackBoundKind, TermId, VerifyFlags};
use rustc_hash::FxHashMap;

use crate::inline_effects::visit_inst_children;
use crate::mono::{MonoKey, RuntimeEnvShapeId, mangle_drop_glue_symbol};
use crate::unit::{IirInstView, IirUnit};

pub(crate) type Instance = (DeclId, smallvec::SmallVec<[TermId; 8]>, RuntimeEnvShapeId);

pub(crate) fn instance(fcu: &Fcu, key: MonoKey) -> Instance {
    (key.decl, fcu.pool.term_slice(key.type_args), key.env_shape)
}

struct ConcreteCalls;

/// Frozen read-only call graph and unit symbol lookup tables built once over `all_units`
/// and shared across all parallel CGU emitter workers (eliminates O(M * U) per-CGU rebuilds).
pub struct FrozenCodegenIndex<'a> {
    pub(crate) by_key: FxHashMap<Instance, usize>,
    pub(crate) units: &'a [IirUnit],
    pub(crate) fcu: &'a Fcu,
    pub(crate) volatile: crate::volatile::VolatileBodies,
    pub(crate) reaches_cycle: Vec<bool>,
    pub(crate) safety: Vec<Option<crate::emit_safety::Safety>>,
}

impl<'a> FrozenCodegenIndex<'a> {
    /// Build the frozen read-only index over all concrete `units`.
    pub fn build(fcu: &'a Fcu, units: &'a [IirUnit]) -> Self {
        Self::from_roots(fcu, units, 0..units.len())
    }

    /// Analyze only the modules being emitted and their transitive targets.
    /// Keep every definition in the lookup tables, including disk cache hits.
    pub fn for_cgus<'c>(
        fcu: &'a Fcu,
        units: &'a [IirUnit],
        cgus: impl IntoIterator<Item = &'c crate::CguDescriptor>,
    ) -> Self {
        let roots = cgus
            .into_iter()
            .flat_map(|cgu| cgu.unit_indices.iter().chain(&cgu.inline_imports).copied())
            .collect::<Vec<_>>();
        Self::from_roots(fcu, units, roots.iter().copied())
    }

    fn from_roots(
        fcu: &'a Fcu,
        units: &'a [IirUnit],
        roots: impl Iterator<Item = usize> + Clone,
    ) -> Self {
        let (by_key, by_symbol, reaches_cycle) =
            ConcreteCalls::build_tables(fcu, units, roots.clone());
        let mut safety =
            crate::emit_safety::analyze(fcu, units, &by_key, &by_symbol, roots.clone());
        // A lifted body's effects can be reachable through an edge that
        // termination analysis intentionally skips. Only requested roots
        // have complete information from both analyses.
        let volatile =
            crate::volatile::VolatileBodies::collect(fcu, roots.clone().map(|i| &units[i]));
        let mut requested = vec![false; units.len()];
        for idx in roots {
            requested[idx] = true;
        }
        for (entry, included) in safety.iter_mut().zip(requested) {
            if !included {
                *entry = None;
            }
        }
        Self {
            by_key,
            fcu,
            units,
            reaches_cycle,
            safety,
            volatile,
        }
    }
}

impl ConcreteCalls {
    /// Follow only instructions reachable from the supplied entry points.
    /// A reference to a function or the body of a lifted closure does not
    /// execute that function. Capture initializers do execute here.
    fn build_tables<'a>(
        fcu: &Fcu,
        units: &'a [IirUnit],
        roots: impl IntoIterator<Item = usize>,
    ) -> (
        FxHashMap<Instance, usize>,
        FxHashMap<&'a str, usize>,
        Vec<bool>,
    ) {
        let by_key: FxHashMap<_, _> = units
            .iter()
            .enumerate()
            .map(|(i, u)| (instance(fcu, u.key), i))
            .collect();
        // Synthetic glue uses a session-local declaration number. Match the
        // same physical symbol as the emitter, including the environment ABI.
        let by_symbol: FxHashMap<_, _> = units
            .iter()
            .enumerate()
            .map(|(i, u)| (u.symbol.as_str(), i))
            .collect();
        let mut pending: Vec<_> = roots.into_iter().collect();
        let mut seen = vec![false; units.len()];
        let mut callers = vec![Vec::new(); units.len()];
        let mut degree = vec![0usize; units.len()];
        while let Some(i) = pending.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            let unit = &units[i];
            let mut work = vec![unit.root];
            let mut visited = vec![false; unit.ops.len()];
            while let Some(id) = work.pop() {
                if id.index() >= visited.len() || std::mem::replace(&mut visited[id.index()], true)
                {
                    continue;
                }
                let Some(view) = unit.inst_view(id) else {
                    continue;
                };
                let target = match &view {
                    IirInstView::CallDirect {
                        callee_idx,
                        callsite_behavior_idx,
                        ..
                    } => unit
                        .callees
                        .get(*callee_idx as usize)
                        .and_then(|k| by_key.get(&instance(fcu, *k)))
                        .copied()
                        // A newly resolved self edge (e.g. via trait dispatch)
                        // has no proof, even if the generic summary was P5.
                        .filter(|&j| {
                            j != i
                                || !callsite_behavior_idx
                                    .and_then(|k| unit.callsite_behaviors.get(k as usize))
                                    .is_some_and(|site| {
                                        site.flags.0 & fcu::summary::CALLSITE_PROVEN_SELF_DECREASE
                                            != 0
                                    })
                        }),
                    IirInstView::DropCall { drop_glue_idx, .. }
                    | IirInstView::DropCallPtr { drop_glue_idx, .. } => unit
                        .drop_glues
                        .get(*drop_glue_idx as usize)
                        .and_then(|root| by_symbol.get(mangle_drop_glue_symbol(fcu, root).as_str()))
                        .copied(),
                    IirInstView::Closure { captures, .. } => {
                        work.extend(captures.iter().map(|cap| cap.initializer));
                        continue;
                    }
                    _ => None,
                };
                if let Some(j) = target {
                    callers[j].push(i);
                    degree[i] += 1;
                    pending.push(j);
                }
                visit_inst_children(&view, &mut |child| work.push(child));
            }
        }

        // Repeatedly remove sinks. Exactly the cycles and their transitive
        // callers remain, including callers in other code generation units.
        pending.extend((0..units.len()).filter(|&i| degree[i] == 0 && seen[i]));
        while let Some(j) = pending.pop() {
            for &i in &callers[j] {
                degree[i] -= 1;
                if degree[i] == 0 {
                    pending.push(i);
                }
            }
        }
        (
            by_key,
            by_symbol,
            degree.into_iter().map(|n| n != 0).collect(),
        )
    }
}

/// Reconcile generic proofs with the actual callees before caching or optimizing.
/// Return declarations whose explicit P5 obligations cannot be discharged.
pub fn reconcile_concrete_termination(fcu: &Fcu, units: &mut [IirUnit]) -> Vec<DeclId> {
    let (_, _, reaches_cycle) = ConcreteCalls::build_tables(fcu, units, 0..units.len());
    let mut failed = Vec::new();
    for (unit, cyclic) in units.iter_mut().zip(reaches_cycle) {
        if !cyclic {
            continue;
        }
        let decl = unit.key.decl;
        if decl.0 < fcu.decls.decl_count()
            && fcu
                .decls
                .sigs
                .get(decl.0)
                .and_then(|s| s.attrs.declared_purity_tier())
                == Some(PurityTier::P5)
        {
            failed.push(decl);
        }
        let b = &mut unit.behavior;
        b.flags = b.flags.without(VerifyFlags::TERMINATES);
        if b.purity_tier == PurityTier::P5 {
            b.purity_tier = PurityTier::P4;
        }
        b.stack_bytes = 0;
        b.stack_bound_kind = StackBoundKind::Unbounded;
        unit.recompute_hashes(fcu);
    }
    failed.sort_unstable();
    failed.dedup();
    failed
}
