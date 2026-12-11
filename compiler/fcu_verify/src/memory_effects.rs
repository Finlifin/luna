//! Sub-Verifier 2 — Two-Graph Memory Effects, Reachability `&r T`, Contract Boundaries &
//! `separated(param_i, param_j)` Alias-Disjointness (`04-downstream-no-package.md` §2.3,
//! `docs/resource-management/memory-effects.md`, `docs/resource-management/reachability.md`).

use body_ir::{
    AtomicMemoryEffectKind, BodyFlags, BodyIrRef, CompactOutcomesRef, EffectAbi, ExprId, ExprView,
    LocalIdx, MemSpecUnaryOp, MemoryRootKind, PatId, PatView,
};
use fcu::{
    AnalUnit, ContractBoundary, DeclFlags, DeclId, DiagId, FileId, MemoryEffect, ModuleId,
    PerThread, PurityTier, Severity, SourceSpan, StackBoundKind, TermId, VerifyFlags, VerifyKey,
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::affine_cleanup::AffineCleanupOutput;
use crate::codec::{
    CallsiteBehaviorEntry, CallsiteBehaviorFlags, CleanupAction, DepStrength, FootprintEntry,
    FootprintKind, FootprintRootKind, ParamContractEntry, PointerParamAttrs, ReachSourceKind,
    ReachabilityEdge, SeparatedPair, TextRegionEntry, diag_code, join_memory_effect,
    join_purity_tier, join_stack_bound_kind,
};
use crate::provider::{
    CalleeOracle, VerifyBodyProvider, extract_direct_callee_decl, type_is_enum, type_is_pointer,
};

/// Output produced by Sub-Verifier 2 (`memory_effects`).
#[derive(Clone, Debug)]
pub struct MemoryEffectOutput {
    pub memory_effect: MemoryEffect,
    pub purity_tier: PurityTier,
    pub footprint: Vec<FootprintEntry>,
    pub reachability: Vec<ReachabilityEdge>,
    pub param_contracts: Vec<ParamContractEntry>,
    pub separated_pairs: Vec<SeparatedPair>,
    pub callsite_behaviors: Vec<CallsiteBehaviorEntry>,
    pub callee_text_regions: Vec<TextRegionEntry>,
    pub callee_max_stack_bytes: u32,
    pub callee_stack_bound: StackBoundKind,
    pub clears_terminates: bool,
    pub clears_no_trap: bool,
    pub clears_no_free: bool,
    pub clears_no_sync: bool,
    pub may_abort_oom: bool,
    pub has_non_direct_effect: bool,
    pub has_dynamic_call: bool,
    pub has_callee_text_provenance: bool,
    pub observed_effects: Vec<DeclId>,
    pub first_error: Option<DiagId>,
}

impl Default for MemoryEffectOutput {
    fn default() -> Self {
        Self {
            memory_effect: MemoryEffect::None,
            purity_tier: PurityTier::P5,
            footprint: Vec::new(),
            reachability: Vec::new(),
            param_contracts: Vec::new(),
            separated_pairs: Vec::new(),
            callsite_behaviors: Vec::new(),
            callee_text_regions: Vec::new(),
            callee_max_stack_bytes: 0,
            callee_stack_bound: StackBoundKind::ExactBounded,
            clears_terminates: false,
            clears_no_trap: false,
            clears_no_free: false,
            clears_no_sync: false,
            may_abort_oom: false,
            has_non_direct_effect: false,
            has_dynamic_call: false,
            has_callee_text_provenance: false,
            observed_effects: Vec::new(),
            first_error: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ResourceNodeId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ResourceOrigin {
    Param(u32),
    EnvParam(u32),
    Local(LocalIdx),
    Temporary(ExprId),
    HeapAlloc(ExprId),
    GlobalStatic(DeclId),
    Constant,
    RootRegion(MemoryRootKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AliveState {
    Alive,
    Dead { kill_expr: ExprId },
}

/// Sentinel `FootprintEntry::field_or_target` indicating an interior sub-view projection
/// (such as `kill(self.buffer())` on container reallocation) that invalidates views derived
/// via `&self...` reachability without invalidating the container handle pointer `*self` itself.
pub(crate) const INTERIOR_SUBVIEW_FIELD: u32 = FootprintEntry::WHOLE_SLOT - 1;

/// Sentinel `ReachabilityEdge::field_index` indicating `&param.*` (dereferenced value provenance),
/// e.g. `Slice.as_ptr(*self) -> &self.* *T`: when the caller passes `local.ref`, the returned view
/// reaches the provenance carried BY `local`'s value (`state.local_deps[local]`), not the stack
/// slot of `local` itself.
pub(crate) const DEREF_VALUE_PROVENANCE_FIELD: u32 = ReachabilityEdge::WHOLE_SLOT - 1;

#[derive(Clone, Debug)]
struct ResourceNode {
    origin: ResourceOrigin,
    alive: AliveState,
    generation: u32,
    interior_generation: u32,
    reallocated: bool,
    layout_epoch: u32,
    is_enum: bool,
    contains: SmallVec<[ResourceNodeId; 4]>,
}

/// Dependency edge in $G_D$ carried by a pointer, view, or aggregate value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ViewDep {
    node: ResourceNodeId,
    generation: u32,
    interior_generation: Option<u32>,
    layout_epoch: u32,
    field: u32,
    strength: DepStrength,
    origin_expr: ExprId,
}

type DepSet = SmallVec<[ViewDep; 4]>;

fn insert_dep(set: &mut DepSet, dep: ViewDep) {
    if !set.contains(&dep) {
        set.push(dep);
    }
}

fn union_deps(dst: &mut DepSet, src: &[ViewDep]) {
    for &d in src {
        insert_dep(dst, d);
    }
}

#[derive(Clone, Debug)]
struct TwoGraphState {
    nodes: Vec<ResourceNode>,
    /// Per-local dependency sets in $G_D$.
    local_deps: Vec<DepSet>,
    /// Lexical scope stack tracking locals declared in each block (for scope-exit kills).
    scopes: Vec<SmallVec<[LocalIdx; 8]>>,
    /// Maps `LocalIdx` -> its own `ResourceNodeId` in $G_R$.
    local_nodes: Vec<ResourceNodeId>,
    /// Maps static `DeclId` -> its `ResourceNodeId`.
    static_nodes: FxHashMap<DeclId, ResourceNodeId>,
    /// Statics initialized along all paths reaching this point in the current function.
    initialized_statics: FxHashSet<DeclId>,
    /// Statement-scoped rvalue temporary nodes killed at the end of the enclosing statement.
    stmt_temps: Vec<ResourceNodeId>,
    /// Fixed root region nodes (`MemoryRootKind`).
    root_region_nodes: [ResourceNodeId; 6],
    constant_node: ResourceNodeId,
    /// Path-sensitive boolean facts established by dominating `if` conditions (and surviving
    /// early-return guards), invalidated on reassignment of the tracked local.
    path_facts: SmallVec<[(LocalIdx, bool); 4]>,
    diverged: bool,
}

impl TwoGraphState {
    fn new(fcu: &fcu::Fcu, body: BodyIrRef<'_>) -> Self {
        let mut nodes = Vec::new();
        let alloc_node = |nodes: &mut Vec<ResourceNode>, origin: ResourceOrigin, is_enum: bool| {
            let id = ResourceNodeId(nodes.len() as u32);
            nodes.push(ResourceNode {
                origin,
                alive: AliveState::Alive,
                generation: 0,
                interior_generation: 0,
                reallocated: false,
                layout_epoch: 0,
                is_enum,
                contains: SmallVec::new(),
            });
            id
        };

        let constant_node = alloc_node(&mut nodes, ResourceOrigin::Constant, false);
        let root_region_nodes = [
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::Constant),
                false,
            ),
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::Heap),
                false,
            ),
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::Local),
                false,
            ),
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::Global),
                false,
            ),
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::Tls),
                false,
            ),
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::External),
                false,
            ),
        ];

        let param_count = (body.header.param_count as usize).min(body.locals.len());
        let env_count = body.header.env_param_count as usize;

        let mut param_nodes = Vec::with_capacity(param_count);
        for i in 0..param_count {
            let is_enum = type_is_enum(fcu, body.locals[i].ty.core);
            param_nodes.push(alloc_node(
                &mut nodes,
                ResourceOrigin::Param(i as u32),
                is_enum,
            ));
        }

        let mut env_param_nodes = Vec::with_capacity(env_count);
        for i in 0..env_count {
            env_param_nodes.push(alloc_node(
                &mut nodes,
                ResourceOrigin::EnvParam(i as u32),
                false,
            ));
        }

        let mut local_nodes = Vec::with_capacity(body.locals.len());
        let mut local_deps = vec![DepSet::new(); body.locals.len()];
        for (i, meta) in body.locals.iter().enumerate() {
            let is_enum = type_is_enum(fcu, meta.ty.core);
            let nid = alloc_node(
                &mut nodes,
                ResourceOrigin::Local(LocalIdx::new(i as u32)),
                is_enum,
            );
            local_nodes.push(nid);
            // Explicit parameters carry a dependency edge to their external `Param(i)` resource
            // iff their type can carry a memory view (pointer, `str`, `MemoryView`, or aggregate
            // containing one; plain scalars like `u64`/`i32`/`bool` never carry memory views!).
            if i < param_count {
                if type_may_carry_view(fcu, meta.ty.core) {
                    let pnode = param_nodes[i];
                    insert_dep(
                        &mut local_deps[i],
                        ViewDep {
                            node: pnode,
                            generation: 0,
                            interior_generation: None,
                            layout_epoch: 0,
                            field: FootprintEntry::WHOLE_SLOT,
                            strength: DepStrength::Alive,
                            origin_expr: body.root,
                        },
                    );
                }
            } else if i < param_count + env_count {
                let enode = env_param_nodes[i - param_count];
                insert_dep(
                    &mut local_deps[i],
                    ViewDep {
                        node: enode,
                        generation: 0,
                        interior_generation: None,
                        layout_epoch: 0,
                        field: FootprintEntry::WHOLE_SLOT,
                        strength: DepStrength::Alive,
                        origin_expr: body.root,
                    },
                );
            }
        }

        Self {
            nodes,
            local_deps,
            scopes: vec![SmallVec::new()],
            local_nodes,
            static_nodes: FxHashMap::default(),
            initialized_statics: FxHashSet::default(),
            stmt_temps: Vec::new(),
            root_region_nodes,
            constant_node,
            path_facts: SmallVec::new(),
            diverged: false,
        }
    }

    fn alloc_temp_node(&mut self, expr: ExprId) -> ResourceNodeId {
        let id = ResourceNodeId(self.nodes.len() as u32);
        self.nodes.push(ResourceNode {
            origin: ResourceOrigin::Temporary(expr),
            alive: AliveState::Alive,
            generation: 0,
            interior_generation: 0,
            reallocated: false,
            layout_epoch: 0,
            is_enum: false,
            contains: SmallVec::new(),
        });
        self.stmt_temps.push(id);
        id
    }

    fn kill_stmt_temps(&mut self, kill_expr: ExprId) {
        let temps = std::mem::take(&mut self.stmt_temps);
        for nid in temps {
            self.kill_node(nid, kill_expr);
        }
    }

    fn alloc_heap_node(&mut self, expr: ExprId) -> ResourceNodeId {
        let id = ResourceNodeId(self.nodes.len() as u32);
        self.nodes.push(ResourceNode {
            origin: ResourceOrigin::HeapAlloc(expr),
            alive: AliveState::Alive,
            generation: 0,
            interior_generation: 0,
            reallocated: false,
            layout_epoch: 0,
            is_enum: false,
            contains: SmallVec::new(),
        });
        id
    }

    fn get_or_alloc_static(&mut self, decl: DeclId) -> ResourceNodeId {
        if let Some(&id) = self.static_nodes.get(&decl) {
            return id;
        }
        let id = ResourceNodeId(self.nodes.len() as u32);
        self.nodes.push(ResourceNode {
            origin: ResourceOrigin::GlobalStatic(decl),
            alive: AliveState::Alive,
            generation: 0,
            interior_generation: 0,
            reallocated: false,
            layout_epoch: 0,
            is_enum: false,
            contains: SmallVec::new(),
        });
        self.static_nodes.insert(decl, id);
        id
    }

    fn bump_generation(&mut self, id: ResourceNodeId) {
        let mut worklist = SmallVec::<[ResourceNodeId; 8]>::new();
        worklist.push(id);
        let mut visited = FxHashSet::default();
        while let Some(cur) = worklist.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if let Some(node) = self.nodes.get_mut(cur.0 as usize) {
                node.generation = node.generation.wrapping_add(1);
                node.interior_generation = node.interior_generation.wrapping_add(1);
                node.reallocated = true;
                for &child in &node.contains {
                    worklist.push(child);
                }
            }
        }
    }

    fn bump_interior_generation(&mut self, id: ResourceNodeId) {
        let mut worklist = SmallVec::<[ResourceNodeId; 8]>::new();
        worklist.push(id);
        let mut visited = FxHashSet::default();
        while let Some(cur) = worklist.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if let Some(node) = self.nodes.get_mut(cur.0 as usize) {
                node.interior_generation = node.interior_generation.wrapping_add(1);
                node.reallocated = true;
                for &child in &node.contains {
                    worklist.push(child);
                }
            }
        }
    }

    fn kill_node(&mut self, id: ResourceNodeId, kill_expr: ExprId) {
        let mut worklist = SmallVec::<[ResourceNodeId; 8]>::new();
        worklist.push(id);
        let mut visited = FxHashSet::default();
        while let Some(cur) = worklist.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if let Some(node) = self.nodes.get_mut(cur.0 as usize) {
                node.alive = AliveState::Dead { kill_expr };
                node.generation = node.generation.wrapping_add(1);
                node.interior_generation = node.interior_generation.wrapping_add(1);
                for &child in &node.contains {
                    worklist.push(child);
                }
            }
        }
    }

    fn invalidate_layout(&mut self, id: ResourceNodeId) {
        if let Some(node) = self.nodes.get_mut(id.0 as usize) {
            node.layout_epoch = node.layout_epoch.wrapping_add(1);
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(SmallVec::new());
    }

    fn declare_local(&mut self, local: LocalIdx) {
        if let Some(top) = self.scopes.last_mut() {
            if !top.contains(&local) {
                top.push(local);
            }
        }
        if let Some(&nid) = self.local_nodes.get(local.index()) {
            if let Some(node) = self.nodes.get_mut(nid.0 as usize) {
                node.alive = AliveState::Alive;
            }
        }
    }

    fn join_from(&mut self, other: &Self) {
        // Grow nodes if `other` allocated additional nodes (e.g. branch-local heap/static).
        if other.nodes.len() > self.nodes.len() {
            for node in &other.nodes[self.nodes.len()..] {
                self.nodes.push(node.clone());
            }
        }
        let n = self.nodes.len().min(other.nodes.len());
        for i in 0..n {
            if matches!(other.nodes[i].alive, AliveState::Dead { .. }) {
                self.nodes[i].alive = other.nodes[i].alive;
            }
            self.nodes[i].generation = self.nodes[i].generation.max(other.nodes[i].generation);
            self.nodes[i].interior_generation = self.nodes[i]
                .interior_generation
                .max(other.nodes[i].interior_generation);
            self.nodes[i].layout_epoch =
                self.nodes[i].layout_epoch.max(other.nodes[i].layout_epoch);
        }
        let l = self.local_deps.len().min(other.local_deps.len());
        for i in 0..l {
            union_deps(&mut self.local_deps[i], &other.local_deps[i]);
        }
        self.initialized_statics
            .retain(|d| other.initialized_statics.contains(d));
        self.path_facts.retain(|f| other.path_facts.contains(f));
    }

    fn set_path_fact(&mut self, local: LocalIdx, value: bool) {
        if let Some(slot) = self.path_facts.iter_mut().find(|(l, _)| *l == local) {
            slot.1 = value;
        } else {
            self.path_facts.push((local, value));
        }
    }

    fn clear_path_fact(&mut self, local: LocalIdx) {
        self.path_facts.retain(|(l, _)| *l != local);
    }
}

struct MemoryVerifier<'a, 'fcu> {
    pt: &'a mut PerThread<'fcu>,
    unit: AnalUnit,
    file: FileId,
    caller_module: ModuleId,
    boundary: ContractBoundary,
    body: BodyIrRef<'a>,
    provider: &'a dyn VerifyBodyProvider,
    oracle: &'a mut dyn CalleeOracle,
    output: MemoryEffectOutput,
    assumed_separated: FxHashSet<SeparatedPair>,
    param_read: Vec<bool>,
    param_written: Vec<bool>,
    param_captured: Vec<bool>,
    /// Set of `(exit_expr, local)` pairs where Sub-Verifier 1 scheduled a drop cleanup.
    scheduled_drops: FxHashSet<(ExprId, LocalIdx)>,
    /// Footprints paired with the active boolean `path_facts` at the point they occurred,
    /// used to verify conditional `outcomes case <cond> => ...` contracts path-sensitively.
    guarded_footprints: Vec<(FootprintEntry, SmallVec<[(LocalIdx, bool); 4]>)>,
    /// Nesting depth of `unsafe { ... }` blocks.
    unsafe_depth: u32,
}

impl<'a, 'fcu> MemoryVerifier<'a, 'fcu> {
    /// Exit the top lexical scope in reverse declaration order: for each local scheduled to be
    /// dropped at `exit_expr`, run dropck (`docs/resource-management/drop-elaboration.md`) to
    /// verify that any stored pointers dereferenced by user `Drop.drop(*self)` still target live
    /// storage, then kill the local's resource node.
    fn exit_top_scope_with_dropck(&mut self, state: &mut TwoGraphState, exit_expr: ExprId) {
        let Some(frame) = state.scopes.pop() else {
            return;
        };
        for &local in frame.iter().rev() {
            let idx = local.index();
            if self.scheduled_drops.contains(&(exit_expr, local))
                && let Some(meta) = self.body.locals.get(idx)
            {
                let ty = meta.ty.core;
                if self.type_drop_derefs_stored_pointer(ty, 0) {
                    if let Some(deps) = state.local_deps.get(idx).cloned() {
                        let own_node = state.local_nodes.get(idx).copied();
                        for dep in deps {
                            if Some(dep.node) != own_node {
                                self.check_dep_valid(state, dep, exit_expr);
                            }
                        }
                    }
                }
            }
            if let Some(&nid) = state.local_nodes.get(idx) {
                state.kill_node(nid, exit_expr);
            }
        }
    }

    /// Returns `true` iff `ty` (or any field/element inside `ty`) has an explicit user `impl Drop`
    /// whose `drop(*self)` dereferences a pointer stored inside `self` (or passes `self` to a call).
    fn type_drop_derefs_stored_pointer(&mut self, ty: TermId, depth: usize) -> bool {
        use semantic_pool::TermData;
        if depth > 8 || ty == TermId::ANY_TYPE || ty == TermId::VOID {
            return false;
        }
        match self.pt.fcu.pool.view(ty) {
            TermData::Optional(inner) | TermData::Lift(inner) => {
                self.type_drop_derefs_stored_pointer(inner, depth + 1)
            }
            TermData::Tuple(elems) => elems
                .iter()
                .any(|&e| self.type_drop_derefs_stored_pointer(e, depth + 1)),
            TermData::Nominal { decl, .. } => {
                if let Some(drop_trait) = self.pt.fcu.protocols.drop_trait {
                    let impl_decls = self
                        .pt
                        .fcu
                        .impl_index
                        .lookup_bucket(drop_trait, fcu::TypeHeadKey::nominal(decl));
                    let mut drop_method_decl = None;
                    for imp_decl in impl_decls {
                        if let Some(hdr) = self.pt.fcu.decls.impls.get(imp_decl.0) {
                            for &raw_m in self.pt.fcu.pool.extra_slice(hdr.methods) {
                                let m_decl = DeclId(raw_m);
                                if self
                                    .pt
                                    .fcu
                                    .decls
                                    .meta(m_decl)
                                    .is_some_and(|m| self.pt.fcu.pool.sym_str(m.name) == "drop")
                                {
                                    drop_method_decl = Some(m_decl);
                                    break;
                                }
                            }
                        }
                        if drop_method_decl.is_some() {
                            break;
                        }
                    }
                    if let Some(drop_fn) = drop_method_decl {
                        if let Ok(Some(drop_body)) =
                            self.provider.body_for(self.pt, VerifyKey::Decl(drop_fn))
                        {
                            let b = drop_body.as_ref();
                            let is_direct_self_slot = |e: ExprId| -> bool {
                                match b.expr_view(e) {
                                    ExprView::Local(l) => l.0 == 0,
                                    ExprView::PtrField { pointer, .. }
                                    | ExprView::PtrAnonField { pointer, .. } => {
                                        matches!(b.expr_view(pointer), ExprView::Local(l) if l.0 == 0)
                                    }
                                    _ => false,
                                }
                            };
                            for i in 0..b.node_count() {
                                let eid = ExprId(i as u32);
                                match b.expr_view(eid) {
                                    ExprView::ReadPtr(ptr)
                                    | ExprView::WritePtr { pointer: ptr, .. } => {
                                        if !is_direct_self_slot(ptr) {
                                            return true;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        } else if type_may_carry_view(self.pt.fcu, ty) {
                            // `drop_fn` body was already verified and freed (`BodyIrHandle::DROPPED`)
                            // or lives in a mounted `.flimg`. Dereferencing a stored pointer field
                            // records `ArgMemRead`/`ArgMemReadWrite`/`ReadOnly`/`Unknown` in its
                            // published `FnVerificationSummary` (unlike an empty `Drop` which has
                            // `MemoryEffect::None`).
                            let drop_mem = self
                                .pt
                                .fcu
                                .decls
                                .verify_summaries
                                .get(drop_fn.0)
                                .and_then(|sid| self.pt.fcu.summaries.get(*sid))
                                .and_then(|s| MemoryEffect::from_u8(s.memory_effect));
                            if !matches!(drop_mem, Some(MemoryEffect::None)) {
                                return true;
                            }
                        }
                    }
                }
                if let Some(hdr) = self.pt.fcu.decls.nominals.get(decl.0) {
                    if !hdr.fields.is_empty() {
                        let field_tys: SmallVec<[TermId; 8]> = self
                            .pt
                            .fcu
                            .pool
                            .extra_slice(hdr.fields)
                            .chunks_exact(2)
                            .map(|pair| TermId(pair[1]))
                            .collect();
                        for fty in field_tys {
                            if self.type_drop_derefs_stored_pointer(fty, depth + 1) {
                                return true;
                            }
                        }
                    }
                }
                false
            }
            _ => false,
        }
    }

    fn emit_error(&mut self, expr: ExprId, code: u32, msg: impl Into<String>) -> DiagId {
        let span = self.expr_span(expr);
        let id = if self.oracle.suppress_diagnostics() {
            DiagId(u32::MAX - 1)
        } else {
            self.pt
                .fcu
                .diags
                .emit(self.unit, self.file, span, Severity::Error, Some(code), msg)
        };
        if self.output.first_error.is_none() {
            self.output.first_error = Some(id);
        }
        id
    }

    fn expr_span(&self, expr: ExprId) -> SourceSpan {
        if expr.is_some() && expr.index() < self.body.spans.len() {
            let r = self.body.span(expr);
            SourceSpan::new(r.start, r.end)
        } else {
            SourceSpan::new(
                self.body.header.body_span.start,
                self.body.header.body_span.end,
            )
        }
    }

    fn extract_bool_fact(&self, expr: ExprId) -> Option<(LocalIdx, bool)> {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return None;
        }
        match self.body.expr_view(expr) {
            ExprView::Local(l) => Some((l, true)),
            ExprView::Not(inner) => self.extract_bool_fact(inner).map(|(l, v)| (l, !v)),
            ExprView::ScalarEq(lhs, rhs) => match (self.body.expr_view(lhs), self.body.expr_view(rhs)) {
                (ExprView::Local(l), ExprView::LitBool(b))
                | (ExprView::LitBool(b), ExprView::Local(l)) => Some((l, b)),
                _ => None,
            },
            ExprView::Block { statements, result } if statements.is_empty() && result.is_some() => {
                self.extract_bool_fact(result)
            }
            _ => None,
        }
    }

    fn record_footprint_guarded(&mut self, entry: FootprintEntry, facts: &[(LocalIdx, bool)]) {
        self.record_footprint(entry);
        let key = SmallVec::from_slice(facts);
        if !self
            .guarded_footprints
            .iter()
            .any(|(e, f)| *e == entry && *f == key)
        {
            self.guarded_footprints.push((entry, key));
        }
    }

    fn record_footprint(&mut self, entry: FootprintEntry) {
        if !self.output.footprint.contains(&entry) {
            self.output.footprint.push(entry);
        }
        match (entry.kind, entry.root_kind) {
            (FootprintKind::System, _) => {
                self.output.memory_effect = MemoryEffect::Unknown;
                self.output.purity_tier = PurityTier::P0;
                self.output.clears_no_sync = true;
            }
            (FootprintKind::Alloc, _) => {
                self.output.memory_effect =
                    join_memory_effect(self.output.memory_effect, MemoryEffect::Unknown);
                self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P1);
            }
            (FootprintKind::Read, FootprintRootKind::Param) => {
                if let Some(flag) = self.param_read.get_mut(entry.slot as usize) {
                    *flag = true;
                }
                // LLVM `memory(argmem: read)` only covers direct `ptr`-typed parameters;
                // pointers smuggled inside by-value structs/enums/tuples/optionals require
                // at least `MemoryEffect::ReadOnly` so callers' stores are not DSE'd!
                let param_is_direct_ptr = self
                    .body
                    .locals
                    .get(entry.slot as usize)
                    .is_some_and(|loc| type_is_pointer(self.pt.fcu, loc.ty.core));
                let eff = if param_is_direct_ptr {
                    MemoryEffect::ArgMemRead
                } else {
                    MemoryEffect::ReadOnly
                };
                self.output.memory_effect = join_memory_effect(self.output.memory_effect, eff);
                self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P3);
            }
            (FootprintKind::Write | FootprintKind::Kill, FootprintRootKind::Param) => {
                if let Some(flag) = self.param_written.get_mut(entry.slot as usize) {
                    *flag = true;
                }
                let param_is_direct_ptr = self
                    .body
                    .locals
                    .get(entry.slot as usize)
                    .is_some_and(|loc| type_is_pointer(self.pt.fcu, loc.ty.core));
                let eff = if param_is_direct_ptr {
                    MemoryEffect::ArgMemReadWrite
                } else {
                    MemoryEffect::Unknown
                };
                self.output.memory_effect = join_memory_effect(self.output.memory_effect, eff);
                self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P2);
                if entry.kind == FootprintKind::Kill {
                    self.output.clears_no_free = true;
                }
            }
            (FootprintKind::Read, FootprintRootKind::EnvParam) => {
                self.output.memory_effect =
                    join_memory_effect(self.output.memory_effect, MemoryEffect::ArgMemRead);
                self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P3);
            }
            (FootprintKind::Write | FootprintKind::Kill, FootprintRootKind::EnvParam) => {
                self.output.memory_effect =
                    join_memory_effect(self.output.memory_effect, MemoryEffect::ArgMemReadWrite);
                self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P2);
                if entry.kind == FootprintKind::Kill {
                    self.output.clears_no_free = true;
                }
            }
            (
                FootprintKind::Read,
                FootprintRootKind::GlobalStatic | FootprintRootKind::RootRegion,
            ) => {
                if entry.slot != MemoryRootKind::Constant as u32 {
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                    self.output.purity_tier =
                        join_purity_tier(self.output.purity_tier, PurityTier::P3);
                }
            }
            (
                FootprintKind::Write | FootprintKind::Kill,
                FootprintRootKind::GlobalStatic | FootprintRootKind::RootRegion,
            ) => {
                self.output.memory_effect = MemoryEffect::Unknown;
                self.output.purity_tier = PurityTier::P0;
                if entry.kind == FootprintKind::Kill {
                    self.output.clears_no_free = true;
                }
            }
            _ => {}
        }
    }

    fn record_access_for_dep(&mut self, state: &TwoGraphState, dep: ViewDep, kind: FootprintKind) {
        self.record_access_for_dep_with_field(state, dep, kind, dep.field);
    }

    fn record_access_for_dep_with_field(
        &mut self,
        state: &TwoGraphState,
        dep: ViewDep,
        kind: FootprintKind,
        field_or_target: u32,
    ) {
        let Some(node) = state.nodes.get(dep.node.0 as usize) else {
            return;
        };
        match node.origin {
            ResourceOrigin::Param(idx) => {
                self.record_footprint_guarded(
                    FootprintEntry {
                        kind,
                        root_kind: FootprintRootKind::Param,
                        slot: idx,
                        field_or_target,
                    },
                    &state.path_facts,
                );
            }
            ResourceOrigin::EnvParam(idx) => {
                self.record_footprint_guarded(
                    FootprintEntry {
                        kind,
                        root_kind: FootprintRootKind::EnvParam,
                        slot: idx,
                        field_or_target,
                    },
                    &state.path_facts,
                );
            }
            ResourceOrigin::GlobalStatic(decl) => {
                self.record_footprint_guarded(
                    FootprintEntry {
                        kind,
                        root_kind: FootprintRootKind::GlobalStatic,
                        slot: decl.0,
                        field_or_target,
                    },
                    &state.path_facts,
                );
            }
            ResourceOrigin::RootRegion(root) => {
                self.record_footprint_guarded(
                    FootprintEntry {
                        kind,
                        root_kind: FootprintRootKind::RootRegion,
                        slot: root as u32,
                        field_or_target,
                    },
                    &state.path_facts,
                );
            }
            ResourceOrigin::Local(_)
            | ResourceOrigin::Temporary(_)
            | ResourceOrigin::HeapAlloc(_)
            | ResourceOrigin::Constant => {
                // Non-escaping private local storage / constant reads stay internal to the body!
            }
        }
    }

    fn check_dep_valid(&mut self, state: &TwoGraphState, dep: ViewDep, use_expr: ExprId) {
        let Some(node) = state.nodes.get(dep.node.0 as usize) else {
            return;
        };
        if let AliveState::Dead { kill_expr } = node.alive {
            self.emit_error(
                use_expr,
                diag_code::USE_AFTER_KILL,
                format!(
                    "memory view (origin e{}) used after its target resource was killed at e{}",
                    dep.origin_expr.0, kill_expr.0
                ),
            );
            return;
        }
        if dep.generation != node.generation {
            self.emit_error(
                use_expr,
                diag_code::USE_AFTER_KILL,
                format!(
                    "stale-generation memory view (origin e{}, gen {} != current gen {})",
                    dep.origin_expr.0, dep.generation, node.generation
                ),
            );
            return;
        }
        if let Some(ig) = dep.interior_generation {
            if ig != node.interior_generation {
                self.emit_error(
                    use_expr,
                    diag_code::USE_AFTER_KILL,
                    format!(
                        "stale-generation memory view (origin e{}, gen {} != current gen {})",
                        dep.origin_expr.0, ig, node.interior_generation
                    ),
                );
                return;
            }
        }
        if dep.strength == DepStrength::LayoutStable && dep.layout_epoch != node.layout_epoch {
            self.emit_error(
                use_expr,
                diag_code::LAYOUT_INVALIDATED,
                format!(
                    "variant payload view (origin e{}) invalidated by overwriting enclosing enum",
                    dep.origin_expr.0
                ),
            );
        }
    }

    fn verify_return_deps(&mut self, state: &TwoGraphState, deps: &[ViewDep], ret_expr: ExprId) {
        let ret_ty = if ret_expr.is_some() && ret_expr.index() < self.body.tys.cores.len() {
            self.body.tys.cores[ret_expr.index()]
        } else {
            TermId::VOID
        };
        let returns_view_carrier = type_may_carry_view(self.pt.fcu, ret_ty);
        let returns_local_escape_carrier =
            returns_view_carrier || type_may_contain_closure(self.pt.fcu, ret_ty, 0);
        for &dep in deps {
            let Some(node) = state.nodes.get(dep.node.0 as usize) else {
                continue;
            };
            if let ResourceOrigin::Local(l) = node.origin {
                if returns_local_escape_carrier {
                    // Returning a pointer/view into this function's local storage is always
                    // `E7306 LocalAddressEscape` (whether via `return` or block tail after scope exit).
                    self.emit_error(
                        ret_expr,
                        diag_code::LOCAL_ADDRESS_ESCAPE,
                        format!(
                            "pointer or view to local storage %{} (origin e{}) escapes function scope",
                            l.0, dep.origin_expr.0
                        ),
                    );
                }
                continue;
            }
            if let ResourceOrigin::Temporary(texpr) = node.origin {
                if returns_local_escape_carrier {
                    self.emit_error(
                        ret_expr,
                        diag_code::LOCAL_ADDRESS_ESCAPE,
                        format!(
                            "pointer or view to temporary value (origin e{}) escapes function scope",
                            texpr.0
                        ),
                    );
                }
                continue;
            }
            if !returns_view_carrier {
                continue;
            }
            self.check_dep_valid(state, dep, ret_expr);
            let Some(node) = state.nodes.get(dep.node.0 as usize) else {
                continue;
            };
            match node.origin {
                ResourceOrigin::Local(_) | ResourceOrigin::Temporary(_) => {
                    unreachable!("handled above")
                }
                ResourceOrigin::Param(idx) => {
                    if let Some(cap) = self.param_captured.get_mut(idx as usize) {
                        *cap = true;
                    }
                    let edge = ReachabilityEdge {
                        source_kind: ReachSourceKind::Param,
                        strength: dep.strength,
                        param_slot: idx,
                        field_index: dep.field,
                    };
                    if !self.output.reachability.contains(&edge) {
                        self.output.reachability.push(edge);
                    }
                }
                ResourceOrigin::EnvParam(idx) => {
                    let edge = ReachabilityEdge {
                        source_kind: ReachSourceKind::EnvParam,
                        strength: dep.strength,
                        param_slot: idx,
                        field_index: dep.field,
                    };
                    if !self.output.reachability.contains(&edge) {
                        self.output.reachability.push(edge);
                    }
                }
                ResourceOrigin::GlobalStatic(decl) => {
                    let edge = ReachabilityEdge {
                        source_kind: ReachSourceKind::Global,
                        strength: dep.strength,
                        param_slot: decl.0,
                        field_index: dep.field,
                    };
                    if !self.output.reachability.contains(&edge) {
                        self.output.reachability.push(edge);
                    }
                }
                ResourceOrigin::Constant => {
                    let edge = ReachabilityEdge {
                        source_kind: ReachSourceKind::Constant,
                        strength: DepStrength::Alive,
                        param_slot: 0,
                        field_index: FootprintEntry::WHOLE_SLOT,
                    };
                    if !self.output.reachability.contains(&edge) {
                        self.output.reachability.push(edge);
                    }
                }
                ResourceOrigin::HeapAlloc(_) | ResourceOrigin::RootRegion(MemoryRootKind::Heap) => {
                    let edge = ReachabilityEdge {
                        source_kind: ReachSourceKind::Heap,
                        strength: dep.strength,
                        param_slot: 0,
                        field_index: dep.field,
                    };
                    if !self.output.reachability.contains(&edge) {
                        self.output.reachability.push(edge);
                    }
                }
                ResourceOrigin::RootRegion(_) => {}
            }
        }
    }

    fn eval_expr(&mut self, state: &mut TwoGraphState, expr: ExprId) -> DepSet {
        if expr.is_none() || expr.index() >= self.body.node_count() || state.diverged {
            return DepSet::new();
        }
        let out = match self.body.expr_view(expr) {
            // ── Literals & Constants ────────────────────────────────────────
            ExprView::LitStr(_) => {
                let mut deps = DepSet::new();
                insert_dep(
                    &mut deps,
                    ViewDep {
                        node: state.constant_node,
                        generation: 0,
                        interior_generation: None,
                        layout_epoch: 0,
                        field: FootprintEntry::WHOLE_SLOT,
                        strength: DepStrength::Alive,
                        origin_expr: expr,
                    },
                );
                deps
            }
            ExprView::Unit
            | ExprView::LitBool(_)
            | ExprView::LitChar(_)
            | ExprView::LitF16(_)
            | ExprView::LitBf16(_)
            | ExprView::LitF32(_)
            | ExprView::LitF64(_)
            | ExprView::LitI64(_)
            | ExprView::LitU64(_)
            | ExprView::LitSym(_)
            | ExprView::LitTerm(_)
            | ExprView::LitPendingNum { .. }
            | ExprView::Function(_)
            | ExprView::TypeValue(_)
            | ExprView::ComptimeValue(_)
            | ExprView::StagedValue(_)
            | ExprView::OptionalAbsent
            | ExprView::VariantUnit { .. }
            | ExprView::FunctionInstance { .. }
            | ExprView::TraitMethod { .. }
            | ExprView::AssociatedValue { .. }
            | ExprView::MemoryViewEmpty
            | ExprView::Unknown(_, _) => DepSet::new(),

            ExprView::MemoryViewRoot(root) => {
                let mut deps = DepSet::new();
                let nid = state.root_region_nodes[root as usize];
                insert_dep(
                    &mut deps,
                    ViewDep {
                        node: nid,
                        generation: state.nodes[nid.0 as usize].generation,
                        interior_generation: None,
                        layout_epoch: state.nodes[nid.0 as usize].layout_epoch,
                        field: FootprintEntry::WHOLE_SLOT,
                        strength: DepStrength::Alive,
                        origin_expr: expr,
                    },
                );
                deps
            }

            // ── Locals ──────────────────────────────────────────────────────
            ExprView::Local(local) => {
                let mut deps = state
                    .local_deps
                    .get(local.index())
                    .cloned()
                    .unwrap_or_default();
                let is_ptr_or_view = self.body.locals.get(local.index()).is_some_and(|m| {
                    type_is_pointer(self.pt.fcu, m.ty.core) || m.ty.core == TermId::STR
                });
                if !is_ptr_or_view {
                    deps.retain(|d| d.strength != DepStrength::LayoutStable);
                }
                deps
            }

            // ── Control flow & blocks ───────────────────────────────────────
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                state.push_scope();
                let saved_temps = std::mem::take(&mut state.stmt_temps);
                for stmt in statements.iter() {
                    self.eval_expr(state, stmt);
                    state.kill_stmt_temps(stmt);
                    if state.diverged {
                        break;
                    }
                }
                let res = if !state.diverged && result.is_some() {
                    self.eval_expr(state, result)
                } else {
                    DepSet::new()
                };
                state.kill_stmt_temps(expr);
                state.stmt_temps = saved_temps;
                self.exit_top_scope_with_dropck(state, expr);
                res
            }

            ExprView::Let { binding, value } => {
                let val_deps = self.eval_expr(state, value);
                if !state.diverged {
                    state.declare_local(binding);
                    if let Some(slot) = state.local_deps.get_mut(binding.index()) {
                        *slot = val_deps;
                    }
                }
                DepSet::new()
            }

            ExprView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                let scrutinee_deps = self.eval_expr(state, value);
                let scrutinee_node = self.resolve_expr_local_node(state, value);
                let scrutinee_is_ptr = value.is_some()
                    && value.index() < self.body.node_count()
                    && type_is_pointer(self.pt.fcu, self.body.ty(value).core);
                if state.diverged {
                    return DepSet::new();
                }
                let mut otherwise_state = state.clone();
                self.bind_pattern_deps(
                    state,
                    pattern,
                    &scrutinee_deps,
                    scrutinee_node,
                    scrutinee_is_ptr,
                    false,
                    expr,
                );
                if guard.is_some() {
                    self.eval_expr(state, guard);
                }
                if otherwise.is_some() {
                    self.eval_expr(&mut otherwise_state, otherwise);
                    if !otherwise_state.diverged {
                        state.join_from(&otherwise_state);
                    }
                }
                DepSet::new()
            }

            ExprView::AssignLocal { root, value } => {
                let val_deps = self.eval_expr(state, value);
                if !state.diverged {
                    state.clear_path_fact(root);
                    // Whole-enum overwrite invalidates all prior `LayoutStable` payload views!
                    if let Some(&nid) = state.local_nodes.get(root.index()) {
                        if state.nodes[nid.0 as usize].is_enum {
                            state.invalidate_layout(nid);
                        }
                    }
                    if let Some(slot) = state.local_deps.get_mut(root.index()) {
                        *slot = val_deps;
                    }
                }
                DepSet::new()
            }

            ExprView::AssignPlace { place, value } => {
                let val_deps = self.eval_expr(state, value);
                if !state.diverged {
                    if let Some(slot) = state.local_deps.get_mut(place.root.index()) {
                        union_deps(slot, &val_deps);
                    }
                }
                DepSet::new()
            }

            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.eval_expr(state, condition);
                if state.diverged {
                    return DepSet::new();
                }
                let mut then_state = state.clone();
                let mut else_state = state.clone();
                if let Some((cond_local, cond_val)) = self.extract_bool_fact(condition) {
                    then_state.set_path_fact(cond_local, cond_val);
                    else_state.set_path_fact(cond_local, !cond_val);
                }
                let then_deps = self.eval_expr(&mut then_state, then_branch);
                let else_deps = if else_branch.is_some() {
                    self.eval_expr(&mut else_state, else_branch)
                } else {
                    DepSet::new()
                };
                match (then_state.diverged, else_state.diverged) {
                    (true, true) => {
                        state.diverged = true;
                        DepSet::new()
                    }
                    (true, false) => {
                        *state = else_state;
                        else_deps
                    }
                    (false, true) => {
                        *state = then_state;
                        then_deps
                    }
                    (false, false) => {
                        *state = then_state;
                        state.join_from(&else_state);
                        let mut out = then_deps;
                        union_deps(&mut out, &else_deps);
                        out
                    }
                }
            }

            ExprView::Match {
                value, arms_raw, ..
            } => {
                let scrutinee_deps = self.eval_expr(state, value);
                let scrutinee_node = self.resolve_expr_local_node(state, value);
                let scrutinee_is_ptr = value.is_some()
                    && value.index() < self.body.node_count()
                    && type_is_pointer(self.pt.fcu, self.body.ty(value).core);
                if state.diverged {
                    return DepSet::new();
                }
                let arms: Vec<_> = ExprView::match_arms(arms_raw).collect();
                let base = state.clone();
                let mut merged_state: Option<TwoGraphState> = None;
                let mut merged_deps = DepSet::new();

                for arm in arms {
                    let mut arm_state = base.clone();
                    arm_state.push_scope();
                    self.bind_pattern_deps(
                        &mut arm_state,
                        arm.pattern,
                        &scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        false,
                        expr,
                    );
                    if arm.guard.is_some() {
                        self.eval_expr(&mut arm_state, arm.guard);
                    }
                    let arm_deps = self.eval_expr(&mut arm_state, arm.body);
                    self.exit_top_scope_with_dropck(&mut arm_state, arm.body);
                    if !arm_state.diverged {
                        union_deps(&mut merged_deps, &arm_deps);
                        if let Some(ref mut acc) = merged_state {
                            acc.join_from(&arm_state);
                        } else {
                            merged_state = Some(arm_state);
                        }
                    }
                }

                if let Some(s) = merged_state {
                    *state = s;
                } else {
                    state.diverged = true;
                }
                merged_deps
            }

            ExprView::Loop { body, .. } => {
                // Bounded 2-round abstract pass over loop body so loop-carried kills & writes
                // propagate across iterations without diverging.
                let mut loop_state = state.clone();
                for _ in 0..2 {
                    let mut iter_state = loop_state.clone();
                    iter_state.push_scope();
                    self.eval_expr(&mut iter_state, body);
                    self.exit_top_scope_with_dropck(&mut iter_state, body);
                    loop_state.join_from(&iter_state);
                }
                state.join_from(&loop_state);
                DepSet::new()
            }

            ExprView::Break(_) | ExprView::Continue(_) => {
                state.diverged = true;
                DepSet::new()
            }

            ExprView::Return(val) => {
                let ret_deps = self.eval_expr(state, val);
                if !state.diverged {
                    self.verify_return_deps(state, &ret_deps, expr);
                }
                state.diverged = true;
                DepSet::new()
            }

            ExprView::Discard(inner) => {
                self.eval_expr(state, inner);
                DepSet::new()
            }

            ExprView::UnsafeScope(inner) => {
                self.unsafe_depth += 1;
                let deps = self.eval_expr(state, inner);
                self.unsafe_depth -= 1;
                deps
            }

            // ── Runtime Pointers (Two-Graph Core Operations) ────────────────
            ExprView::AddressOf(target) => {
                // Distinguish taking address of a local slot (`Local(l)` / `Field(Local(l), f)`)
                // vs taking address of a variant payload bound via `LayoutStable` vs rvalue temp.
                if let Some((local, field_opt)) = self.resolve_root_local(target) {
                    // Check if `local` itself carries a `LayoutStable` enum payload binding or
                    // an already-invalidated borrowed view (e.g. `old_slice.len()` auto-refing
                    // an invalidated `Slice` after `Vec.push` -> `E7302`).
                    if let Some(existing) = state.local_deps.get(local.index()).cloned() {
                        let own_node = state.local_nodes[local.index()];
                        for &d in &existing {
                            if d.node != own_node {
                                if let Some(n) = state.nodes.get(d.node.0 as usize) {
                                    if n.reallocated && d.generation != n.generation {
                                        self.check_dep_valid(state, d, expr);
                                    }
                                }
                            }
                        }
                        let layout_deps: DepSet = existing
                            .iter()
                            .copied()
                            .filter(|d| d.strength == DepStrength::LayoutStable)
                            .collect();
                        if !layout_deps.is_empty() {
                            return layout_deps;
                        }
                    }
                    let nid = state.local_nodes[local.index()];
                    let node = &state.nodes[nid.0 as usize];
                    let mut out = DepSet::new();
                    insert_dep(
                        &mut out,
                        ViewDep {
                            node: nid,
                            generation: node.generation,
                            interior_generation: None,
                            layout_epoch: node.layout_epoch,
                            field: field_opt.unwrap_or(FootprintEntry::WHOLE_SLOT),
                            strength: DepStrength::Alive,
                            origin_expr: expr,
                        },
                    );
                    out
                } else {
                    let inner_deps = self.eval_expr(state, target);
                    if is_rvalue_temp_target(self.body, target) {
                        let tid = state.alloc_temp_node(expr);
                        let mut out = DepSet::new();
                        insert_dep(
                            &mut out,
                            ViewDep {
                                node: tid,
                                generation: 0,
                                interior_generation: None,
                                layout_epoch: 0,
                                field: FootprintEntry::WHOLE_SLOT,
                                strength: DepStrength::Alive,
                                origin_expr: expr,
                            },
                        );
                        out
                    } else {
                        inner_deps
                    }
                }
            }

            ExprView::ConstAddress { value, .. } => {
                self.eval_expr(state, value);
                let mut out = DepSet::new();
                insert_dep(
                    &mut out,
                    ViewDep {
                        node: state.constant_node,
                        generation: 0,
                        interior_generation: None,
                        layout_epoch: 0,
                        field: FootprintEntry::WHOLE_SLOT,
                        strength: DepStrength::Alive,
                        origin_expr: expr,
                    },
                );
                out
            }

            ExprView::StaticAddress(decl) => {
                if let Some(st) = self.pt.fcu.decls.statics.get(decl.0) {
                    if st.volatile {
                        self.output.clears_no_sync = true;
                    }
                }
                if let Some(meta) = self.provider.resolve_meta(self.pt.fcu, decl) {
                    if meta.flags.contains(DeclFlags::VOLATILE) {
                        self.output.clears_no_sync = true;
                    }
                }
                let nid = state.get_or_alloc_static(decl);
                let node = &state.nodes[nid.0 as usize];
                let mut out = DepSet::new();
                insert_dep(
                    &mut out,
                    ViewDep {
                        node: nid,
                        generation: node.generation,
                        interior_generation: None,
                        layout_epoch: node.layout_epoch,
                        field: FootprintEntry::WHOLE_SLOT,
                        strength: DepStrength::Alive,
                        origin_expr: expr,
                    },
                );
                out
            }

            ExprView::ReadPtr(pointer) => {
                let ptr_deps = self.eval_expr(state, pointer);
                if ptr_deps.is_empty() {
                    // Pointer provenance is unknown (e.g., extracted from a by-value aggregate
                    // or reconstructed from an address): conservatively record `ReadOnly` so
                    // LLVM never attributes `memory(none)` and DSEs caller writes.
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                    self.output.purity_tier =
                        join_purity_tier(self.output.purity_tier, PurityTier::P3);
                } else {
                    for &dep in &ptr_deps {
                        self.check_dep_valid(state, dep, expr);
                        self.record_access_for_dep(state, dep, FootprintKind::Read);
                        if self.unsafe_depth == 0
                            && let Some(node) = state.nodes.get(dep.node.0 as usize)
                            && let ResourceOrigin::GlobalStatic(decl) = node.origin
                            && !state.initialized_statics.contains(&decl)
                            && let Some(st) = self.pt.fcu.decls.statics.get(decl.0)
                            && st.init == TermId::ANY_TYPE
                            && !self
                                .provider
                                .resolve_meta(self.pt.fcu, decl)
                                .is_some_and(|m| m.flags.contains(DeclFlags::C_ABI))
                        {
                            self.emit_error(
                                expr,
                                diag_code::USE_BEFORE_INIT,
                                "cannot read uninitialized `static` storage in safe code",
                            );
                        }
                    }
                }
                // Reading a scalar value detaches provenance; reading a pointer-typed field
                // conservatively preserves target deps if result type is a pointer/view.
                let res_ty = self.body.ty(expr).core;
                if type_is_pointer(self.pt.fcu, res_ty) || res_ty == TermId::STR {
                    ptr_deps
                } else {
                    DepSet::new()
                }
            }

            ExprView::WritePtr { pointer, value } => {
                let ptr_deps = self.eval_expr(state, pointer);
                let val_deps = self.eval_expr(state, value);
                if ptr_deps.is_empty() {
                    self.output.memory_effect = MemoryEffect::Unknown;
                    self.output.purity_tier = PurityTier::P0;
                }
                for &dep in &ptr_deps {
                    self.check_dep_valid(state, dep, expr);
                    self.record_access_for_dep(state, dep, FootprintKind::Write);
                    let node_info = state
                        .nodes
                        .get(dep.node.0 as usize)
                        .map(|n| (n.is_enum, n.origin));
                    if let Some((is_enum, origin)) = node_info {
                        let target_is_external = !matches!(
                            origin,
                            ResourceOrigin::Local(_) | ResourceOrigin::Temporary(_)
                        );
                        if let ResourceOrigin::GlobalStatic(decl) = origin {
                            state.initialized_statics.insert(decl);
                        }
                        if let ResourceOrigin::Local(loc) = origin
                            && let Some(slot) = state.local_deps.get_mut(loc.index())
                        {
                            union_deps(slot, &val_deps);
                        }
                        if is_enum
                            && dep.strength != DepStrength::LayoutStable
                            && dep.field == FootprintEntry::WHOLE_SLOT
                        {
                            state.invalidate_layout(dep.node);
                        }
                        if target_is_external {
                            for &vdep in &val_deps {
                                if let Some(vnode) = state.nodes.get(vdep.node.0 as usize) {
                                    if let ResourceOrigin::Local(l) = vnode.origin {
                                        self.emit_error(
                                            expr,
                                            diag_code::LOCAL_ADDRESS_ESCAPE,
                                            format!(
                                                "writing address of local %{} into external storage escapes scope",
                                                l.0
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                DepSet::new()
            }

            ExprView::PtrField { pointer, index, .. }
            | ExprView::PtrAnonField { pointer, index, .. } => {
                let mut ptr_deps = self.eval_expr(state, pointer);
                for d in &mut ptr_deps {
                    d.field = index;
                }
                ptr_deps
            }

            // ── Spec-layer Memory Operations & Disjointness ─────────────────
            ExprView::MemSpecUnary { op, operand } => {
                let deps = self.eval_expr(state, operand);
                match op {
                    MemSpecUnaryOp::CellView
                    | MemSpecUnaryOp::StrView
                    | MemSpecUnaryOp::AddrPtr => deps,
                }
            }

            ExprView::MemRefCellView { target, range } => {
                let deps = self.eval_expr(state, target);
                self.eval_expr(state, range);
                deps
            }

            ExprView::MemViewUnion(views) => {
                let mut out = DepSet::new();
                for v in views.iter() {
                    let d = self.eval_expr(state, v);
                    union_deps(&mut out, &d);
                }
                out
            }

            ExprView::MemEffectAtomic { kind, view, target } => {
                let view_deps = if view.is_some() {
                    self.eval_expr(state, view)
                } else {
                    DepSet::new()
                };
                let target_deps = if target.is_some() {
                    self.eval_expr(state, target)
                } else {
                    DepSet::new()
                };
                self.apply_atomic_mem_effect(state, kind, &view_deps, &target_deps, expr);
                DepSet::new()
            }

            ExprView::MemEffectJoin(left, right) => {
                self.eval_expr(state, left);
                self.eval_expr(state, right);
                DepSet::new()
            }

            ExprView::MemSeparated(left, right) => {
                let l_deps = self.eval_expr(state, left);
                let r_deps = self.eval_expr(state, right);
                self.verify_separated(state, &l_deps, &r_deps, expr);
                DepSet::new()
            }

            ExprView::AssertReachability { value, targets } => {
                let val_deps = self.eval_expr(state, value);
                let mut allowed = DepSet::new();
                for t in targets.iter() {
                    let td = self.eval_expr(state, t);
                    union_deps(&mut allowed, &td);
                }
                for &vd in &val_deps {
                    let covered = allowed.iter().any(|ad| ad.node == vd.node);
                    if !covered {
                        self.emit_error(
                            expr,
                            diag_code::LOCAL_REACHABILITY_VIOLATION,
                            format!(
                                "value dependency (origin e{}) is not covered by declared `&r T` reachability targets",
                                vd.origin_expr.0
                            ),
                        );
                    }
                }
                val_deps
            }

            // ── Calls, Dynamic Dispatch, Intrinsics & Algebraic Effects ─────
            ExprView::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                let mut arg_deps: SmallVec<[DepSet; 6]> = SmallVec::new();
                for arg in arguments.iter() {
                    arg_deps.push(self.eval_expr(state, arg.value));
                }
                for e in env_arguments.iter() {
                    self.eval_expr(state, e);
                }
                self.eval_call(state, expr, callee, &arg_deps)
            }

            ExprView::CallSimple { callee, arguments } => {
                let mut arg_deps: SmallVec<[DepSet; 6]> = SmallVec::new();
                for arg in arguments.iter() {
                    arg_deps.push(self.eval_expr(state, arg));
                }
                self.eval_call(state, expr, callee, &arg_deps)
            }

            ExprView::DynCall {
                receiver,
                member,
                arguments,
                ..
            } => {
                self.eval_expr(state, receiver);
                for arg in arguments.iter() {
                    self.eval_expr(state, arg.value);
                }
                self.output.has_dynamic_call = true;
                self.output.clears_terminates = true;
                self.output.callee_stack_bound = StackBoundKind::Unbounded;
                self.output.memory_effect = MemoryEffect::Unknown;
                self.output.purity_tier = PurityTier::P0;
                self.output.callsite_behaviors.push(CallsiteBehaviorEntry {
                    expr_id: expr.0,
                    flags: CallsiteBehaviorFlags::INDIRECT_OR_DYN,
                    target_id: member.0,
                });
                DepSet::new()
            }

            ExprView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
            } => {
                let mut all_inp_deps = DepSet::new();
                for inp in inputs.iter() {
                    let deps = self.eval_expr(state, inp);
                    for d in deps {
                        insert_dep(&mut all_inp_deps, d);
                    }
                }
                let mark_inputs_captured = |param_captured: &mut [bool]| {
                    for dep in &all_inp_deps {
                        if let Some(node) = state.nodes.get(dep.node.0 as usize)
                            && let ResourceOrigin::Param(idx) = node.origin
                            && let Some(cap) = param_captured.get_mut(idx as usize)
                        {
                            *cap = true;
                        }
                    }
                };

                let is_type_layout_query =
                    family == DeclId(0) && (101..=108).contains(&variant);
                let canon_name = if binding.is_some() || family == DeclId(0x4249_4C54) {
                    self.pt
                        .fcu
                        .pool
                        .try_sym_str(semantic_pool::SymId(variant))
                        .unwrap_or("")
                } else {
                    ""
                };
                let op_short = canon_name.rsplit('.').next().unwrap_or(canon_name);

                let is_syscall = op_short.starts_with("syscall") && op_short.len() == 8;
                let is_system_by_name = is_syscall
                    || canon_name.contains("System.")
                    || matches!(
                        op_short,
                        "open"
                            | "close"
                            | "read"
                            | "write"
                            | "unlink"
                            | "getpid"
                            | "clock_gettime"
                            | "stdout_write"
                            | "stderr_write"
                            | "mmap"
                            | "munmap"
                            | "mprotect"
                            | "resume_raw"
                            | "abort_raw"
                            | "crosses_c_frame"
                            | "origin_thread_id"
                    );
                let is_alloc_by_name =
                    matches!(op_short, "alloc" | "malloc" | "calloc" | "realloc");
                let is_free_by_name = matches!(op_short, "free" | "dealloc" | "realloc" | "munmap");
                let is_sync_by_name = canon_name.contains("Atomic.")
                    || op_short.starts_with("atomic_")
                    || matches!(
                        op_short,
                        "fence"
                            | "compiler_fence"
                            | "cmpxchg"
                            | "cmpxchg_weak"
                            | "volatile_read"
                            | "volatile_write"
                            | "pause"
                            | "rdtsc"
                            | "lfence"
                            | "sfence"
                            | "mfence"
                    );
                let is_abort_by_name = canon_name.contains("Control.")
                    || matches!(
                        op_short,
                        "abort" | "panic" | "trap" | "runtime_abort" | "unreachable"
                    );
                let is_mem_write = op_short.starts_with("storeu_")
                    || op_short.starts_with("storea_")
                    || op_short.starts_with("prefetch")
                    || matches!(
                        op_short,
                        "raw_write"
                            | "ptr_write"
                            | "volatile_write"
                            | "write_unaligned"
                            | "copy"
                            | "copy_nonoverlapping"
                            | "set_bytes"
                    );
                let is_mem_read = op_short.starts_with("loadu_")
                    || op_short.starts_with("loada_")
                    || matches!(
                        op_short,
                        "raw_read"
                            | "ptr_read"
                            | "volatile_read"
                            | "read_unaligned"
                            | "compare_bytes"
                            | "enum_variant_index"
                            | "str_byte"
                            | "symbol_byte"
                    );
                let is_ptr_escape = matches!(
                    op_short,
                    "ptr_addr" | "raw_ptr" | "ptr_cast" | "borrow_str" | "enum_variant_field_ptr"
                );
                let is_known_pure_value_op = is_type_layout_query
                    || matches!(
                        op_short,
                        // Pointer arithmetic / aggregate / string view / conversion ops
                        "raw_ptr"
                            | "ptr_addr"
                            | "ptr_cast"
                            | "borrow_str"
                            | "uninit"
                            | "zeroed"
                            | "manually_drop_wrap"
                            | "manually_drop_unwrap"
                            | "str_byte_length"
                            | "symbol_byte_length"
                            | "str_slice"
                            | "integer_representation"
                            | "try_integer_convert"
                            | "char_from_u32"
                            | "char_to_u32"
                            | "field_ptr"
                            | "field_value"
                            | "tuple_append"
                            | "construct_struct"
                            | "construct_enum"
                            | "enum_variant_field_ptr"
                            // Integer / bit / float math ops
                            | "wrapping_add"
                            | "wrapping_sub"
                            | "wrapping_mul"
                            | "bit_and"
                            | "bit_or"
                            | "bit_xor"
                            | "wrapping_shl"
                            | "shl"
                            | "wrapping_shr"
                            | "shr"
                            | "ctlz"
                            | "cttz"
                            | "ctpop"
                            | "bswap"
                            | "bitreverse"
                            | "fshl"
                            | "fshr"
                            | "add_sat"
                            | "sub_sat"
                            | "add_overflow"
                            | "sub_overflow"
                            | "mul_overflow"
                            | "mul_high"
                            | "min"
                            | "max"
                            | "abs"
                            | "sqrt"
                            | "floor"
                            | "ceil"
                            | "trunc"
                            | "round"
                            | "roundeven"
                            | "rint"
                            | "nearbyint"
                            | "sin"
                            | "cos"
                            | "exp"
                            | "exp2"
                            | "log"
                            | "log2"
                            | "log10"
                            | "fma"
                            | "copysign"
                            | "pow"
                            | "minimum"
                            | "maximum"
                            | "minimumnum"
                            | "maximumnum"
                            | "isnan"
                            | "isfinite"
                            | "isinf"
                            | "signbit"
                            | "isnormal"
                            | "issubnormal"
                            | "powi"
                            | "ldexp"
                            | "tan"
                            | "asin"
                            | "acos"
                            | "atan"
                            | "sinh"
                            | "cosh"
                            | "tanh"
                            | "asinh"
                            | "acosh"
                            | "atanh"
                            | "cbrt"
                            | "expm1"
                            | "log1p"
                            | "erf"
                            | "erfc"
                            | "tgamma"
                            | "lgamma"
                            | "atan2"
                            | "hypot"
                            | "fdim"
                            | "nextafter"
                            | "lgamma_sign"
                            | "remquo_rem"
                            | "remquo_quo"
                            // Pure BMI / PCLMUL / SIMD register-only lane ops
                            | "tzcnt64"
                            | "blsr64"
                            | "blsi64"
                            | "pext64"
                            | "pdep64"
                            | "clmul_prefix_xor"
                            | "pclmulqdq"
                            | "splat_epi8"
                            | "splat_epi8_256"
                            | "splat_epi32"
                            | "splat_epi64"
                            | "vmovb2m"
                            | "vpcmpeqb_mask"
                            | "vpcmpltu8_mask"
                            | "vpcmpgtu8_mask"
                            | "vpcmpgtb_mask"
                            | "pcmpeqb"
                            | "pcmpeqb_256"
                            | "vpcmpeqb"
                            | "pcmpgtb"
                            | "pcmpgtb_256"
                            | "vpcmpgtb"
                            | "pcmpltu8"
                            | "pcmpltu8_256"
                            | "vpcmpltu8"
                            | "pand"
                            | "pand_256"
                            | "vpand"
                            | "vpandq"
                            | "por"
                            | "por_256"
                            | "vpor"
                            | "vporq"
                            | "pxor"
                            | "pxor_256"
                            | "vpxor"
                            | "vpxorq"
                            | "pandn"
                            | "pandn_256"
                            | "vpandn"
                            | "paddb"
                            | "paddb_256"
                            | "vpaddb"
                            | "psubb"
                            | "psubb_256"
                            | "vpsubb"
                            | "pminub"
                            | "vpminub"
                            | "pmaxub"
                            | "vpmaxub"
                            | "pmovmskb"
                            | "pmovmskb_256"
                            | "vpmovmskb"
                            | "pshufb"
                            | "pshufb_256"
                            | "vpshufb"
                            | "psrl_nibble"
                            | "psrl_nibble_256"
                            | "vpsrl_nibble"
                            | "paddd"
                            | "vpaddd"
                            | "psubd"
                            | "vpsubd"
                            | "addpd"
                            | "vaddpd"
                            | "subpd"
                            | "vsubpd"
                            | "mulpd"
                            | "vmulpd"
                            | "divpd"
                            | "vdivpd"
                    );

                let mut classified = false;
                if self.provider.is_system_intrinsic(family, variant, binding) {
                    classified = true;
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.memory_effect = MemoryEffect::Unknown;
                    self.output.clears_no_sync = true;
                    self.record_footprint_guarded(
                        FootprintEntry {
                            kind: FootprintKind::System,
                            root_kind: FootprintRootKind::RootRegion,
                            slot: MemoryRootKind::External as u32,
                            field_or_target: FootprintEntry::WHOLE_SLOT,
                        },
                        &state.path_facts,
                    );
                }
                if is_system_by_name {
                    classified = true;
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.memory_effect = MemoryEffect::Unknown;
                    self.output.clears_no_sync = true;
                }
                if self.provider.is_alloc_intrinsic(family, variant, binding) {
                    self.output.memory_effect = MemoryEffect::Unknown;
                    let heap_id = state.alloc_heap_node(expr);
                    self.record_footprint_guarded(
                        FootprintEntry {
                            kind: FootprintKind::Alloc,
                            root_kind: FootprintRootKind::RootRegion,
                            slot: MemoryRootKind::Heap as u32,
                            field_or_target: FootprintEntry::WHOLE_SLOT,
                        },
                        &state.path_facts,
                    );
                    let mut out = DepSet::new();
                    insert_dep(
                        &mut out,
                        ViewDep {
                            node: heap_id,
                            generation: 0,
                            interior_generation: None,
                            layout_epoch: 0,
                            field: FootprintEntry::WHOLE_SLOT,
                            strength: DepStrength::Alive,
                            origin_expr: expr,
                        },
                    );
                    return out;
                }
                if is_alloc_by_name {
                    classified = true;
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::Unknown);
                }
                if self.provider.is_free_intrinsic(family, variant, binding) || is_free_by_name {
                    classified = true;
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.clears_no_free = true;
                    self.output.memory_effect = MemoryEffect::Unknown;
                }
                if self.provider.is_sync_intrinsic(family, variant, binding) || is_sync_by_name {
                    classified = true;
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.clears_no_sync = true;
                    self.output.memory_effect = MemoryEffect::Unknown;
                }
                if self
                    .provider
                    .is_abort_or_trap_intrinsic(family, variant, binding)
                    || is_abort_by_name
                {
                    classified = true;
                    self.output.clears_no_trap = true;
                    self.output.memory_effect = MemoryEffect::Unknown;
                }
                if is_mem_write {
                    classified = true;
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.memory_effect = MemoryEffect::Unknown;
                } else if op_short == "enum_variant_index" {
                    classified = true;
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::ArgMemRead);
                } else if is_mem_read {
                    classified = true;
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                }
                if is_ptr_escape {
                    mark_inputs_captured(&mut self.param_captured);
                }
                // Soundness default: never assume an unrecognized intrinsic is memory-free.
                if !classified && !is_known_pure_value_op {
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.memory_effect = MemoryEffect::Unknown;
                }
                DepSet::new()
            }

            ExprView::EffectRequest {
                operation,
                abi,
                arguments,
                ..
            } => {
                for a in arguments.iter() {
                    self.eval_expr(state, a);
                }
                if !self
                    .output
                    .observed_effects
                    .contains(&operation.declaration)
                {
                    self.output.observed_effects.push(operation.declaration);
                }
                let mut cflags = CallsiteBehaviorFlags::empty();
                match abi {
                    EffectAbi::Direct | EffectAbi::DirectPassing => {
                        cflags |= CallsiteBehaviorFlags::DIRECT_EFFECT;
                    }
                    EffectAbi::Capturing | EffectAbi::Async => {
                        cflags |= CallsiteBehaviorFlags::NON_DIRECT_EFFECT;
                        self.output.has_non_direct_effect = true;
                        self.output.callee_stack_bound = StackBoundKind::Unbounded;
                    }
                }
                self.output.callsite_behaviors.push(CallsiteBehaviorEntry {
                    expr_id: expr.0,
                    flags: cflags,
                    target_id: operation.declaration.0,
                });
                DepSet::new()
            }

            ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                let res = self.eval_expr(state, computation);
                for h in handlers.iter() {
                    if matches!(h.abi, EffectAbi::Capturing | EffectAbi::Async) {
                        self.output.has_non_direct_effect = true;
                    }
                    for arm in h.arms() {
                        let mut arm_state = state.clone();
                        if arm.guard.is_some() {
                            self.eval_expr(&mut arm_state, arm.guard);
                        }
                        self.eval_expr(&mut arm_state, arm.body);
                    }
                }
                res
            }

            ExprView::EffectComputation { body, .. } => {
                let mut inner = state.clone();
                self.eval_expr(&mut inner, body)
            }

            ExprView::EffectRun { computation, .. }
            | ExprView::EffectResume(computation)
            | ExprView::OptionalPresent(computation)
            | ExprView::ErrorConvert {
                value: computation, ..
            } => self.eval_expr(state, computation),

            // ── Aggregates & Field Projections ──────────────────────────────
            ExprView::Tuple(items)
            | ExprView::Array(items)
            | ExprView::TypeList(items)
            | ExprView::AnonRecord(items) => {
                let mut out = DepSet::new();
                for it in items.iter() {
                    let d = self.eval_expr(state, it);
                    union_deps(&mut out, &d);
                }
                out
            }

            ExprView::Record { fields, .. } | ExprView::Variant { fields, .. } => {
                let mut out = DepSet::new();
                for f in fields.iter() {
                    let d = self.eval_expr(state, f);
                    union_deps(&mut out, &d);
                }
                out
            }

            ExprView::Object(entries) => {
                let mut out = DepSet::new();
                for e in entries.iter() {
                    let d = self.eval_expr(state, e.value);
                    union_deps(&mut out, &d);
                }
                out
            }

            ExprView::Field { value, index, .. } | ExprView::AnonField { value, index, .. } => {
                let mut deps = self.eval_expr(state, value);
                for d in &mut deps {
                    if d.field == FootprintEntry::WHOLE_SLOT {
                        d.field = index;
                    }
                }
                deps
            }

            ExprView::NamedField { value, .. } => self.eval_expr(state, value),

            ExprView::Closure { body, captures, .. } => {
                let mut cap_deps = DepSet::new();
                for cap in captures.iter() {
                    let d = self.eval_expr(state, cap.initializer);
                    union_deps(&mut cap_deps, &d);
                }
                let mut closure_state = state.clone();
                self.eval_expr(&mut closure_state, body);
                cap_deps
            }

            ExprView::UnaryConv { operand: e, .. } | ExprView::DynCast { value: e, .. } => {
                self.eval_expr(state, e)
            }

            // ── Arithmetic, Logic, BitVec & Misc ────────────────────────────
            ExprView::IntNeg(e)
            | ExprView::FloatNeg(e)
            | ExprView::Not(e)
            | ExprView::BitSlice { value: e, .. }
            | ExprView::TextQuery { subject: e, .. }
            | ExprView::Predicate { condition: e, .. } => {
                self.eval_expr(state, e);
                DepSet::new()
            }

            ExprView::IntBinary { left, right, .. }
            | ExprView::FloatBinary { left, right, .. }
            | ExprView::ScalarEq(left, right)
            | ExprView::TemplateEq(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right)
            | ExprView::BitEq(left, right)
            | ExprView::And(left, right)
            | ExprView::Or(left, right)
            | ExprView::BitIndex(left, right)
            | ExprView::BitConcat(left, right) => {
                self.eval_expr(state, left);
                self.eval_expr(state, right);
                DepSet::new()
            }

            ExprView::BitWindow { value, start, end } => {
                self.eval_expr(state, value);
                self.eval_expr(state, start);
                self.eval_expr(state, end);
                DepSet::new()
            }

            ExprView::BitAssign { value, .. } => {
                self.eval_expr(state, value);
                DepSet::new()
            }

            ExprView::BitUpdate { value, .. } => {
                self.eval_expr(state, value);
                DepSet::new()
            }

            ExprView::BitWritePtr { pointer, value, .. } => {
                let ptr_deps = self.eval_expr(state, pointer);
                self.eval_expr(state, value);
                for &dep in &ptr_deps {
                    self.check_dep_valid(state, dep, expr);
                    self.record_access_for_dep(state, dep, FootprintKind::Write);
                }
                DepSet::new()
            }

            _ => DepSet::new(),
        };
        // Any diverging (`NoReturn` / `TermId::NEVER`) expression terminates the current path
        // so `let ... else { fail() }` never merges the diverging branch back into subsequent
        // live view-borrow state (Issue 0005 #4).
        if self.body.ty(expr).core == TermId::NEVER {
            state.diverged = true;
        }
        out
    }

    fn apply_atomic_mem_effect(
        &mut self,
        state: &mut TwoGraphState,
        kind: AtomicMemoryEffectKind,
        view_deps: &[ViewDep],
        target_deps: &[ViewDep],
        expr: ExprId,
    ) {
        match kind {
            AtomicMemoryEffectKind::Empty => {}
            AtomicMemoryEffectKind::System => {
                self.record_footprint_guarded(
                    FootprintEntry {
                        kind: FootprintKind::System,
                        root_kind: FootprintRootKind::RootRegion,
                        slot: MemoryRootKind::External as u32,
                        field_or_target: FootprintEntry::WHOLE_SLOT,
                    },
                    &state.path_facts,
                );
            }
            AtomicMemoryEffectKind::Read => {
                for &dep in view_deps {
                    self.check_dep_valid(state, dep, expr);
                    self.record_access_for_dep(state, dep, FootprintKind::Read);
                }
            }
            AtomicMemoryEffectKind::Write => {
                for &dep in view_deps {
                    self.check_dep_valid(state, dep, expr);
                    self.record_access_for_dep(state, dep, FootprintKind::Write);
                    let is_enum = state
                        .nodes
                        .get(dep.node.0 as usize)
                        .is_some_and(|n| n.is_enum);
                    if is_enum
                        && dep.strength != DepStrength::LayoutStable
                        && dep.field == FootprintEntry::WHOLE_SLOT
                    {
                        state.invalidate_layout(dep.node);
                    }
                }
            }
            AtomicMemoryEffectKind::Kill => {
                for &dep in view_deps {
                    self.check_dep_valid(state, dep, expr);
                    self.record_access_for_dep(state, dep, FootprintKind::Kill);
                    state.kill_node(dep.node, expr);
                }
            }
            AtomicMemoryEffectKind::Move => {
                for &dep in view_deps {
                    self.record_access_for_dep(state, dep, FootprintKind::Move);
                }
            }
            AtomicMemoryEffectKind::Connect => {
                for &src in view_deps {
                    for &dst in target_deps {
                        if let Some(snode) = state.nodes.get(src.node.0 as usize) {
                            if let ResourceOrigin::Param(s_idx) = snode.origin {
                                let dst_slot =
                                    match state.nodes.get(dst.node.0 as usize).map(|n| n.origin) {
                                        Some(ResourceOrigin::Param(d_idx)) => d_idx,
                                        _ => FootprintEntry::WHOLE_SLOT,
                                    };
                                self.record_footprint_guarded(
                                    FootprintEntry {
                                        kind: FootprintKind::Connect,
                                        root_kind: FootprintRootKind::Param,
                                        slot: s_idx,
                                        field_or_target: dst_slot,
                                    },
                                    &state.path_facts,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn eval_call(
        &mut self,
        state: &mut TwoGraphState,
        call_expr: ExprId,
        callee_expr: ExprId,
        arg_deps: &[DepSet],
    ) -> DepSet {
        let Some(callee_decl) = extract_direct_callee_decl(self.body, callee_expr) else {
            // Indirect / closure function-value call: inspect static function type!
            // A value typed `pure fn(...) -> ...` is statically guaranteed pure (no `system()`,
            // no global writes — at most `ArgMemRead` / `P4` over its pointer/view arguments).
            self.eval_expr(state, callee_expr);
            let callee_ty =
                if callee_expr.is_some() && callee_expr.index() < self.body.tys.cores.len() {
                    self.body.tys.cores[callee_expr.index()]
                } else {
                    TermId::ANY_TYPE
                };
            let is_pure_callee = is_pure_callable_type(self.pt.fcu, callee_ty);
            self.output.has_dynamic_call = true;
            self.output.clears_terminates = true;
            self.output.clears_no_trap = true;
            self.output.callee_stack_bound = StackBoundKind::Unbounded;
            if is_pure_callee {
                let has_arg_views = arg_deps.iter().any(|d| !d.is_empty());
                let mem = if has_arg_views {
                    MemoryEffect::ArgMemRead
                } else {
                    MemoryEffect::None
                };
                self.output.memory_effect = join_memory_effect(self.output.memory_effect, mem);
                self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P4);
            } else {
                self.output.memory_effect = MemoryEffect::Unknown;
                self.output.purity_tier = PurityTier::P0;
            }
            self.output.callsite_behaviors.push(CallsiteBehaviorEntry {
                expr_id: call_expr.0,
                flags: CallsiteBehaviorFlags::INDIRECT_OR_DYN,
                target_id: u32::MAX,
            });
            return DepSet::new();
        };

        // Check if calling `runtime_abort` (DefaultAllocator OOM path).
        if self.pt.fcu.protocols.runtime_abort_fn == Some(callee_decl) {
            self.output.may_abort_oom = true;
            self.output.clears_no_trap = true;
        }

        let contract = match self
            .oracle
            .resolve_callee(self.pt, self.caller_module, callee_decl)
        {
            Ok(c) => c,
            Err(diag) => {
                if self.output.first_error.is_none() {
                    self.output.first_error = Some(diag);
                }
                self.output.clears_no_trap = true;
                return DepSet::new();
            }
        };

        // Propagate callee flags, purity, stack bound, and text provenance.
        if !contract.flags.contains(VerifyFlags::TERMINATES) {
            self.output.clears_terminates = true;
        }
        if !contract.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND) {
            self.output.clears_no_trap = true;
        }
        if !contract.flags.contains(VerifyFlags::NO_FREE) {
            self.output.clears_no_free = true;
        }
        if !contract.flags.contains(VerifyFlags::NO_SYNC) {
            self.output.clears_no_sync = true;
        }
        if contract.flags.contains(VerifyFlags::MAY_ABORT_OOM) {
            self.output.may_abort_oom = true;
        }
        if contract.flags.contains(VerifyFlags::HAS_NON_DIRECT_EFFECT) {
            self.output.has_non_direct_effect = true;
        }
        if contract.flags.contains(VerifyFlags::HAS_DYNAMIC_CALL) {
            self.output.has_dynamic_call = true;
        }
        if contract.flags.contains(VerifyFlags::HAS_TEXT_PROVENANCE) {
            self.output.has_callee_text_provenance = true;
            self.output
                .callee_text_regions
                .extend(contract.text_regions.iter().copied());
        }

        self.output.callee_stack_bound =
            join_stack_bound_kind(self.output.callee_stack_bound, contract.stack_bound_kind);
        self.output.callee_max_stack_bytes =
            self.output.callee_max_stack_bytes.max(contract.stack_bytes);

        // Record certified per-callsite behavior flags.
        let mut cflags = CallsiteBehaviorFlags::empty();
        if contract.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND) {
            cflags |= CallsiteBehaviorFlags::NO_UNWIND;
        }
        if contract.flags.contains(VerifyFlags::TERMINATES) {
            cflags |= CallsiteBehaviorFlags::WILL_RETURN;
        }
        if matches!(
            contract.memory_effect,
            MemoryEffect::None | MemoryEffect::ArgMemRead | MemoryEffect::ReadOnly
        ) {
            cflags |= CallsiteBehaviorFlags::READ_ONLY;
        }
        if contract.flags.contains(VerifyFlags::NO_FREE) {
            cflags |= CallsiteBehaviorFlags::NO_FREE;
        }
        if contract.flags.contains(VerifyFlags::NO_SYNC) {
            cflags |= CallsiteBehaviorFlags::NO_SYNC;
        }
        self.output.callsite_behaviors.push(CallsiteBehaviorEntry {
            expr_id: call_expr.0,
            flags: cflags,
            target_id: callee_decl.0,
        });

        // Check that no argument passes a previously killed / layout-invalidated view
        // (e.g., `old_view.len()` after `text.ref.push_str(...)` or `old_slice.len()` after `Vec.push`).
        // When an argument passes `local.ref` to a non-writeonly parameter (e.g. `Slice.len(*self)`),
        // also validate any view provenance carried inside `local` (`state.local_deps[local]`)!
        for (slot_idx, deps) in arg_deps.iter().enumerate() {
            let is_writeonly = contract
                .param_contracts
                .get(slot_idx)
                .is_some_and(|pc| pc.ptr_attrs.contains(PointerParamAttrs::WRITEONLY));
            for &adep in deps {
                self.check_dep_valid(state, adep, call_expr);
                if !is_writeonly {
                    if let Some(node) = state.nodes.get(adep.node.0 as usize) {
                        if let ResourceOrigin::Local(loc) = node.origin {
                            if let Some(carried) = state.local_deps.get(loc.index()).cloned() {
                                for cdep in carried {
                                    self.check_dep_valid(state, cdep, call_expr);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Enforce callee `requires separated(a, b)` disjointness obligations at the call site (`E7307`).
        for pair in &contract.separated_pairs {
            if let (Some(la), Some(rb)) = (
                arg_deps.get(pair.param_a as usize),
                arg_deps.get(pair.param_b as usize),
            ) {
                self.verify_separated(state, la, rb, call_expr);
            }
        }

        // Relocate callee footprints from `Param(k)` to caller's actual argument `ViewDep`s!
        // Apply all validity checks and access recordings FIRST, and defer generation/layout
        // invalidations (`Kill` / enum `Write`) until after the loop so a single call with both
        // `Kill(Param(0))` and `Read(Param(0))`/`Write(Param(0))` does not self-invalidate!
        let mut relocated_any_param_only = false;
        let mut written_param_slots: SmallVec<[u32; 4]> = SmallVec::new();
        let mut nodes_to_bump_gen: SmallVec<[ResourceNodeId; 4]> = SmallVec::new();
        let mut nodes_to_bump_interior_gen: SmallVec<[ResourceNodeId; 4]> = SmallVec::new();
        let mut nodes_to_inval_layout: SmallVec<[ResourceNodeId; 4]> = SmallVec::new();
        for fp in &contract.footprint {
            match fp.root_kind {
                FootprintRootKind::Param => {
                    relocated_any_param_only = true;
                    if matches!(fp.kind, FootprintKind::Write | FootprintKind::Kill)
                        && !written_param_slots.contains(&fp.slot)
                    {
                        written_param_slots.push(fp.slot);
                    }
                    if let Some(actuals) = arg_deps.get(fp.slot as usize) {
                        for &adep in actuals {
                            self.check_dep_valid(state, adep, call_expr);
                            let eff_field = if fp.kind == FootprintKind::Kill
                                && fp.field_or_target == INTERIOR_SUBVIEW_FIELD
                            {
                                INTERIOR_SUBVIEW_FIELD
                            } else {
                                adep.field
                            };
                            self.record_access_for_dep_with_field(state, adep, fp.kind, eff_field);
                            if fp.kind == FootprintKind::Kill {
                                if fp.field_or_target == INTERIOR_SUBVIEW_FIELD {
                                    if !nodes_to_bump_interior_gen.contains(&adep.node) {
                                        nodes_to_bump_interior_gen.push(adep.node);
                                    }
                                } else if !nodes_to_bump_gen.contains(&adep.node) {
                                    nodes_to_bump_gen.push(adep.node);
                                }
                            } else if fp.kind == FootprintKind::Write {
                                let is_enum = state
                                    .nodes
                                    .get(adep.node.0 as usize)
                                    .is_some_and(|n| n.is_enum);
                                if is_enum
                                    && adep.strength != DepStrength::LayoutStable
                                    && adep.field == FootprintEntry::WHOLE_SLOT
                                    && !nodes_to_inval_layout.contains(&adep.node)
                                {
                                    nodes_to_inval_layout.push(adep.node);
                                }
                            }
                        }
                    }
                }
                FootprintRootKind::RootRegion
                | FootprintRootKind::GlobalStatic
                | FootprintRootKind::EnvParam
                | FootprintRootKind::ReturnSlot => {
                    self.record_footprint_guarded(*fp, &state.path_facts);
                }
            }
        }
        for nid in nodes_to_bump_gen {
            state.bump_generation(nid);
        }
        for nid in nodes_to_bump_interior_gen {
            state.bump_interior_generation(nid);
        }
        for nid in nodes_to_inval_layout {
            state.invalidate_layout(nid);
        }

        // Container write provenance propagation (`values.ref.push(local.ref)` -> `E7306` on return):
        // when a mutating call writes to a local container argument (`dst_slot`) whose type can
        // structurally store a pointer or view (e.g. `Vec<*i32>`, `Box<*i32>`, struct with `*T`),
        // any non-mutated pointer/view argument's provenance flows into that container local.
        for &dst_slot in &written_param_slots {
            if dst_slot != 0 {
                continue;
            }
            let mut local_targets: SmallVec<[LocalIdx; 4]> = SmallVec::new();
            if let Some(dst_deps) = arg_deps.get(dst_slot as usize) {
                for &adep in dst_deps {
                    if let Some(node) = state.nodes.get(adep.node.0 as usize) {
                        if let ResourceOrigin::Local(loc) = node.origin {
                            let loc_ty = self
                                .body
                                .locals
                                .get(loc.index())
                                .map_or(TermId::VOID, |m| m.ty.core);
                            if type_can_hold_pointer_or_view(self.pt.fcu, loc_ty, 0) {
                                local_targets.push(loc);
                            }
                        }
                    }
                }
            }
            if !local_targets.is_empty() {
                for (other_idx, other_deps) in arg_deps.iter().enumerate() {
                    if other_idx as u32 == dst_slot
                        || other_deps.is_empty()
                        || written_param_slots.contains(&(other_idx as u32))
                    {
                        continue;
                    }
                    for &loc in &local_targets {
                        if let Some(slot_deps) = state.local_deps.get_mut(loc.index()) {
                            for &od in other_deps {
                                insert_dep(slot_deps, od);
                            }
                        }
                    }
                }
            }
        }

        // If callee has non-param-only memory effect (or no explicit footprint entries),
        // fold callee's aggregate `MemoryEffect` and `PurityTier`.
        if !relocated_any_param_only
            || matches!(
                contract.memory_effect,
                MemoryEffect::ReadOnly | MemoryEffect::Unknown
            )
        {
            self.output.memory_effect =
                join_memory_effect(self.output.memory_effect, contract.memory_effect);
            self.output.purity_tier =
                join_purity_tier(self.output.purity_tier, contract.purity_tier);
        } else {
            // Even when all param footprints relocated to private locals, honor callee's purity cap
            // for system/alloc effects if any were not captured in footprint.
            if (contract.purity_tier as u8) <= (PurityTier::P1 as u8) {
                self.output.purity_tier =
                    join_purity_tier(self.output.purity_tier, contract.purity_tier);
            }
        }

        // Relocate callee return `ReachabilityEdge`s onto caller argument `ViewDep`s!
        let mut ret_deps = DepSet::new();
        for edge in &contract.reachability {
            match edge.source_kind {
                ReachSourceKind::Param => {
                    if let Some(actuals) = arg_deps.get(edge.param_slot as usize) {
                        for &adep in actuals {
                            if edge.field_index == DEREF_VALUE_PROVENANCE_FIELD {
                                if let Some(node) = state.nodes.get(adep.node.0 as usize) {
                                    if let ResourceOrigin::Local(loc) = node.origin {
                                        if let Some(carried) = state.local_deps.get(loc.index()) {
                                            for &cdep in carried {
                                                let mut propagated = cdep;
                                                if let Some(cnode) =
                                                    state.nodes.get(cdep.node.0 as usize)
                                                {
                                                    propagated.interior_generation =
                                                        Some(cnode.interior_generation);
                                                }
                                                if edge.strength == DepStrength::LayoutStable {
                                                    propagated.strength = DepStrength::LayoutStable;
                                                }
                                                insert_dep(&mut ret_deps, propagated);
                                            }
                                        }
                                        continue;
                                    }
                                }
                            }
                            let mut propagated = adep;
                            if let Some(node) = state.nodes.get(adep.node.0 as usize) {
                                propagated.interior_generation = Some(node.interior_generation);
                            }
                            if edge.field_index != ReachabilityEdge::WHOLE_SLOT
                                && edge.field_index != DEREF_VALUE_PROVENANCE_FIELD
                            {
                                propagated.field = edge.field_index;
                            }
                            if edge.strength == DepStrength::LayoutStable {
                                propagated.strength = DepStrength::LayoutStable;
                            }
                            insert_dep(&mut ret_deps, propagated);
                        }
                    }
                }
                ReachSourceKind::Constant => {
                    insert_dep(
                        &mut ret_deps,
                        ViewDep {
                            node: state.constant_node,
                            generation: 0,
                            interior_generation: None,
                            layout_epoch: 0,
                            field: FootprintEntry::WHOLE_SLOT,
                            strength: DepStrength::Alive,
                            origin_expr: call_expr,
                        },
                    );
                }
                ReachSourceKind::Global => {
                    let nid = state.get_or_alloc_static(DeclId(edge.param_slot));
                    let node = &state.nodes[nid.0 as usize];
                    insert_dep(
                        &mut ret_deps,
                        ViewDep {
                            node: nid,
                            generation: node.generation,
                            interior_generation: Some(node.interior_generation),
                            layout_epoch: node.layout_epoch,
                            field: edge.field_index,
                            strength: edge.strength,
                            origin_expr: call_expr,
                        },
                    );
                }
                ReachSourceKind::Heap => {
                    let hid = state.alloc_heap_node(call_expr);
                    insert_dep(
                        &mut ret_deps,
                        ViewDep {
                            node: hid,
                            generation: 0,
                            interior_generation: None,
                            layout_epoch: 0,
                            field: edge.field_index,
                            strength: edge.strength,
                            origin_expr: call_expr,
                        },
                    );
                }
                ReachSourceKind::EnvParam => {}
            }
        }
        ret_deps
    }

    fn verify_separated(
        &mut self,
        state: &TwoGraphState,
        left: &[ViewDep],
        right: &[ViewDep],
        expr: ExprId,
    ) {
        for &ld in left {
            for &rd in right {
                let l_orig = state.nodes.get(ld.node.0 as usize).map(|n| n.origin);
                let r_orig = state.nodes.get(rd.node.0 as usize).map(|n| n.origin);
                match (l_orig, r_orig) {
                    (Some(ResourceOrigin::Local(a)), Some(ResourceOrigin::Local(b))) if a != b => {
                        // Distinct local stack slots are provably disjoint.
                    }
                    (Some(ResourceOrigin::Param(a)), Some(ResourceOrigin::Param(b))) => {
                        if a == b {
                            // Same parameter: disjoint only if distinct non-whole fields!
                            let distinct_fields = ld.field != FootprintEntry::WHOLE_SLOT
                                && rd.field != FootprintEntry::WHOLE_SLOT
                                && ld.field != rd.field;
                            if !distinct_fields {
                                self.emit_error(
                                    expr,
                                    diag_code::SEPARATED_UNPROVEN,
                                    format!(
                                        "separated(param {a}, param {b}) falsified: identical root view"
                                    ),
                                );
                            }
                        } else if let Some(pair) = SeparatedPair::canonical(a as u16, b as u16) {
                            if self.assumed_separated.contains(&pair) {
                                if !self.output.separated_pairs.contains(&pair) {
                                    self.output.separated_pairs.push(pair);
                                }
                            } else {
                                self.emit_error(
                                    expr,
                                    diag_code::SEPARATED_UNPROVEN,
                                    format!(
                                        "separated(param {}, param {}) is not proven (add `requires separated(p{}, p{})`)",
                                        pair.param_a, pair.param_b, pair.param_a, pair.param_b
                                    ),
                                );
                            }
                        }
                    }
                    (Some(ResourceOrigin::Local(_)), Some(ResourceOrigin::Param(_)))
                    | (Some(ResourceOrigin::Param(_)), Some(ResourceOrigin::Local(_))) => {
                        // Stack-local storage is always disjoint from caller-passed parameter views.
                    }
                    (Some(a), Some(b)) if a == b => {
                        let distinct_fields = ld.field != FootprintEntry::WHOLE_SLOT
                            && rd.field != FootprintEntry::WHOLE_SLOT
                            && ld.field != rd.field;
                        if !distinct_fields {
                            self.emit_error(
                                expr,
                                diag_code::SEPARATED_UNPROVEN,
                                "memory view separation obligation `separated(a, b)` falsified on overlapping root",
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn bind_pattern_deps(
        &mut self,
        state: &mut TwoGraphState,
        pat: PatId,
        scrutinee_deps: &[ViewDep],
        scrutinee_node: Option<ResourceNodeId>,
        scrutinee_is_ptr: bool,
        inside_variant: bool,
        site: ExprId,
    ) {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return;
        }
        match self.body.pat_view(pat) {
            PatView::Observe { local, inner } => {
                state.declare_local(local);
                let mut deps: DepSet = scrutinee_deps.iter().copied().collect();
                // Observing an enum variant payload in-place ALWAYS depends on the enclosing
                // enum node's `LayoutStable` epoch (even for a value enum scrutinee)!
                if inside_variant {
                    if let Some(nid) = scrutinee_node {
                        if let Some(node) = state.nodes.get(nid.0 as usize) {
                            if node.is_enum {
                                insert_dep(
                                    &mut deps,
                                    ViewDep {
                                        node: nid,
                                        generation: node.generation,
                                        interior_generation: None,
                                        layout_epoch: node.layout_epoch,
                                        field: FootprintEntry::WHOLE_SLOT,
                                        strength: DepStrength::LayoutStable,
                                        origin_expr: site,
                                    },
                                );
                            }
                        }
                    }
                }
                if let Some(slot) = state.local_deps.get_mut(local.index()) {
                    *slot = deps;
                }
                if inner.is_some() {
                    self.bind_pattern_deps(
                        state,
                        inner,
                        scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        inside_variant,
                        site,
                    );
                }
            }
            PatView::Binding { local, inner } => {
                state.declare_local(local);
                let mut deps: DepSet = scrutinee_deps.iter().copied().collect();
                // Any pattern binding inside an enum variant carries a `LayoutStable` dependency
                // on the enclosing enum node so taking its address (`n.ref`) and overwriting the
                // enclosing enum triggers `E7303 LayoutInvalidated`!
                let _ = scrutinee_is_ptr;
                if inside_variant {
                    if let Some(nid) = scrutinee_node {
                        if let Some(node) = state.nodes.get(nid.0 as usize) {
                            if node.is_enum {
                                insert_dep(
                                    &mut deps,
                                    ViewDep {
                                        node: nid,
                                        generation: node.generation,
                                        interior_generation: None,
                                        layout_epoch: node.layout_epoch,
                                        field: FootprintEntry::WHOLE_SLOT,
                                        strength: DepStrength::LayoutStable,
                                        origin_expr: site,
                                    },
                                );
                            }
                        }
                    }
                }
                if let Some(slot) = state.local_deps.get_mut(local.index()) {
                    *slot = deps;
                }
                if inner.is_some() {
                    self.bind_pattern_deps(
                        state,
                        inner,
                        scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        inside_variant,
                        site,
                    );
                }
            }
            PatView::Variant { fields, .. } => {
                for f in fields.iter() {
                    self.bind_pattern_deps(
                        state,
                        f,
                        scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        true,
                        site,
                    );
                }
            }
            PatView::ErrorResult { label, inner } => {
                if label.is_some() {
                    // Error branch of `&view !Err T`: return-value memory-view dependencies
                    // qualify the success (`Ok`) value, never the error (`Err`) branch
                    // (Issue 0005 #12).
                    self.bind_pattern_deps(state, inner, &[], None, false, inside_variant, site);
                } else {
                    self.bind_pattern_deps(
                        state,
                        inner,
                        scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        inside_variant,
                        site,
                    );
                }
            }
            PatView::OptionalPresent(inner) | PatView::Remap { pattern: inner, .. } => {
                self.bind_pattern_deps(
                    state,
                    inner,
                    scrutinee_deps,
                    scrutinee_node,
                    scrutinee_is_ptr,
                    inside_variant,
                    site,
                );
            }
            PatView::Record { fields, .. }
            | PatView::Tuple(fields)
            | PatView::TypeTuple(fields)
            | PatView::NominalType { fields, .. }
            | PatView::NormalForm {
                arguments: fields, ..
            }
            | PatView::Or(fields) => {
                for f in fields.iter() {
                    self.bind_pattern_deps(
                        state,
                        f,
                        scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        inside_variant,
                        site,
                    );
                }
            }
            PatView::AnonRecord(fields) => {
                for (_, p) in fields.iter() {
                    self.bind_pattern_deps(
                        state,
                        p,
                        scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        inside_variant,
                        site,
                    );
                }
            }
            PatView::Guard { pattern, condition } => {
                self.bind_pattern_deps(
                    state,
                    pattern,
                    scrutinee_deps,
                    scrutinee_node,
                    scrutinee_is_ptr,
                    inside_variant,
                    site,
                );
                self.eval_expr(state, condition);
            }
            PatView::Then { first, value, next } => {
                self.bind_pattern_deps(
                    state,
                    first,
                    scrutinee_deps,
                    scrutinee_node,
                    scrutinee_is_ptr,
                    inside_variant,
                    site,
                );
                let next_deps = self.eval_expr(state, value);
                self.bind_pattern_deps(state, next, &next_deps, None, false, false, site);
            }
            _ => {}
        }
    }

    fn resolve_root_local(&self, expr: ExprId) -> Option<(LocalIdx, Option<u32>)> {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return None;
        }
        match self.body.expr_view(expr) {
            ExprView::Local(l) => Some((l, None)),
            ExprView::Field { value, index, .. } | ExprView::AnonField { value, index, .. } => {
                let (root, _) = self.resolve_root_local(value)?;
                Some((root, Some(index)))
            }
            _ => None,
        }
    }

    fn resolve_expr_local_node(
        &self,
        state: &TwoGraphState,
        expr: ExprId,
    ) -> Option<ResourceNodeId> {
        let (local, _) = self.resolve_root_local(expr)?;
        state.local_nodes.get(local.index()).copied()
    }

    /// Extract precondition `separated(param_i, param_j)` assumptions before analyzing the body.
    fn collect_precondition_separations(&mut self, state: &TwoGraphState) {
        let preconds: Vec<ExprId> = self
            .body
            .contracts
            .preconditions_slice(self.body.extra)
            .iter()
            .collect();
        for pre in preconds {
            self.scan_separation_assumption(state, pre);
        }
    }

    fn scan_separation_assumption(&mut self, state: &TwoGraphState, expr: ExprId) {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return;
        }
        match self.body.expr_view(expr) {
            ExprView::Predicate { condition, .. } => {
                self.scan_separation_assumption(state, condition);
            }
            ExprView::And(l, r) => {
                self.scan_separation_assumption(state, l);
                self.scan_separation_assumption(state, r);
            }
            ExprView::MemSeparated(l, r) => {
                if let (Some(a), Some(b)) = (
                    self.resolve_param_slot(state, l),
                    self.resolve_param_slot(state, r),
                ) {
                    if let Some(pair) = SeparatedPair::canonical(a as u16, b as u16) {
                        self.assumed_separated.insert(pair);
                        if !self.output.separated_pairs.contains(&pair) {
                            self.output.separated_pairs.push(pair);
                        }
                    }
                }
            }
            ExprView::CallSimple { callee, arguments } => {
                if let Some(callee_decl) = extract_direct_callee_decl(self.body, callee) {
                    if self
                        .pt
                        .fcu
                        .decls
                        .meta(callee_decl)
                        .is_some_and(|m| self.pt.fcu.pool.sym_str(m.name) == "separated")
                    {
                        let args: SmallVec<[ExprId; 2]> = arguments.iter().collect();
                        if args.len() == 2 {
                            if let (Some(a), Some(b)) = (
                                self.resolve_param_slot(state, args[0]),
                                self.resolve_param_slot(state, args[1]),
                            ) {
                                if let Some(pair) = SeparatedPair::canonical(a as u16, b as u16) {
                                    self.assumed_separated.insert(pair);
                                    if !self.output.separated_pairs.contains(&pair) {
                                        self.output.separated_pairs.push(pair);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn resolve_param_slot(&self, state: &TwoGraphState, expr: ExprId) -> Option<u32> {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return None;
        }
        match self.body.expr_view(expr) {
            ExprView::Local(l) => {
                let param_count = self.body.header.param_count as u32;
                if l.0 < param_count {
                    Some(l.0)
                } else {
                    state.local_deps.get(l.index()).and_then(|deps| {
                        deps.iter().find_map(|d| {
                            match state.nodes.get(d.node.0 as usize).map(|n| n.origin) {
                                Some(ResourceOrigin::Param(idx)) => Some(idx),
                                _ => None,
                            }
                        })
                    })
                }
            }
            ExprView::MemSpecUnary { operand, .. } => self.resolve_param_slot(state, operand),
            ExprView::MemRefCellView { target, .. } => self.resolve_param_slot(state, target),
            ExprView::Field { value, .. }
            | ExprView::AnonField { value, .. }
            | ExprView::PtrField { pointer: value, .. }
            | ExprView::PtrAnonField { pointer: value, .. } => {
                self.resolve_param_slot(state, value)
            }
            _ => None,
        }
    }

    /// Collect allowed `FootprintEntry`s from an explicit `outcomes` clause expression.
    fn collect_allowed_outcomes(
        &self,
        state: &TwoGraphState,
        expr: ExprId,
        out: &mut Vec<FootprintEntry>,
    ) {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return;
        }
        match self.body.expr_view(expr) {
            ExprView::MemEffectJoin(l, r) | ExprView::And(l, r) => {
                self.collect_allowed_outcomes(state, l, out);
                self.collect_allowed_outcomes(state, r, out);
            }
            ExprView::Call {
                callee, arguments, ..
            } => {
                if let Some(callee_decl) = extract_direct_callee_decl(self.body, callee) {
                    if let Some(meta) = self.pt.fcu.decls.meta(callee_decl) {
                        let name = self.pt.fcu.pool.sym_str(meta.name);
                        let mut views = Vec::new();
                        let mut all_subview = true;
                        for a in arguments.iter() {
                            if matches!(self.body.expr_view(a.value), ExprView::Local(_)) {
                                all_subview = false;
                            }
                            self.collect_spec_view_roots(state, a.value, &mut views);
                        }
                        self.push_named_outcome_effect(name, &views, all_subview, out);
                    }
                }
            }
            ExprView::CallSimple { callee, arguments } => {
                if let Some(callee_decl) = extract_direct_callee_decl(self.body, callee) {
                    if let Some(meta) = self.pt.fcu.decls.meta(callee_decl) {
                        let name = self.pt.fcu.pool.sym_str(meta.name);
                        let mut views = Vec::new();
                        let mut all_subview = true;
                        for a in arguments.iter() {
                            if matches!(self.body.expr_view(a), ExprView::Local(_)) {
                                all_subview = false;
                            }
                            self.collect_spec_view_roots(state, a, &mut views);
                        }
                        self.push_named_outcome_effect(name, &views, all_subview, out);
                    }
                }
            }
            ExprView::MemEffectAtomic { kind, view, target } => match kind {
                AtomicMemoryEffectKind::Empty => {}
                AtomicMemoryEffectKind::System => {
                    out.push(FootprintEntry {
                        kind: FootprintKind::System,
                        root_kind: FootprintRootKind::RootRegion,
                        slot: MemoryRootKind::External as u32,
                        field_or_target: FootprintEntry::WHOLE_SLOT,
                    });
                }
                _ => {
                    let fk = match kind {
                        AtomicMemoryEffectKind::Read => FootprintKind::Read,
                        AtomicMemoryEffectKind::Write => FootprintKind::Write,
                        AtomicMemoryEffectKind::Kill => FootprintKind::Kill,
                        AtomicMemoryEffectKind::Move => FootprintKind::Move,
                        AtomicMemoryEffectKind::Connect => FootprintKind::Connect,
                        AtomicMemoryEffectKind::System => FootprintKind::System,
                        AtomicMemoryEffectKind::Empty => return,
                    };
                    let mut views = Vec::new();
                    self.collect_spec_view_roots(state, view, &mut views);
                    let is_subview = !matches!(self.body.expr_view(view), ExprView::Local(_));
                    let target_slot = if target.is_some() {
                        self.resolve_param_slot(state, target)
                            .unwrap_or(FootprintEntry::WHOLE_SLOT)
                    } else {
                        FootprintEntry::WHOLE_SLOT
                    };
                    for (rk, slot) in views {
                        out.push(FootprintEntry {
                            kind: fk,
                            root_kind: rk,
                            slot,
                            field_or_target: if fk == FootprintKind::Connect {
                                target_slot
                            } else if fk == FootprintKind::Kill
                                && rk == FootprintRootKind::Param
                                && is_subview
                            {
                                INTERIOR_SUBVIEW_FIELD
                            } else {
                                FootprintEntry::WHOLE_SLOT
                            },
                        });
                    }
                }
            },
            _ => {}
        }
    }

    fn push_named_outcome_effect(
        &self,
        name: &str,
        views: &[(FootprintRootKind, u32)],
        kill_is_subview: bool,
        out: &mut Vec<FootprintEntry>,
    ) {
        match name {
            "system" | "mem_system_eff" => {
                out.push(FootprintEntry {
                    kind: FootprintKind::System,
                    root_kind: FootprintRootKind::RootRegion,
                    slot: MemoryRootKind::External as u32,
                    field_or_target: FootprintEntry::WHOLE_SLOT,
                });
            }
            "read" | "mem_read_eff" => {
                for &(rk, slot) in views {
                    out.push(FootprintEntry {
                        kind: FootprintKind::Read,
                        root_kind: rk,
                        slot,
                        field_or_target: FootprintEntry::WHOLE_SLOT,
                    });
                }
            }
            "write" | "mem_write_eff" => {
                for &(rk, slot) in views {
                    out.push(FootprintEntry {
                        kind: FootprintKind::Write,
                        root_kind: rk,
                        slot,
                        field_or_target: FootprintEntry::WHOLE_SLOT,
                    });
                }
            }
            "modify" | "mem_modify_eff" => {
                for &(rk, slot) in views {
                    out.push(FootprintEntry {
                        kind: FootprintKind::Read,
                        root_kind: rk,
                        slot,
                        field_or_target: FootprintEntry::WHOLE_SLOT,
                    });
                    out.push(FootprintEntry {
                        kind: FootprintKind::Write,
                        root_kind: rk,
                        slot,
                        field_or_target: FootprintEntry::WHOLE_SLOT,
                    });
                }
            }
            "kill" | "mem_kill_eff" => {
                for &(rk, slot) in views {
                    out.push(FootprintEntry {
                        kind: FootprintKind::Kill,
                        root_kind: rk,
                        slot,
                        field_or_target: if rk == FootprintRootKind::Param && kill_is_subview {
                            INTERIOR_SUBVIEW_FIELD
                        } else {
                            FootprintEntry::WHOLE_SLOT
                        },
                    });
                }
            }
            "alloc" | "mem_alloc_eff" => {
                out.push(FootprintEntry {
                    kind: FootprintKind::Alloc,
                    root_kind: FootprintRootKind::RootRegion,
                    slot: MemoryRootKind::Heap as u32,
                    field_or_target: FootprintEntry::WHOLE_SLOT,
                });
            }
            _ => {}
        }
    }

    fn collect_spec_view_roots(
        &self,
        state: &TwoGraphState,
        expr: ExprId,
        out: &mut Vec<(FootprintRootKind, u32)>,
    ) {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return;
        }
        match self.body.expr_view(expr) {
            ExprView::MemViewUnion(views) | ExprView::Tuple(views) => {
                for v in views.iter() {
                    self.collect_spec_view_roots(state, v, out);
                }
            }
            ExprView::CallSimple { arguments, .. } => {
                for a in arguments.iter() {
                    self.collect_spec_view_roots(state, a, out);
                }
            }
            ExprView::Call { arguments, .. } => {
                for a in arguments.iter() {
                    self.collect_spec_view_roots(state, a.value, out);
                }
            }
            ExprView::Field { value, .. }
            | ExprView::NamedField { value, .. }
            | ExprView::PtrField { pointer: value, .. }
            | ExprView::ReadPtr(value) => {
                self.collect_spec_view_roots(state, value, out);
            }
            ExprView::MemSpecUnary { operand, .. } => {
                self.collect_spec_view_roots(state, operand, out);
            }
            ExprView::MemRefCellView { target, .. } => {
                self.collect_spec_view_roots(state, target, out);
            }
            ExprView::MemoryViewRoot(root) => {
                out.push((FootprintRootKind::RootRegion, root as u32));
            }
            ExprView::StaticAddress(decl) => {
                out.push((FootprintRootKind::GlobalStatic, decl.0));
            }
            _ => {
                if let Some(p) = self.resolve_param_slot(state, expr) {
                    out.push((FootprintRootKind::Param, p));
                }
            }
        }
    }

    /// Enforce `ContractBoundary` (`Private | Public | CaseDef | TraitMethod`), `pure fn`
    /// promises, explicit `outcomes` upper bounds, and `&r T` return reachability declarations.
    fn enforce_contract_boundaries(&mut self, state: &TwoGraphState, declared_pure: bool) {
        // 1. `pure fn` contract enforcement (P4 runtime purity): strictly forbids `system()`,
        //    ANY external pointer read/write/kill (even on `Param` pointers and even inside `unsafe`),
        //    impure calls, impure `Drop`, and dropping unconstrained generic `T`.
        if declared_pure {
            let has_system = self
                .output
                .footprint
                .iter()
                .any(|e| e.kind == FootprintKind::System);
            let has_external_access = self.output.footprint.iter().any(|e| {
                if e.kind == FootprintKind::Read
                    && e.root_kind == FootprintRootKind::RootRegion
                    && e.slot == MemoryRootKind::Constant as u32
                {
                    return false;
                }
                matches!(
                    e.kind,
                    FootprintKind::Read | FootprintKind::Write | FootprintKind::Kill
                ) && matches!(
                    e.root_kind,
                    FootprintRootKind::Param
                        | FootprintRootKind::GlobalStatic
                        | FootprintRootKind::RootRegion
                )
            });
            if has_system
                || has_external_access
                || (self.output.purity_tier as u8) < (PurityTier::P4 as u8)
            {
                let msg = if has_system {
                    "`pure fn` cannot perform `system()` I/O or external side effects (P4)"
                } else if has_external_access {
                    "`pure fn` cannot read or write external pointers or global state (P4)"
                } else {
                    "`pure fn` violates P4 purity contract (impure call or impure/unknown `Drop`)"
                };
                self.emit_error(self.body.root, diag_code::PURE_VIOLATION, msg);
            }
        }

        // 2. Explicit `outcomes` upper-bound check (enforced on ALL boundaries when present!).
        if let Some(outcomes) = self.body.contracts.outcomes {
            let footprint_subsumed = |actual: FootprintEntry, allowed: &[FootprintEntry]| -> bool {
                allowed.iter().any(|a| {
                    a.kind == actual.kind
                        && ((a.root_kind == actual.root_kind
                            && a.slot == actual.slot
                            && (a.field_or_target == FootprintEntry::WHOLE_SLOT
                                || a.field_or_target == actual.field_or_target))
                            || (a.root_kind == FootprintRootKind::RootRegion
                                && a.slot == MemoryRootKind::External as u32))
                })
            };
            let code = if self.boundary == ContractBoundary::TraitMethod {
                diag_code::TRAIT_CONTRACT_VIOLATION
            } else {
                diag_code::OUTCOME_FOOTPRINT_EXCEEDED
            };
            let mut export_allowed = Vec::new();
            match outcomes {
                CompactOutcomesRef::Unconditional { effect, .. } => {
                    self.collect_allowed_outcomes(state, effect, &mut export_allowed);
                    let actuals = self.output.footprint.clone();
                    for actual in actuals {
                        // `read(.constant)` is implicitly allowed without surface annotation (`memory-effects.md`).
                        if actual.kind == FootprintKind::Read
                            && actual.root_kind == FootprintRootKind::RootRegion
                            && actual.slot == MemoryRootKind::Constant as u32
                        {
                            continue;
                        }
                        if !footprint_subsumed(actual, &export_allowed) {
                            self.emit_error(
                                self.body.root,
                                code,
                                format!(
                                    "function body performs {} which exceeds declared `outcomes` bound",
                                    actual
                                ),
                            );
                        }
                    }
                }
                CompactOutcomesRef::Conditional { cases, .. } => {
                    let mut case_entries: SmallVec<
                        [(Option<(LocalIdx, bool)>, bool, Vec<FootprintEntry>); 4],
                    > = SmallVec::new();
                    let mut has_tracked_bool_cond = false;
                    for c in cases {
                        let is_else = c.condition.is_none();
                        let cond_fact = if is_else {
                            None
                        } else {
                            self.extract_bool_fact(c.condition)
                        };
                        if cond_fact.is_some() {
                            has_tracked_bool_cond = true;
                        }
                        let mut case_allowed = Vec::new();
                        self.collect_allowed_outcomes(state, c.effect, &mut case_allowed);
                        export_allowed.extend(case_allowed.iter().copied());
                        case_entries.push((cond_fact, is_else, case_allowed));
                    }

                    if has_tracked_bool_cond {
                        let guarded = self.guarded_footprints.clone();
                        let mut reported: SmallVec<[FootprintEntry; 4]> = SmallVec::new();
                        for (actual, facts) in guarded {
                            if actual.kind == FootprintKind::Read
                                && actual.root_kind == FootprintRootKind::RootRegion
                                && actual.slot == MemoryRootKind::Constant as u32
                            {
                                continue;
                            }
                            let mut applicable: SmallVec<[&[FootprintEntry]; 4]> = SmallVec::new();
                            for (cond_fact, is_else, case_allowed) in &case_entries {
                                if *is_else {
                                    applicable.push(case_allowed.as_slice());
                                    break;
                                }
                                if let Some((clocal, cval)) = cond_fact {
                                    if let Some(&(_, actual_val)) =
                                        facts.iter().find(|(l, _)| l == clocal)
                                    {
                                        if actual_val == *cval {
                                            applicable.push(case_allowed.as_slice());
                                            break;
                                        } else {
                                            continue;
                                        }
                                    }
                                }
                                applicable.push(case_allowed.as_slice());
                            }
                            let subsumed = !applicable.is_empty()
                                && applicable
                                    .iter()
                                    .all(|allowed| footprint_subsumed(actual, allowed));
                            if !subsumed && !reported.contains(&actual) {
                                reported.push(actual);
                                self.emit_error(
                                    self.body.root,
                                    code,
                                    format!(
                                        "function body performs {} which exceeds declared `outcomes` bound",
                                        actual
                                    ),
                                );
                            }
                        }
                    } else {
                        let actuals = self.output.footprint.clone();
                        for actual in actuals {
                            if actual.kind == FootprintKind::Read
                                && actual.root_kind == FootprintRootKind::RootRegion
                                && actual.slot == MemoryRootKind::Constant as u32
                            {
                                continue;
                            }
                            if !footprint_subsumed(actual, &export_allowed) {
                                self.emit_error(
                                    self.body.root,
                                    code,
                                    format!(
                                        "function body performs {} which exceeds declared `outcomes` bound",
                                        actual
                                    ),
                                );
                            }
                        }
                    }
                }
            }
            // For public/interface boundaries, publish declared `Kill` and `System` outcomes into
            // the exported summary footprint so downstream callers observe reallocation kills!
            if self.boundary != ContractBoundary::Private {
                for a in export_allowed {
                    if matches!(a.kind, FootprintKind::Kill | FootprintKind::System) {
                        self.record_footprint(a);
                    }
                }
            }
        }

        // 3. Public / CaseDef / TraitMethod `&r T` return reachability check (`reachability.md`).
        if self.boundary != ContractBoundary::Private {
            let mut declared_param_targets = FxHashSet::default();
            // Custom `case` pattern views implicitly project views out of `*self` (param 0).
            if self.boundary == ContractBoundary::CaseDef {
                declared_param_targets.insert(0);
            }
            let mut declared_any_external = false;
            for entry in self.body.contracts.reachability_targets(self.body.extra) {
                let mut roots = Vec::new();
                self.collect_spec_view_roots(state, entry.view, &mut roots);
                for (rk, slot) in roots {
                    if rk == FootprintRootKind::Param {
                        declared_param_targets.insert(slot);
                    } else if rk == FootprintRootKind::RootRegion
                        && slot == MemoryRootKind::External as u32
                    {
                        declared_any_external = true;
                    }
                }
            }
            for &slot in &declared_param_targets {
                let edge = ReachabilityEdge {
                    source_kind: ReachSourceKind::Param,
                    param_slot: slot,
                    field_index: ReachabilityEdge::WHOLE_SLOT,
                    strength: DepStrength::Alive,
                };
                if !self.output.reachability.contains(&edge) {
                    self.output.reachability.push(edge);
                }
            }
            if !declared_any_external {
                let edges = self.output.reachability.clone();
                for edge in edges {
                    if edge.source_kind == ReachSourceKind::Param
                        && !declared_param_targets.contains(&edge.param_slot)
                    {
                        let code = if self.boundary == ContractBoundary::TraitMethod {
                            diag_code::TRAIT_CONTRACT_VIOLATION
                        } else {
                            diag_code::UNDECLARED_RETURN_REACHABILITY
                        };
                        self.emit_error(
                            self.body.root,
                            code,
                            format!(
                                "interface function ({}) returns view depending on param {} without declaring `&param{}` in return type",
                                self.boundary.sexpr_name(),
                                edge.param_slot,
                                edge.param_slot
                            ),
                        );
                    }
                }
            }
        }
    }

    /// Certify per-parameter LLVM pointer attributes (`NOALIAS`, `READONLY`, `WRITEONLY`, `NOCAPTURE`).
    fn finalize_param_contracts(&mut self, affine_params: &[ParamContractEntry]) {
        let param_count = (self.body.header.param_count as usize).min(self.body.locals.len());
        let ptr_params: Vec<u16> = (0..param_count)
            .filter(|&i| type_is_pointer(self.pt.fcu, self.body.locals[i].ty.core))
            .map(|i| i as u16)
            .collect();

        let mut contracts = Vec::with_capacity(param_count);
        for i in 0..param_count {
            let disposition = affine_params
                .get(i)
                .map(|p| p.disposition)
                .unwrap_or_default();
            let mut attrs = PointerParamAttrs::empty();
            let is_ptr = type_is_pointer(self.pt.fcu, self.body.locals[i].ty.core);
            if is_ptr {
                let rd = self.param_read.get(i).copied().unwrap_or(false);
                let wr = self.param_written.get(i).copied().unwrap_or(false);
                let cap = self.param_captured.get(i).copied().unwrap_or(false);
                if rd && !wr {
                    attrs |= PointerParamAttrs::READONLY;
                } else if wr && !rd {
                    attrs |= PointerParamAttrs::WRITEONLY;
                }
                if !cap && !self.output.has_dynamic_call {
                    attrs |= PointerParamAttrs::NOCAPTURE;
                }
                // Certify LLVM `noalias` iff this pointer param is proven separated from every
                // other pointer parameter (via `separated(i, j)` preconditions) AND no global
                // aliasing write/read occurred!
                let no_global_alias = !matches!(
                    self.output.memory_effect,
                    MemoryEffect::ReadOnly | MemoryEffect::Unknown
                );
                let separated_from_all_others = ptr_params.iter().all(|&other| {
                    other == i as u16
                        || SeparatedPair::canonical(i as u16, other)
                            .is_some_and(|pair| self.output.separated_pairs.contains(&pair))
                });
                if separated_from_all_others && no_global_alias {
                    attrs |= PointerParamAttrs::NOALIAS;
                }
            }
            contracts.push(ParamContractEntry {
                param_index: i as u16,
                disposition,
                ptr_attrs: attrs,
            });
        }
        self.output.param_contracts = contracts;
    }
}

/// Run Sub-Verifier 2 (two-graph memory effects, `&r T` reachability, contract boundaries &
/// `separated(param_i, param_j)` alias-disjointness proofs) on a single `BodyIrRef`.
#[allow(clippy::too_many_arguments)]
pub fn verify_memory_effects(
    pt: &mut PerThread<'_>,
    unit: AnalUnit,
    file: FileId,
    caller_module: ModuleId,
    boundary: ContractBoundary,
    declared_pure: bool,
    body: BodyIrRef<'_>,
    affine: &AffineCleanupOutput,
    provider: &dyn VerifyBodyProvider,
    oracle: &mut dyn CalleeOracle,
) -> MemoryEffectOutput {
    let param_count = (body.header.param_count as usize).min(body.locals.len());
    let mut state = TwoGraphState::new(pt.fcu, body);

    let mut scheduled_drops = FxHashSet::default();
    for site in &affine.cleanup_sites {
        if matches!(
            site.action,
            CleanupAction::ScopeExitDrop
                | CleanupAction::DropUnconditional
                | CleanupAction::DropConditional
                | CleanupAction::DropPartialField
        ) {
            scheduled_drops.insert((ExprId(site.expr_id), site.local));
        }
    }

    let mut verifier = MemoryVerifier {
        pt,
        unit,
        file,
        caller_module,
        boundary,
        body,
        provider,
        oracle,
        output: MemoryEffectOutput::default(),
        assumed_separated: FxHashSet::default(),
        param_read: vec![false; param_count],
        param_written: vec![false; param_count],
        param_captured: vec![false; param_count],
        scheduled_drops,
        guarded_footprints: Vec::new(),
        unsafe_depth: 0,
    };

    // 1. Register `separated(param_i, param_j)` preconditions before evaluating body.
    verifier.collect_precondition_separations(&state);

    // 2. Fold implicit `DropGlue` side effects from Sub-Verifier 1 (`memory-effects.md`!).
    verifier.output.memory_effect =
        join_memory_effect(verifier.output.memory_effect, affine.drop_memory_effect);
    verifier.output.purity_tier =
        join_purity_tier(verifier.output.purity_tier, affine.drop_purity_tier);
    verifier.output.clears_no_free |= affine.drop_clears_no_free;
    verifier.output.clears_no_sync |= affine.drop_clears_no_sync;
    verifier.output.clears_no_trap |= affine.drop_clears_no_trap;
    verifier.output.clears_terminates |= affine.drop_clears_terminates;
    verifier.output.may_abort_oom |= affine.drop_may_abort_oom;
    verifier.output.has_callee_text_provenance |= affine.drop_has_text_provenance;
    for &fp in &affine.drop_footprints {
        verifier.record_footprint_guarded(fp, &[]);
    }

    // 2b. Propagate inherited trait/interface `system()` outcome guarantees from `DeclSig`
    //     (e.g. open trait `outcomes Self.as(OpenEff).op_effect()` overridden to `system()`).
    let sig_guarantees = verifier
        .provider
        .resolve_decl_sig(verifier.pt, body.header.decl)
        .filter(|sig| !sig.result_guarantees.is_empty())
        .map(|sig| {
            verifier
                .pt
                .fcu
                .pool
                .extra_slice(sig.result_guarantees)
                .to_vec()
        });
    if let Some(words) = &sig_guarantees {
        let mut wi = 0usize;
        while wi < words.len() {
            match words[wi] {
                1 => wi += 3,
                2 => {
                    verifier.record_footprint(FootprintEntry {
                        kind: FootprintKind::System,
                        root_kind: FootprintRootKind::RootRegion,
                        slot: MemoryRootKind::External as u32,
                        field_or_target: FootprintEntry::WHOLE_SLOT,
                    });
                    wi += 1;
                }
                3 | 4 | 6 | 7 => wi += 2,
                5 => wi += 1,
                _ => wi += 1,
            }
        }
    }

    // 3. Forward flow-sensitive two-graph evaluation over `body.root`.
    if body.root.is_some() {
        let tail_deps = verifier.eval_expr(&mut state, body.root);
        if !state.diverged {
            verifier.verify_return_deps(&state, &tail_deps, body.root);
        }
    }

    // 4. Enforce `ContractBoundary`, `pure fn`, explicit `outcomes`, and `&r T` reachability.
    let is_pure_declared = declared_pure || body.header.flags.contains(BodyFlags::PURE);
    verifier.enforce_contract_boundaries(&state, is_pure_declared);

    // 4b. Publish declared interface guarantees (`separated`, `kill(param)`, `kill(param.buffer())`,
    //     `&param...` return reachability) into the exported summary so both in-memory callers and
    //     `.flimg`-mounted downstream packages observe the exact interface contract.
    if verifier.boundary != ContractBoundary::Private {
        if let Some(words) = &sig_guarantees {
            let mut wi = 0usize;
            while wi < words.len() {
                match words[wi] {
                    1 if wi + 2 < words.len() => {
                        if let Some(pair) =
                            SeparatedPair::canonical(words[wi + 1] as u16, words[wi + 2] as u16)
                        {
                            if !verifier.output.separated_pairs.contains(&pair) {
                                verifier.output.separated_pairs.push(pair);
                            }
                        }
                        wi += 3;
                    }
                    2 | 5 => wi += 1,
                    3 if wi + 1 < words.len() => {
                        verifier.record_footprint(FootprintEntry {
                            kind: FootprintKind::Kill,
                            root_kind: FootprintRootKind::Param,
                            slot: words[wi + 1],
                            field_or_target: FootprintEntry::WHOLE_SLOT,
                        });
                        wi += 2;
                    }
                    4 if wi + 1 < words.len() => {
                        let edge = ReachabilityEdge {
                            source_kind: ReachSourceKind::Param,
                            param_slot: words[wi + 1],
                            field_index: ReachabilityEdge::WHOLE_SLOT,
                            strength: DepStrength::Alive,
                        };
                        if !verifier.output.reachability.contains(&edge) {
                            verifier.output.reachability.push(edge);
                        }
                        wi += 2;
                    }
                    6 if wi + 1 < words.len() => {
                        verifier.record_footprint(FootprintEntry {
                            kind: FootprintKind::Kill,
                            root_kind: FootprintRootKind::Param,
                            slot: words[wi + 1],
                            field_or_target: INTERIOR_SUBVIEW_FIELD,
                        });
                        wi += 2;
                    }
                    7 if wi + 1 < words.len() => {
                        let edge = ReachabilityEdge {
                            source_kind: ReachSourceKind::Param,
                            param_slot: words[wi + 1],
                            field_index: DEREF_VALUE_PROVENANCE_FIELD,
                            strength: DepStrength::Alive,
                        };
                        if !verifier.output.reachability.contains(&edge) {
                            verifier.output.reachability.push(edge);
                        }
                        wi += 2;
                    }
                    _ => wi += 1,
                }
            }
        }
    }

    // 5. Certify `param_contracts` (`noalias`, `readonly`, `writeonly`, `nocapture`).
    verifier.finalize_param_contracts(&affine.param_contracts);

    verifier.output
}

/// Returns `true` iff a value of type `ty` can carry a memory view (pointer, `str`, `MemoryView`,
/// closure, trait object, polymorphic type parameter, or aggregate containing one). Plain scalar
/// primitives (`bool`, `char`, `i8..i128`, `u8..u128`, `isize`, `usize`, `f16..f64`, `BitVec`,
/// `Symbol`, `void`, `Never`, `Type`) NEVER carry memory views.
fn type_may_carry_view(fcu: &fcu::Fcu, ty: TermId) -> bool {
    type_may_carry_view_inner(fcu, ty, 0)
}

fn type_may_carry_view_inner(fcu: &fcu::Fcu, ty: TermId, depth: u32) -> bool {
    use semantic_pool::{Primitive, TermData};
    if depth > 12 {
        return true;
    }
    match fcu.pool.view(ty) {
        TermData::Primitive(
            Primitive::Bool
            | Primitive::Char
            | Primitive::Symbol
            | Primitive::Integer
            | Primitive::Float
            | Primitive::Unit
            | Primitive::Void
            | Primitive::Never
            | Primitive::Type
            | Primitive::MemoryEffect
            | Primitive::I8
            | Primitive::I16
            | Primitive::I32
            | Primitive::I64
            | Primitive::I128
            | Primitive::U8
            | Primitive::U16
            | Primitive::U32
            | Primitive::U64
            | Primitive::U128
            | Primitive::Isize
            | Primitive::Usize
            | Primitive::F16
            | Primitive::Bf16
            | Primitive::F32
            | Primitive::F64
            | Primitive::BitVec(_)
            | Primitive::Continuation,
        ) => false,
        TermData::Optional(inner) | TermData::Lift(inner) => {
            type_may_carry_view_inner(fcu, inner, depth + 1)
        }
        TermData::ErrorResult { result, .. }
        | TermData::DeferredErrorResult { result, .. }
        | TermData::Computation { result, .. } => type_may_carry_view_inner(fcu, result, depth + 1),
        TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| type_may_carry_view_inner(fcu, e, depth + 1)),
        TermData::Pointer(_)
        | TermData::Primitive(Primitive::Str | Primitive::MemoryView | Primitive::Object)
        | TermData::TraitObject { .. } => true,
        // Owned closures passed by value move ownership into combinators (`OnceWith`, `Successors`),
        // rather than borrowing the caller's stack frame via an undeclared `&param` view.
        TermData::Closure { .. } | TermData::ContextualClosure { .. } => false,
        TermData::Nominal { decl, args } => {
            if let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                if !hdr.fields.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    // Encoded as flat `[(name_sym, ty_term)*]` pairs (see `encode_synth_fields`).
                    for pair in words.chunks_exact(2) {
                        let fty = TermId(pair[1]);
                        if type_may_carry_view_inner(fcu, fty, depth + 1) {
                            return true;
                        }
                    }
                    return args
                        .iter()
                        .any(|&a| type_may_carry_view_inner(fcu, a, depth + 1));
                }
                if hdr.variants.is_empty() {
                    // Zero-sized struct/nominal with no fields and no variants (e.g. `DefaultAllocator`, `TypeMarker`).
                    return args
                        .iter()
                        .any(|&a| type_may_carry_view_inner(fcu, a, depth + 1));
                }
                // Enum with variants: encoded as `[variant_count, (name_sym, shape, field_count, (fname, fty)*)*]`.
                let words = fcu.pool.extra_slice(hdr.variants);
                let mut i = 1usize;
                while i + 2 < words.len() {
                    let fcount = words[i + 2] as usize;
                    i += 3;
                    for _ in 0..fcount {
                        if i + 1 < words.len() {
                            let fty = TermId(words[i + 1]);
                            if type_may_carry_view_inner(fcu, fty, depth + 1) {
                                return true;
                            }
                        }
                        i += 2;
                    }
                }
                return args
                    .iter()
                    .any(|&a| type_may_carry_view_inner(fcu, a, depth + 1));
            }
            // Conservatively true if nominal header isn't loaded yet.
            true
        }
        // Normal-form type constructors (`Tuple<A, B>`, `Array<T, N>`, etc.) carry a view iff
        // any of their type arguments can carry a view (`Array<u8, 4>` -> false, `Array<*u8, 4>` -> true).
        TermData::NormalForm { args, .. } => {
            if args.len() == 1 {
                if let TermData::ValTuple(elems) = fcu.pool.view(args[0]) {
                    return elems
                        .iter()
                        .any(|&e| type_may_carry_view_inner(fcu, e, depth + 1));
                }
            }
            args.iter()
                .any(|&a| type_may_carry_view_inner(fcu, a, depth + 1))
        }
        // Owned generic type parameters (`T`) and comptime value arguments (`4` in `Array<u8, 4>`)
        // never carry a runtime borrowed memory view.
        TermData::Rigid { .. }
        | TermData::Bound { .. }
        | TermData::DomainMarker(_)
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
        | TermData::ValSymbol(_) => false,
        _ => true,
    }
}

/// Returns `true` iff a container/aggregate type `ty` can structurally store a borrowed pointer
/// or view element (e.g. `Vec<*i32>`, `Box<*i32>`, `Holder { ptr: *i32 }`), while returning
/// `false` for scalar primitives (`usize`, `u32`, `bool`) and byte/scalar containers (`Vec<u8>`,
/// `String`) whose internal raw heap buffer pointer does NOT store caller stack pointers.
fn type_can_hold_pointer_or_view(fcu: &fcu::Fcu, ty: TermId, depth: u32) -> bool {
    use semantic_pool::{Primitive, TermData};
    if depth > 6 {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Pointer(_)
        | TermData::Primitive(Primitive::Str | Primitive::MemoryView | Primitive::Object)
        | TermData::TraitObject { .. } => true,
        TermData::Optional(inner) | TermData::Lift(inner) => {
            type_can_hold_pointer_or_view(fcu, inner, depth + 1)
        }
        TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| type_can_hold_pointer_or_view(fcu, e, depth + 1)),
        TermData::Nominal { decl, args } => {
            if !args.is_empty() {
                return args
                    .iter()
                    .any(|&a| type_can_hold_pointer_or_view(fcu, a, depth + 1));
            }
            if let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                if !hdr.fields.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    for pair in words.chunks_exact(2) {
                        let fty = TermId(pair[1]);
                        if type_can_hold_pointer_or_view(fcu, fty, depth + 1) {
                            return true;
                        }
                    }
                }
            }
            false
        }
        TermData::NormalForm { args, .. } => {
            if args.len() == 1 {
                if let TermData::ValTuple(elems) = fcu.pool.view(args[0]) {
                    return elems
                        .iter()
                        .any(|&e| type_can_hold_pointer_or_view(fcu, e, depth + 1));
                }
            }
            args.iter()
                .any(|&a| type_can_hold_pointer_or_view(fcu, a, depth + 1))
        }
        _ => false,
    }
}

/// Returns `true` iff `target` of `AddressOf(target)` evaluates an rvalue temporary (such as a
/// function call or struct literal) rather than an existing addressable place.
fn is_rvalue_temp_target(body: BodyIrRef<'_>, target: ExprId) -> bool {
    if target.is_none() || target.index() >= body.node_count() {
        return false;
    }
    match body.expr_view(target) {
        ExprView::Local(_)
        | ExprView::StaticAddress(_)
        | ExprView::ConstAddress { .. }
        | ExprView::ReadPtr(_)
        | ExprView::PtrField { .. }
        | ExprView::PtrAnonField { .. }
        | ExprView::AddressOf(_) => false,
        ExprView::AnonField { value, .. } | ExprView::NamedField { value, .. } => {
            is_rvalue_temp_target(body, value)
        }
        _ => true,
    }
}

/// Returns `true` iff `ty` is or contains a closure type (used for `E7306` local-address escape
/// checks when returning a closure that captures a pointer to a local variable).
fn type_may_contain_closure(fcu: &fcu::Fcu, ty: TermId, depth: usize) -> bool {
    use semantic_pool::TermData;
    if depth > 8 || ty == TermId::ANY_TYPE || ty == TermId::VOID {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Closure { .. } | TermData::ContextualClosure { .. } => true,
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::ErrorResult { result: inner, .. }
        | TermData::DeferredErrorResult { result: inner, .. }
        | TermData::Computation { result: inner, .. } => {
            type_may_contain_closure(fcu, inner, depth + 1)
        }
        TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| type_may_contain_closure(fcu, e, depth + 1)),
        _ => false,
    }
}

/// Returns `true` iff `ty` is statically typed as a `pure fn(...)` or `comptime fn(...)`.
fn is_pure_callable_type(fcu: &fcu::Fcu, mut ty: TermId) -> bool {
    use semantic_pool::TermData;
    for _ in 0..4 {
        match fcu.pool.view(ty) {
            TermData::PureFunction(_)
            | TermData::ComptimeFunction(_)
            | TermData::NormalFormFunction { .. } => return true,
            TermData::Lift(inner) => ty = inner,
            TermData::Closure { signature, .. } | TermData::ContextualClosure { signature, .. } => {
                ty = signature
            }
            _ => return false,
        }
    }
    false
}
