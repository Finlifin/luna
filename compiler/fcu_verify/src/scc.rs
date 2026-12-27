//! Local Tarjan SCC discovery over module-local private callees and bounded monotone
//! Kleene fixed-point iteration (`04-downstream-no-package.md` §2.3).
//!
//! Strictly triggered ONLY for mutually recursive or self-recursive same-module `Private`
//! functions; `Public` / `CaseDef` / `TraitMethod` / cross-module callees short-circuit to
//! their declared `DeclSig` / `ContractData` and NEVER participate in an SCC.

use std::sync::Arc;

use body_ir::{BodyIr, BodyIrRef};
use fcu::{
    AnalUnit, BodyIrHandle, ContractBoundary, DeclFlags, DeclId, DiagId, FileId, FnSummaryId,
    ModuleId, PerThread, PurityTier, StackBoundKind, TermId, VerifyFlags, VerifyKey,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::affine_cleanup::verify_affine_and_cleanup;
use crate::codec::{FootprintEntry, FootprintKind, FootprintRootKind, Projection, SummaryDraft};
use crate::driver::{DynVerifyExecutor, ensure_fn_verify_or_diag, verify_body_with_oracle};
use crate::flow_behavior::verify_flow_and_certify_summary;
use crate::memory_effects::verify_memory_effects;
use crate::provider::{
    CalleeContractView, CalleeOracle, VerifyBodyProvider, collect_direct_callees,
    nominal_drop_method, resolve_body_contract_header,
};

/// Canonical cyclic same-module private SCC discovered by Tarjan's algorithm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateScc {
    /// Deterministically smallest `DeclId` in `members` — elected SCC coordinator.
    pub leader: DeclId,
    /// All members sorted in ascending canonical `DeclId` order.
    pub members: Vec<DeclId>,
    /// Shared module owning all private members of this SCC.
    pub module: ModuleId,
}

impl std::fmt::Display for PrivateScc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(private-scc :leader {} :module {} :members {})",
            self.leader.0,
            self.module.0,
            self.members.len()
        )
    }
}

/// Discovery must not demand FnVerify for a member of the very component
/// being built. Run the regular move analysis with interface-only calls.
/// Its cleanup roots include temporaries, overwrites and early exits, but
/// exclude values already transferred to the caller.
struct CleanupDependencies<'a> {
    provider: &'a dyn VerifyBodyProvider,
    methods: Vec<DeclId>,
}

impl CalleeOracle for CleanupDependencies<'_> {
    fn resolve_callee(
        &mut self,
        pt: &mut PerThread<'_>,
        _module: ModuleId,
        decl: DeclId,
    ) -> Result<CalleeContractView, DiagId> {
        let meta = self.provider.resolve_meta(pt.fcu, decl);
        let sig = self.provider.resolve_decl_sig(pt, decl);
        let contract = self.provider.resolve_contract(pt, decl);
        Ok(CalleeContractView::from_interface_signature(
            pt.fcu, meta, sig, contract,
        ))
    }

    fn resolve_drop_glue(
        &mut self,
        pt: &mut PerThread<'_>,
        ty: TermId,
    ) -> Result<CalleeContractView, DiagId> {
        if let Some(method) = nominal_drop_method(pt.fcu, ty, &[], &[]) {
            self.methods.push(method);
            return self.resolve_callee(pt, ModuleId(0), method);
        }
        Ok(CalleeContractView::from_interface_signature(
            pt.fcu, None, None, None,
        ))
    }

    fn suppress_diagnostics(&self) -> bool {
        true
    }

    fn is_in_cyclic_scc(&self) -> bool {
        false
    }
}

#[derive(Default)]
struct CycleEdges {
    direct: Vec<DeclId>,
    cleanup: Vec<DeclId>,
}

impl CycleEdges {
    fn from_body(
        pt: &mut PerThread<'_>,
        body: BodyIrRef<'_>,
        provider: &dyn VerifyBodyProvider,
    ) -> Self {
        let mut edges = Self {
            direct: collect_direct_callees(body),
            cleanup: Vec::new(),
        };
        if pt.fcu.protocols.drop_trait.is_none()
            || body.root.is_none()
            || body.header.phase() != Some(body_ir::FunctionPhase::Runtime)
            || body.header.safety() == Some(body_ir::SafetyLevel::Spec)
        {
            return edges;
        }
        let decl = body.header.decl;
        if let Some(&sid) = pt.fcu.decls.verify_summaries.get(decl.0)
            && let Some(summary) = pt.fcu.summaries.get(sid)
        {
            edges.cleanup = Self::published_cleanup(pt, summary);
            return edges;
        }
        // Scalar-only code cannot schedule nominal cleanup. Keep effectful
        // bodies in the analysis because a direct-passing slot may own a value.
        if !body.header.flags.contains(body_ir::BodyFlags::HAS_EFFECTS)
            && body
                .locals
                .iter()
                .map(|local| local.ty.core)
                .chain(body.tys.cores.iter().copied())
                .all(|ty| {
                    matches!(
                        pt.fcu.pool.view(ty),
                        semantic_pool::TermData::Primitive(_) | semantic_pool::TermData::Pointer(_)
                    )
                })
        {
            return edges;
        }
        let mut deps = CleanupDependencies {
            provider,
            methods: Vec::new(),
        };
        let unit = AnalUnit::fn_verify(VerifyKey::Decl(decl));
        let file = provider
            .resolve_meta(pt.fcu, decl)
            .map_or(FileId(0), |m| m.file);
        verify_affine_and_cleanup(pt, unit, file, body, provider, &mut deps);
        edges.cleanup = deps.methods;
        edges
    }

    fn published_cleanup(pt: &PerThread<'_>, summary: &fcu::FnVerificationSummary) -> Vec<DeclId> {
        crate::codec::decode_cleanup_plan(pt.fcu.summaries.extra_slice(summary.cleanup_sites))
            .drop_glue_roots
            .into_iter()
            .filter_map(|ty| crate::provider::cleanup_summary_types(pt, ty))
            .flatten()
            .filter_map(|ty| nominal_drop_method(pt.fcu, ty, &[], &[]))
            .collect()
    }

    fn targets(self) -> impl Iterator<Item = DeclId> {
        self.direct.into_iter().chain(self.cleanup)
    }
}

/// Discover whether `root` belongs to a cyclic same-module `Private` SCC (either `|SCC| >= 2`
/// or a self-recursive private function `root -> root`).
///
/// Returns `None` for non-private declarations and acyclic private functions (zero iteration!).
pub fn discover_private_scc(
    pt: &mut PerThread<'_>,
    root: DeclId,
    provider: &dyn VerifyBodyProvider,
) -> Option<PrivateScc> {
    let root_meta = provider.resolve_meta(pt.fcu, root)?;
    if root_meta.boundary != ContractBoundary::Private {
        return None;
    }
    let module = root_meta.module;

    // Collect adjacency lists for unfinished same-module private functions reachable from `root`.
    let mut adj: FxHashMap<DeclId, Vec<DeclId>> = FxHashMap::default();
    let mut stack = vec![root];
    let mut seen = FxHashSet::default();
    seen.insert(root);

    while let Some(u) = stack.pop() {
        // Already-verified functions cannot belong to an unfinished SCC with `root`.
        if u != root && pt.fcu.decls.verify_summaries.get(u.0).is_some() {
            continue;
        }
        let body = match provider.body_for(pt, VerifyKey::Decl(u)) {
            Ok(Some(b)) => b,
            _ => {
                // Body may have just been dropped after a racing SCC leader published its summary.
                continue;
            }
        };
        let direct = CycleEdges::from_body(pt, (*body).as_ref(), provider).targets();
        let mut priv_edges = Vec::new();
        for callee in direct {
            if let Some(cmeta) = provider.resolve_meta(pt.fcu, callee) {
                if cmeta.boundary == ContractBoundary::Private
                    && cmeta.module == module
                    && crate::provider::overridable_trait_impl_method_target(
                        pt.fcu,
                        callee,
                        Some(cmeta),
                    )
                    .is_none()
                {
                    // Only follow edges to unfinished private helpers (or back to `root`).
                    if callee == root || pt.fcu.decls.verify_summaries.get(callee.0).is_none() {
                        priv_edges.push(callee);
                        if seen.insert(callee) {
                            stack.push(callee);
                        }
                    }
                }
            }
        }
        adj.insert(u, priv_edges);
    }

    // Run iterative Tarjan's SCC over the discovered subgraph starting from `root`
    // (explicit call stack avoids host stack overflow on deep linear call chains).
    let mut next_index: u32 = 0;
    let mut indices: FxHashMap<DeclId, u32> = FxHashMap::default();
    let mut lowlink: FxHashMap<DeclId, u32> = FxHashMap::default();
    let mut on_stack: FxHashSet<DeclId> = FxHashSet::default();
    let mut tarjan_stack: Vec<DeclId> = Vec::new();
    let mut root_scc: Option<Vec<DeclId>> = None;

    struct Frame {
        v: DeclId,
        next_edge: usize,
    }

    indices.insert(root, next_index);
    lowlink.insert(root, next_index);
    next_index += 1;
    tarjan_stack.push(root);
    on_stack.insert(root);
    let mut call_stack = vec![Frame {
        v: root,
        next_edge: 0,
    }];

    while let Some(frame) = call_stack.last_mut() {
        let v = frame.v;
        let neighbors = adj.get(&v).map(Vec::as_slice).unwrap_or(&[]);
        if frame.next_edge < neighbors.len() {
            let w = neighbors[frame.next_edge];
            frame.next_edge += 1;
            if !indices.contains_key(&w) {
                let idx = next_index;
                next_index += 1;
                indices.insert(w, idx);
                lowlink.insert(w, idx);
                tarjan_stack.push(w);
                on_stack.insert(w);
                call_stack.push(Frame { v: w, next_edge: 0 });
            } else if on_stack.contains(&w) {
                let iw = indices[&w];
                if let Some(lv) = lowlink.get_mut(&v)
                    && iw < *lv
                {
                    *lv = iw;
                }
            }
        } else {
            let finished = call_stack.pop();
            let Some(finished) = finished else {
                break;
            };
            let v = finished.v;
            let lv = lowlink.get(&v).copied().unwrap_or(0);
            if let Some(parent) = call_stack.last()
                && let Some(lp) = lowlink.get_mut(&parent.v)
                && lv < *lp
            {
                *lp = lv;
            }
            if lv == indices.get(&v).copied().unwrap_or(u32::MAX) {
                let mut comp = Vec::new();
                while let Some(w) = tarjan_stack.pop() {
                    on_stack.remove(&w);
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                if comp.contains(&root) {
                    root_scc = Some(comp);
                }
            }
        }
    }

    let mut members = root_scc?;
    members.sort_unstable();
    members.dedup();

    let is_cyclic = members.len() > 1 || adj.get(&root).is_some_and(|edges| edges.contains(&root));
    if !is_cyclic {
        return None;
    }

    Some(PrivateScc {
        leader: members[0],
        members,
        module,
    })
}

/// Include both explicit calls and cleanup roots even after streaming body release.
fn callees_for_cycle_check(
    pt: &mut PerThread<'_>,
    decl: DeclId,
    provider: &dyn VerifyBodyProvider,
) -> CycleEdges {
    if let Ok(Some(body)) = provider.body_for(pt, VerifyKey::Decl(decl)) {
        return CycleEdges::from_body(pt, (*body).as_ref(), provider);
    }
    if let Some(&sid) = pt.fcu.decls.verify_summaries.get(decl.0)
        && !sid.is_none()
        && let Some(sum) = pt.fcu.summaries.get(sid)
    {
        let direct = crate::codec::decode_callsite_behaviors(
            pt.fcu.summaries.extra_slice(sum.callsite_behaviors),
        )
        .into_iter()
        .filter(|e| e.target_id != u32::MAX)
        .map(|e| DeclId(e.target_id))
        .collect();
        return CycleEdges {
            direct,
            cleanup: CycleEdges::published_cleanup(pt, sum),
        };
    }
    CycleEdges::default()
}

/// Issue 0086: discover whether `root` participates in ANY same-package mutual recursion cycle
/// (`root -> w -> ... -> root` with `w != root`), regardless of `Public`/`Private` visibility
/// or sibling module boundaries within the same package.
///
/// Cross-package dependencies form a strict DAG, so mutual recursion can ONLY exist within a
/// single package. Keeping `Public` / cross-module memory/contract summaries isolated while
/// enforcing same-package call-graph acyclicity prevents circular `^attrs.purity.p5` /
/// `TERMINATES` / `StackBoundKind::Bounded` certification across `pub` ↔ `pub` and
/// `pub` ↔ `private` cycles.
pub fn discover_same_pkg_mutual_cycle(
    pt: &mut PerThread<'_>,
    root: DeclId,
    provider: &dyn VerifyBodyProvider,
) -> bool {
    let Some(root_meta) = provider.resolve_meta(pt.fcu, root) else {
        return false;
    };
    let root_pkg = root_meta.pkg;

    let mut stack: Vec<DeclId> = Vec::new();
    let mut visited: FxHashSet<DeclId> = FxHashSet::default();
    let edges = callees_for_cycle_check(pt, root, provider);
    // A destructor that drops another value of its own type recurs via
    // implicit glue. Direct-call decreases proofs cannot justify this edge.
    if edges.cleanup.contains(&root) {
        return true;
    }
    for callee in edges.targets() {
        if callee == root {
            // Direct self-recursion is handled separately by `flow_behavior`'s `decreases` prover.
            continue;
        }
        if provider
            .resolve_meta(pt.fcu, callee)
            .is_some_and(|m| m.pkg == root_pkg)
            && visited.insert(callee)
        {
            stack.push(callee);
        }
    }

    while let Some(u) = stack.pop() {
        for callee in callees_for_cycle_check(pt, u, provider).targets() {
            if callee == root {
                return true;
            }
            if provider
                .resolve_meta(pt.fcu, callee)
                .is_some_and(|m| m.pkg == root_pkg)
                && visited.insert(callee)
            {
                stack.push(callee);
            }
        }
    }
    false
}

/// Oracle used during Kleene fixed-point iteration and final diagnostic pass over a cyclic SCC.
struct SccOracle<'a> {
    scc_table: &'a FxHashMap<DeclId, SummaryDraft>,
    provider: &'a dyn VerifyBodyProvider,
    suppress_diags: bool,
    is_mutual: bool,
}

impl CalleeOracle for SccOracle<'_> {
    fn resolve_callee(
        &mut self,
        pt: &mut PerThread<'_>,
        caller_module: ModuleId,
        callee: DeclId,
    ) -> Result<CalleeContractView, DiagId> {
        // 0. Issue 0120: never inline an overridable generic/blanket trait impl's private body
        //    summary (even if it appears inside a local SCC); resolve `callee`'s interface
        //    signature reconciled against the trait declaration's behavioral contract.
        let meta = self.provider.resolve_meta(pt.fcu, callee);
        if let Some(interface_decl) =
            crate::provider::overridable_trait_impl_method_target(pt.fcu, callee, meta)
        {
            let sig = self.provider.resolve_decl_sig(pt, callee);
            let contract = self.provider.resolve_contract(pt, callee);
            let mut view =
                CalleeContractView::from_interface_signature(pt.fcu, meta, sig, contract);
            if interface_decl != callee {
                let iface_meta = self.provider.resolve_meta(pt.fcu, interface_decl);
                let iface_sig = self.provider.resolve_decl_sig(pt, interface_decl);
                let iface_contract = self.provider.resolve_contract(pt, interface_decl);
                let iface_view = CalleeContractView::from_interface_signature(
                    pt.fcu,
                    iface_meta,
                    iface_sig,
                    iface_contract,
                );
                crate::provider::reconcile_overridable_trait_contract(&mut view, &iface_view);
            }
            return Ok(view);
        }

        // 1. Inside the active SCC: read current monotone lattice draft (zero blocking!).
        if let Some(draft) = self.scc_table.get(&callee) {
            return Ok(CalleeContractView::from_draft(draft));
        }

        // 2. Check visibility & module boundary.
        let is_same_module_private = meta
            .is_some_and(|m| m.boundary == ContractBoundary::Private && m.module == caller_module);
        if !is_same_module_private {
            // Public / CaseDef / TraitMethod / cross-module: strictly interface signature ONLY!
            let sig = self.provider.resolve_decl_sig(pt, callee);
            let contract = self.provider.resolve_contract(pt, callee);
            let mut view =
                CalleeContractView::from_interface_signature(pt.fcu, meta, sig, contract);
            // Issue 0086: never trust a cyclic same-package `pub` callee's declared P5 termination.
            if view.flags.contains(VerifyFlags::TERMINATES)
                && discover_same_pkg_mutual_cycle(pt, callee, self.provider)
            {
                view.flags = VerifyFlags(view.flags.0 & !VerifyFlags::TERMINATES);
                view.stack_bound_kind = StackBoundKind::Unbounded;
            }
            return Ok(view);
        }

        // 3. Same-module private callee outside this SCC (strictly lower in SCC DAG):
        //    demand via single-flight `ensure_fn_verify`.
        let summary_id = ensure_fn_verify_or_diag(pt, VerifyKey::Decl(callee), self.provider)?;
        let Some(summary) = pt.fcu.summaries.get(summary_id) else {
            return Err(pt.fcu.diags.emit(
                pt.active_unit,
                FileId(0),
                fcu::SourceSpan::DUMMY,
                fcu::Severity::Error,
                Some(crate::codec::diag_code::BUDGET_EXCEEDED),
                "missing published summary for private callee",
            ));
        };
        Ok(CalleeContractView::from_published(pt.fcu, summary))
    }

    fn resolve_concrete_trait_impl_callee(
        &mut self,
        pt: &mut PerThread<'_>,
        _caller_module: ModuleId,
        callee: DeclId,
    ) -> Result<CalleeContractView, DiagId> {
        let meta = self.provider.resolve_meta(pt.fcu, callee);
        let sig = self.provider.resolve_decl_sig(pt, callee);
        let contract = self.provider.resolve_contract(pt, callee);
        let mut view = CalleeContractView::from_interface_signature(pt.fcu, meta, sig, contract);
        if view.flags.contains(VerifyFlags::TERMINATES)
            && discover_same_pkg_mutual_cycle(pt, callee, self.provider)
        {
            view.flags = VerifyFlags(view.flags.0 & !VerifyFlags::TERMINATES);
            view.stack_bound_kind = StackBoundKind::Unbounded;
        }
        Ok(view)
    }

    fn resolve_drop_glue(
        &mut self,
        pt: &mut PerThread<'_>,
        ty: TermId,
    ) -> Result<CalleeContractView, DiagId> {
        if let Some(method) = nominal_drop_method(pt.fcu, ty, &[], &[])
            && let Some(draft) = self.scc_table.get(&method)
        {
            return Ok(CalleeContractView::from_draft(draft));
        }
        let summary_id = ensure_fn_verify_or_diag(pt, VerifyKey::DropGlue(ty), self.provider)?;
        let Some(summary) = pt.fcu.summaries.get(summary_id) else {
            return Err(pt.fcu.diags.emit(
                pt.active_unit,
                FileId(0),
                fcu::SourceSpan::DUMMY,
                fcu::Severity::Error,
                Some(crate::codec::diag_code::BUDGET_EXCEEDED),
                "missing published summary for drop glue",
            ));
        };
        Ok(CalleeContractView::from_published(pt.fcu, summary))
    }

    fn suppress_diagnostics(&self) -> bool {
        self.suppress_diags
    }

    fn is_in_cyclic_scc(&self) -> bool {
        true
    }

    fn is_mutual_cyclic_scc(&self) -> bool {
        self.is_mutual
    }
}

/// Recursive substitutions can grow an unbounded language of field paths.
/// Once a recursive access set keeps growing beyond the precision budget,
/// use its first field as a conservative prefix. Keep the access flavor:
/// in particular a dereference must never turn into a by-value receiver read.
/// Interior kills stay interior. Do not manufacture an allocation-only kill
/// by truncating a path onto a declared allocation guarantee. Connect targets,
/// direct kills and moves require exact identity.
#[derive(Default)]
struct RecursiveAccesses {
    allocation_paths: FxHashSet<(u32, u32)>,
    widened: FxHashSet<(FootprintKind, FootprintRootKind, u32)>,
}

impl RecursiveAccesses {
    const PATH_LIMIT: usize = 256;

    fn apply(&self, entries: &mut Vec<FootprintEntry>) {
        if self.widened.is_empty() {
            return;
        }
        let mut changed = false;
        for fp in entries.iter_mut() {
            if !self.widened.contains(&(fp.kind, fp.root_kind, fp.slot)) {
                continue;
            }
            let path = &fp.field_or_target;
            if fp.kind == FootprintKind::Kill {
                let Projection::InteriorPath(parts) = path else {
                    continue;
                };
                if parts.len() <= 1 || self.allocation_paths.contains(&(fp.slot, parts[0])) {
                    continue;
                }
            }
            let parent = match path {
                Projection::Path(v) if v.len() > 1 => Projection::Field(v[0]),
                Projection::InteriorPath(v) if v.len() > 1 => Projection::interior_fields(&v[..1]),
                Projection::DerefPath(v) if v.len() > 1 => Projection::deref_fields(&v[..1]),
                _ => continue,
            };
            debug_assert!(parent.covers(path));
            fp.field_or_target = parent;
            changed = true;
        }
        if changed {
            entries.sort_unstable();
            entries.dedup();
        }
    }

    fn join(&mut self, cur: &mut SummaryDraft, mut next: SummaryDraft) -> bool {
        self.apply(&mut next.footprint);
        let before = cur.footprint.len();
        let changed = cur.join_monotone(&next);
        if cur.footprint.len() > before && cur.footprint.len() > Self::PATH_LIMIT {
            // The first round is the non-recursive seed. Do not widen a
            // large finite footprint merely because its function recurses.
            if before != 0 {
                let mut counts = FxHashMap::default();
                for fp in &cur.footprint {
                    if matches!(fp.kind, FootprintKind::Read | FootprintKind::Write)
                        || (fp.kind == FootprintKind::Kill && fp.field_or_target.is_interior())
                    {
                        let key = (fp.kind, fp.root_kind, fp.slot);
                        let count = counts.entry(key).or_insert(0usize);
                        *count += 1;
                        if *count > Self::PATH_LIMIT {
                            self.widened.insert(key);
                        }
                    }
                }
                self.apply(&mut cur.footprint);
            }
        }
        changed
    }
}

/// Execute the bounded monotone Kleene fixed-point for `scc` (called ONLY by the deterministic
/// elected leader `scc.leader = min(members)`), then atomically publish all SCC member summaries
/// into `Fcu::summaries` and `Fcu::decls.verify_summaries`, and drop opaque bodies in `check_mode`.
pub fn run_scc_kleene_fixpoint(
    pt: &mut PerThread<'_>,
    scc: &PrivateScc,
    provider: &dyn VerifyBodyProvider,
) -> Result<FnSummaryId, DiagId> {
    let options = provider.options();
    let max_rounds = options.max_scc_rounds.max(1);
    let is_mutual = scc.members.len() > 1
        || scc
            .members
            .iter()
            .any(|&m| discover_same_pkg_mutual_cycle(pt, m, provider));

    // 1. Pin all SCC member bodies (`Arc<BodyIr>`) and initialize every member to lattice bottom `⊥`.
    let mut bodies: FxHashMap<DeclId, Arc<BodyIr>> = FxHashMap::default();
    let mut scc_table: FxHashMap<DeclId, SummaryDraft> = FxHashMap::default();

    for &decl in &scc.members {
        let Some(body) = provider.body_for(pt, VerifyKey::Decl(decl))? else {
            // If another race already published it, use it; otherwise conservative bottom.
            if let Some(&existing) = pt.fcu.decls.verify_summaries.get(decl.0) {
                if let Some(s) = pt.fcu.summaries.get(existing) {
                    scc_table.insert(decl, SummaryDraft::from_published(pt.fcu, s));
                    continue;
                }
            }
            scc_table.insert(
                decl,
                SummaryDraft::scc_bottom_for_scc(
                    ContractBoundary::Private,
                    fcu::SafetyLevel::Safe,
                    is_mutual,
                ),
            );
            continue;
        };
        let meta = provider.resolve_meta(pt.fcu, decl);
        let contract = provider.resolve_contract(pt, decl);
        let (boundary, safety, _) = resolve_body_contract_header((*body).as_ref(), meta, contract);
        scc_table.insert(
            decl,
            SummaryDraft::scc_bottom_for_scc(boundary, safety, is_mutual),
        );
        bodies.insert(decl, body);
    }

    // 2. Monotone Kleene fixed-point iteration in canonical `DeclId` order.
    let mut accesses = FxHashMap::<DeclId, RecursiveAccesses>::default();
    let mut converged = false;
    for _round in 0..max_rounds {
        let mut changed = false;
        let snapshot = scc_table.clone();

        for &decl in &scc.members {
            let Some(body) = bodies.get(&decl) else {
                continue;
            };
            let mut oracle = SccOracle {
                scc_table: &snapshot,
                provider,
                suppress_diags: true,
                is_mutual,
            };
            let (next_draft, _) = verify_body_with_oracle(
                pt,
                AnalUnit::fn_verify(VerifyKey::Decl(decl)),
                decl,
                BodyIr::as_ref(body),
                provider,
                &mut oracle,
            );
            if let Some(cur) = scc_table.get_mut(&decl) {
                let bounds = accesses.entry(decl).or_insert_with(|| {
                    use fcu::decl_table::SignatureGuarantee;
                    let mut bounds = RecursiveAccesses::default();
                    if let Some(sig) = provider.resolve_decl_sig(pt, decl) {
                        let words = pt.fcu.pool.extra_slice(sig.result_guarantees);
                        for effect in SignatureGuarantee::decode(words) {
                            if let SignatureGuarantee::KillAllocationPath(slot, [field]) = effect {
                                bounds.allocation_paths.insert((slot, *field));
                            }
                        }
                    }
                    bounds
                });
                if bounds.join(cur, next_draft) {
                    changed = true;
                }
            }
        }

        if !changed {
            converged = true;
            break;
        }
    }

    // 3. Conservative top fallback if fixed-point did not converge within `max_rounds`.
    if !converged {
        for &decl in &scc.members {
            if let Some(cur) = scc_table.get_mut(&decl) {
                let mut top = SummaryDraft::conservative_top(cur.boundary, cur.safety_level);
                top.join_monotone(cur);
                top.flags = top.flags.with(VerifyFlags::CONSERVATIVE_FALLBACK);
                *cur = top;
            }
        }
    }

    // 4. Final pass with stabilized SCC summaries to emit exact diagnostics and finalize
    //    `cleanup_sites`, `flow_elisions`, `param_contracts`, and `summary_hash`.
    let frozen_table = scc_table;
    let mut final_results: Vec<(DeclId, Result<SummaryDraft, DiagId>)> =
        Vec::with_capacity(scc.members.len());

    for &decl in &scc.members {
        let Some(body) = bodies.get(&decl) else {
            let draft = frozen_table.get(&decl).cloned().unwrap_or_else(|| {
                SummaryDraft::scc_bottom(ContractBoundary::Private, fcu::SafetyLevel::Safe)
            });
            final_results.push((decl, Ok(draft)));
            continue;
        };
        let meta = provider.resolve_meta(pt.fcu, decl);
        let contract = provider.resolve_contract(pt, decl);
        let sig = provider.resolve_decl_sig(pt, decl);
        let file = meta.map_or(FileId(0), |m| m.file);
        let declared_purity = sig.and_then(|s| s.attrs.declared_purity_tier());
        let declared_pure = meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_PURE))
            || declared_purity.is_some_and(|t| (t as u8) >= (PurityTier::P4 as u8));
        let body_ref = BodyIr::as_ref(body);
        let (boundary, safety, is_spec) = resolve_body_contract_header(body_ref, meta, contract);
        let unit = AnalUnit::fn_verify(VerifyKey::Decl(decl));

        if is_spec
            || body_ref.header.safety() == Some(body_ir::SafetyLevel::Spec)
            || matches!(
                body_ref.header.phase(),
                Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
            )
        {
            let mut flags = VerifyFlags::EMPTY
                .with(VerifyFlags::AFFINE_ONCE_VERIFIED)
                .with(VerifyFlags::NO_SYNC)
                .with(VerifyFlags::NO_FREE);
            if declared_pure {
                flags = flags.with(VerifyFlags::IS_PURE);
            }
            let draft = SummaryDraft {
                flags,
                safety_level: safety,
                purity_tier: PurityTier::P4,
                memory_effect: fcu::MemoryEffect::None,
                boundary,
                stack_bytes: 0,
                stack_bound_kind: fcu::StackBoundKind::ExactBounded,
                error_row: semantic_pool::TermId::EMPTY_ROW,
                effect_row: semantic_pool::TermId::EMPTY_ROW,
                footprint: Vec::new(),
                reachability: Vec::new(),
                param_contracts: Vec::new(),
                separated_pairs: Vec::new(),
                cleanup_sites: Vec::new(),
                drop_glue_roots: Vec::new(),
                flow_elisions: Default::default(),
                text_regions: Vec::new(),
                callsite_behaviors: Vec::new(),
            };
            final_results.push((decl, Ok(draft)));
            continue;
        }

        let mut oracle = SccOracle {
            scc_table: &frozen_table,
            provider,
            suppress_diags: false,
            is_mutual,
        };
        let affine = verify_affine_and_cleanup(pt, unit, file, body_ref, provider, &mut oracle);
        let mem = verify_memory_effects(
            pt,
            unit,
            file,
            scc.module,
            boundary,
            declared_pure,
            body_ref,
            &affine,
            provider,
            &mut oracle,
        );
        let (mut draft, first_err) = verify_flow_and_certify_summary(
            pt,
            unit,
            file,
            boundary,
            safety,
            is_spec,
            declared_pure,
            sig,
            body_ref,
            affine,
            mem,
            provider,
            &oracle,
        );

        // Enforce cyclic SCC soundness invariants (`04-downstream-no-package.md` §2.3):
        // - Stack usage is always unbounded across any recursion cycle.
        // - Mutually recursive SCCs (`|SCC| > 1`) never certify `TERMINATES` or `P5`.
        // - Direct self-recursion (`|SCC| == 1`) retains `TERMINATES` / `P5` ONLY when
        //   `flow_behavior` soundly proved a well-founded `decreases` measure.
        if is_mutual {
            draft.flags = draft.flags.without(VerifyFlags::TERMINATES);
            if (draft.purity_tier as u8) > (PurityTier::P4 as u8) {
                draft.purity_tier = PurityTier::P4;
            }
        }
        draft.stack_bound_kind = StackBoundKind::Unbounded;
        draft.stack_bytes = 0;
        if !converged {
            if let Some(top) = frozen_table.get(&decl) {
                draft.join_monotone(top);
            }
            draft.flags = draft.flags.with(VerifyFlags::CONSERVATIVE_FALLBACK);
        }
        if let Some(accesses) = accesses.get(&decl) {
            accesses.apply(&mut draft.footprint);
        }
        draft.canonicalize();

        if let Some(diag) = first_err {
            final_results.push((decl, Err(diag)));
        } else {
            final_results.push((decl, Ok(draft)));
        }
    }

    // 5. Atomic SCC publication: publish ALL member summaries into `Fcu::summaries` and
    //    `Fcu::decls.verify_summaries` BEFORE releasing any opaque `BodyIr`s!
    let mut leader_outcome: Option<Result<FnSummaryId, DiagId>> = None;
    for (decl, res) in final_results {
        match res {
            Ok(mut draft) => {
                let id = draft.publish_to(pt.fcu);
                pt.fcu.decls.verify_summaries.publish(decl.0, id);
                if decl == scc.leader {
                    leader_outcome = Some(Ok(id));
                }
            }
            Err(diag) => {
                pt.fcu
                    .decls
                    .verify_summaries
                    .publish(decl.0, FnSummaryId::NONE);
                if decl == scc.leader {
                    leader_outcome = Some(Err(diag));
                }
            }
        }
    }

    // 6. Streaming `BodyIr` drop hook (`check_mode = true`) AFTER all SCC summaries are published.
    if options.check_mode {
        for &decl in &scc.members {
            if let Some(body_arc) = bodies.remove(&decl) {
                let is_opaque = provider.is_opaque_body(pt.fcu, VerifyKey::Decl(decl), &body_arc);
                drop(body_arc);
                if is_opaque {
                    if let Some(handle) = provider.body_handle(pt.fcu, VerifyKey::Decl(decl)) {
                        pt.fcu.body_store.drop_body(handle);
                        pt.fcu.decls.bodies.set(decl.0, BodyIrHandle::DROPPED);
                    }
                }
            }
        }
    }

    // Keep unused import warning away if DynVerifyExecutor is used via driver helpers.
    let _ = std::marker::PhantomData::<DynVerifyExecutor<'_>>;

    leader_outcome.unwrap_or_else(|| {
        Err(pt.fcu.diags.emit(
            pt.active_unit,
            FileId(0),
            fcu::SourceSpan::DUMMY,
            fcu::Severity::Error,
            Some(crate::codec::diag_code::BUDGET_EXCEEDED),
            "SCC leader missing from SCC member verification results",
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recursive_access_widening_covers_all_children_and_stabilizes() {
        let mut accesses = RecursiveAccesses::default();
        let mut cur = SummaryDraft::scc_bottom(ContractBoundary::Private, fcu::SafetyLevel::Safe);
        let mut seed = cur.clone();
        for kind in [
            FootprintKind::Read,
            FootprintKind::Write,
            FootprintKind::Kill,
        ] {
            for root in [7, 9] {
                for field in 0..64 {
                    seed.footprint.push(FootprintEntry {
                        kind,
                        root_kind: FootprintRootKind::Param,
                        slot: 0,
                        field_or_target: Projection::deref_fields(&[root, field]),
                    });
                }
            }
        }
        assert!(accesses.join(&mut cur, seed.clone()));
        assert_eq!(cur.footprint.len(), seed.footprint.len());
        let mut expanded = seed.clone();
        for fp in &seed.footprint {
            if fp.kind != FootprintKind::Kill {
                for child in 0..3 {
                    let mut next = fp.clone();
                    next.field_or_target = fp.field_or_target.project(&Projection::Field(child));
                    expanded.footprint.push(next);
                }
            }
        }
        assert!(accesses.join(&mut cur, expanded.clone()));
        assert_eq!(cur.footprint.len(), 128 + 4);
        for fp in &expanded.footprint {
            assert!(cur.footprint.iter().any(|bound| bound.kind == fp.kind
                && bound.slot == fp.slot
                && matches!(bound.field_or_target, Projection::DerefPath(_))
                && bound.field_or_target.covers(&fp.field_or_target)));
        }
        assert!(!accesses.join(&mut cur, expanded));
    }

    #[test]
    fn recursive_interior_kills_preserve_exact_allocation_guarantees() {
        let mut bounds = RecursiveAccesses::default();
        bounds.allocation_paths.insert((0, 8));
        let mut cur = SummaryDraft::scc_bottom(ContractBoundary::Private, fcu::SafetyLevel::Safe);
        let mut next = cur.clone();
        let kill = |path: &[u32]| FootprintEntry {
            kind: FootprintKind::Kill,
            root_kind: FootprintRootKind::Param,
            slot: 0,
            field_or_target: Projection::interior_fields(path),
        };
        next.footprint.push(kill(&[8, 1]));
        assert!(bounds.join(&mut cur, next.clone()));
        for i in 0..300 {
            next.footprint.push(kill(&[1, 17, i, 0]));
        }
        assert!(bounds.join(&mut cur, next.clone()));
        assert!(cur.footprint.contains(&kill(&[8, 1])));
        assert!(cur.footprint.contains(&kill(&[1])));
        assert_eq!(cur.footprint.len(), 2);
        assert!(!bounds.join(&mut cur, next));
    }
}
