//! Forward flow-sensitive two-graph analysis over $\Sigma = (G_R, G_D, \mathcal{F})$.
//!
//! - $G_R$ (`ResourceGraph`): storage/allocation lifecycle (`Alive`/`Dead`),
//!   generations (`GenId`), cardinality (`Singleton`/`Summary`), `owns` and
//!   `contains` hierarchies, initialization state, and content versions.
//! - $G_D$ (`DepGraph`): pointer/view/value dependencies (`Alive` vs
//!   `LayoutStable`) with reverse index by `ResourceInstanceId` for O(affected)
//!   invalidation and deferred causal-chain diagnostics.
//! - $\mathcal{F}$ (`AlgebraFacts` + path bool/int snapshots): bounded SSA
//!   integer relations, `separated` pairs, and branch facts.
use super::contracts::{ContractOracle, EffectiveCallContract};
use super::view_algebra::{
    AlgebraFacts, Cardinality, FieldStep, GenId, IndexTerm, IntRelation, Recency,
    ResourceInstanceId, SymbolicArg, TriBool, ViewIdentity, ViewPath, ViewProvenance, ViewRecord,
    view_separated, view_subset,
};
use super::{Error, ErrorKind};
use crate::Limits;
use nir::intrinsics::Operation as IntrinsicOp;
use nir::program::{
    AtomicMemoryEffectKind, ContractBoundary, Expr, ExprKind as K, Function, Literal, LocalId,
    MemoryRootKind, OutcomeContract, Package, Pattern, SourceRange,
};
use nir::{DeclarationId, Primitive as P, Term};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Maximum loop widening rounds before conservatively stabilizing (Hard Boundary 3).
const MAX_LOOP_ITERATIONS: usize = 8;

/// Maximum expression / `spec fn` unfolding recursion depth.
const MAX_EVAL_DEPTH: usize = 48;

/// Causal record of why a resource node or view was killed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KillProvenance {
    pub source: SourceRange,
    pub reason: String,
    pub label: Option<String>,
}

impl KillProvenance {
    pub fn new(source: SourceRange, reason: impl Into<String>, label: Option<String>) -> Self {
        Self {
            source,
            reason: reason.into(),
            label,
        }
    }
}

impl fmt::Display for KillProvenance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(kill-provenance (source {}) (reason {:?})",
            self.source, self.reason
        )?;
        if let Some(label) = &self.label {
            write!(f, " (label {label:?})")?;
        }
        f.write_str(")")
    }
}

/// Lifecycle state of a node in the resource graph $G_R$.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Dead(KillProvenance),
    MaybeDead(KillProvenance),
}

impl Liveness {
    pub fn is_alive(&self) -> bool {
        matches!(self, Self::Alive)
    }

    pub fn kill_provenance(&self) -> Option<&KillProvenance> {
        match self {
            Self::Alive => None,
            Self::Dead(p) | Self::MaybeDead(p) => Some(p),
        }
    }

    /// Must-intersection of liveness at CFG join: alive only if alive on both paths.
    pub fn join(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Alive, Self::Alive) => Self::Alive,
            (Self::Dead(p), Self::Dead(_)) => Self::Dead(p.clone()),
            (Self::Dead(p) | Self::MaybeDead(p), _) | (_, Self::Dead(p) | Self::MaybeDead(p)) => {
                Self::MaybeDead(p.clone())
            }
        }
    }
}

impl fmt::Display for Liveness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Alive => f.write_str("alive"),
            Self::Dead(p) => write!(f, "(dead {p})"),
            Self::MaybeDead(p) => write!(f, "(maybe-dead {p})"),
        }
    }
}

/// Initialization state of a storage node in $G_R$.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InitState {
    Initialized,
    Uninitialized,
    MovedOut(SourceRange),
    MaybeMovedOut(SourceRange),
}

impl InitState {
    pub fn join(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Initialized, Self::Initialized) => Self::Initialized,
            (Self::Uninitialized, Self::Uninitialized) => Self::Uninitialized,
            (Self::MovedOut(s), Self::MovedOut(_)) => Self::MovedOut(*s),
            (Self::MovedOut(s) | Self::MaybeMovedOut(s), _)
            | (_, Self::MovedOut(s) | Self::MaybeMovedOut(s)) => Self::MaybeMovedOut(*s),
            _ => Self::Uninitialized,
        }
    }
}

impl fmt::Display for InitState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Initialized => f.write_str("initialized"),
            Self::Uninitialized => f.write_str("uninitialized"),
            Self::MovedOut(s) => write!(f, "(moved-out {s})"),
            Self::MaybeMovedOut(s) => write!(f, "(maybe-moved-out {s})"),
        }
    }
}

/// One node in the resource graph $G_R$.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceNode {
    pub kind: MemoryRootKind,
    pub generation: GenId,
    pub cardinality: Cardinality,
    pub liveness: Liveness,
    pub init: InitState,
    pub is_enum: bool,
    pub owns: BTreeSet<ResourceInstanceId>,
    pub contains: BTreeSet<ResourceInstanceId>,
    pub content_version: u64,
    pub alloc_source: SourceRange,
    pub label: String,
}

impl fmt::Display for ResourceNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(resource-node (kind {}) {} (card {}) (liveness {}) (init {}) (enum {}) (ver {}) (label {:?}))",
            self.kind,
            self.generation,
            self.cardinality,
            self.liveness,
            self.init,
            self.is_enum,
            self.content_version,
            self.label
        )
    }
}

/// Resource graph $G_R$: tracks lifetimes, generations, `owns` & `contains`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceGraph {
    pub nodes: BTreeMap<ResourceInstanceId, ResourceNode>,
    pub next_gen: u64,
}

impl ResourceGraph {
    pub fn fresh_gen(&mut self) -> GenId {
        self.next_gen = self.next_gen.saturating_add(1);
        GenId(self.next_gen)
    }

    pub fn insert_alive(
        &mut self,
        id: ResourceInstanceId,
        kind: MemoryRootKind,
        cardinality: Cardinality,
        is_enum: bool,
        alloc_source: SourceRange,
        label: impl Into<String>,
    ) -> GenId {
        let generation = self.fresh_gen();
        self.nodes.insert(
            id,
            ResourceNode {
                kind,
                generation,
                cardinality,
                liveness: Liveness::Alive,
                init: InitState::Initialized,
                is_enum,
                owns: BTreeSet::new(),
                contains: BTreeSet::new(),
                content_version: 0,
                alloc_source,
                label: label.into(),
            },
        );
        generation
    }

    /// Register an external entry resource discovered lazily during body
    /// analysis using its initial entry generation (`GenId(0)`), matching
    /// `entry_state.resources.current_gen(&id)`.
    pub fn insert_preexisting_alive(
        &mut self,
        id: ResourceInstanceId,
        kind: MemoryRootKind,
        cardinality: Cardinality,
        is_enum: bool,
        alloc_source: SourceRange,
        label: impl Into<String>,
    ) -> GenId {
        let generation = GenId(0);
        self.nodes.insert(
            id,
            ResourceNode {
                kind,
                generation,
                cardinality,
                liveness: Liveness::Alive,
                init: InitState::Initialized,
                is_enum,
                owns: BTreeSet::new(),
                contains: BTreeSet::new(),
                content_version: 0,
                alloc_source,
                label: label.into(),
            },
        );
        generation
    }

    pub fn current_gen(&self, id: &ResourceInstanceId) -> GenId {
        self.nodes.get(id).map_or(GenId(0), |n| n.generation)
    }

    pub fn bump_content_version(&mut self, id: &ResourceInstanceId) {
        if let Some(node) = self.nodes.get_mut(id) {
            node.content_version = node.content_version.saturating_add(1);
        }
    }

    /// Kill `id` and recursively its entire `contains` subtree (never following
    /// `G_D` dependency edges!), returning every `(instance, killed_gen)` pair.
    pub fn kill_subtree(
        &mut self,
        root: &ResourceInstanceId,
        provenance: KillProvenance,
    ) -> Vec<(ResourceInstanceId, GenId)> {
        let mut killed = Vec::new();
        let mut work = vec![root.clone()];
        let mut seen = BTreeSet::new();
        while let Some(id) = work.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(node) = self.nodes.get_mut(&id) {
                let generation = node.generation;
                node.liveness = Liveness::Dead(provenance.clone());
                let children: Vec<_> = node.contains.iter().cloned().collect();
                killed.push((id, generation));
                work.extend(children);
            } else {
                killed.push((id, GenId(0)));
            }
        }
        killed
    }

    /// Re-open a killed container/heap resource with a fresh generation `g1 != g0`
    /// (e.g., after `Vec.push` reallocates its buffer, subsequent `vec.at(0)`
    /// binds to `g1` while old views remain bound to dead `g0`).
    pub fn allocate_next_gen(&mut self, id: &ResourceInstanceId) -> GenId {
        let next = self.fresh_gen();
        if let Some(node) = self.nodes.get_mut(id) {
            node.generation = next;
            node.liveness = Liveness::Alive;
            node.content_version = node.content_version.saturating_add(1);
        }
        next
    }

    /// Move ownership (`owns`) from `src` to `dst` without killing owned heap
    /// allocations! Marks `src` as `MovedOut`.
    pub fn move_ownership(
        &mut self,
        src: &ResourceInstanceId,
        dst: Option<&ResourceInstanceId>,
        source: SourceRange,
    ) {
        let owned = if let Some(src_node) = self.nodes.get_mut(src) {
            src_node.init = InitState::MovedOut(source);
            std::mem::take(&mut src_node.owns)
        } else {
            BTreeSet::new()
        };
        if let Some(dst_id) = dst
            && let Some(dst_node) = self.nodes.get_mut(dst_id)
        {
            dst_node.owns.extend(owned);
        }
    }

    /// Must-intersection join of two resource graphs at a CFG merge point.
    pub fn join(&self, other: &Self) -> Self {
        let mut nodes = BTreeMap::new();
        for (id, left) in &self.nodes {
            if let Some(right) = other.nodes.get(id) {
                let mut merged = left.clone();
                merged.cardinality = left.cardinality.join(right.cardinality);
                merged.liveness = left.liveness.join(&right.liveness);
                merged.init = left.init.join(&right.init);
                merged.generation = GenId(left.generation.0.max(right.generation.0));
                merged.content_version = left.content_version.max(right.content_version);
                merged.owns = left.owns.union(&right.owns).cloned().collect();
                merged.contains = left.contains.union(&right.contains).cloned().collect();
                nodes.insert(id.clone(), merged);
            } else {
                nodes.insert(id.clone(), left.clone());
            }
        }
        for (id, right) in &other.nodes {
            if !nodes.contains_key(id) {
                nodes.insert(id.clone(), right.clone());
            }
        }
        Self {
            nodes,
            next_gen: self.next_gen.max(other.next_gen),
        }
    }
}

/// Strength of a dependency edge in $G_D$ (`docs/resource-management/reachability.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DepKind {
    /// Target storage & generation must remain `Alive`; ordinary scalar `write`
    /// does not invalidate this edge.
    Alive,
    /// In addition to `Alive`, the enclosing `enum`/variant layout must not be
    /// overwritten by whole-enum `write(v'cell)`.
    LayoutStable,
}

impl fmt::Display for DepKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Alive => "alive",
            Self::LayoutStable => "layout-stable",
        })
    }
}

/// One directed dependency edge in $G_D$: holder depends on `target` with `kind`.
#[derive(Clone, Debug)]
pub struct DepEdge {
    pub target: ViewIdentity,
    pub kind: DepKind,
    pub provenance: ViewProvenance,
}

impl PartialEq for DepEdge {
    fn eq(&self, other: &Self) -> bool {
        self.target == other.target && self.kind == other.kind
    }
}

impl Eq for DepEdge {}

impl fmt::Display for DepEdge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(dep-edge {} (kind {}) {})",
            self.target, self.kind, self.provenance
        )
    }
}

/// Holder key in the dependency graph $G_D$.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HolderKey {
    Local(LocalId),
    Field(LocalId, Vec<FieldStep>),
    Return,
    External,
}

impl fmt::Display for HolderKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(id) => write!(f, "(holder-local {id})"),
            Self::Field(id, path) => {
                write!(f, "(holder-field {id}")?;
                for step in path {
                    write!(f, " {step}")?;
                }
                f.write_str(")")
            }
            Self::Return => f.write_str("(holder-return)"),
            Self::External => f.write_str("(holder-external)"),
        }
    }
}

/// Deferred invalidation reason attached to a holder in $G_D$ until actual use
/// or escape (`docs/resource-management/memory-effects.md`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvalidationRecord {
    Killed {
        target: ViewIdentity,
        kill: KillProvenance,
        edge_provenance: String,
        edge_source: SourceRange,
    },
    LayoutOverwritten {
        target: ViewIdentity,
        overwrite_source: SourceRange,
        overwrite_desc: String,
        edge_provenance: String,
        edge_source: SourceRange,
    },
}

/// Dependency graph $G_D$ with reverse index by top-level `ResourceInstanceId`.
#[derive(Clone, Debug, Default)]
pub struct DepGraph {
    pub holder_deps: BTreeMap<HolderKey, Vec<DepEdge>>,
    pub reverse_index: BTreeMap<ResourceInstanceId, BTreeSet<HolderKey>>,
    pub invalidated: BTreeMap<HolderKey, InvalidationRecord>,
}

impl DepGraph {
    /// Strong update on a `Singleton` holder: replaces previous dependencies and
    /// clears prior invalidations (the holder now carries a fresh valid view).
    pub fn set_strong(&mut self, holder: HolderKey, edges: Vec<DepEdge>) {
        self.remove_from_reverse_index(&holder);
        self.invalidated.remove(&holder);
        let deduped = dedup_edges(edges);
        if deduped.is_empty() {
            self.holder_deps.remove(&holder);
            return;
        }
        self.index_holder(&holder, &deduped);
        self.holder_deps.insert(holder, deduped);
    }

    /// Weak update on a `Summary` or aliased holder: unions dependencies without
    /// discarding old edges or old invalidation records.
    pub fn add_weak(&mut self, holder: HolderKey, edges: Vec<DepEdge>) {
        if edges.is_empty() {
            return;
        }
        let entry = self.holder_deps.entry(holder.clone()).or_default();
        for edge in edges {
            if !entry.contains(&edge) {
                entry.push(edge);
            }
        }
        let snapshot = entry.clone();
        self.index_holder(&holder, &snapshot);
    }

    pub fn deps_of(&self, holder: &HolderKey) -> Vec<DepEdge> {
        self.holder_deps.get(holder).cloned().unwrap_or_default()
    }

    fn remove_from_reverse_index(&mut self, holder: &HolderKey) {
        if let Some(old_edges) = self.holder_deps.get(holder) {
            let mut roots = BTreeSet::new();
            for edge in old_edges {
                edge.target.root_instances(&mut roots);
            }
            for root in roots {
                if let Some(holders) = self.reverse_index.get_mut(&root) {
                    holders.remove(holder);
                    if holders.is_empty() {
                        self.reverse_index.remove(&root);
                    }
                }
            }
        }
    }

    fn index_holder(&mut self, holder: &HolderKey, edges: &[DepEdge]) {
        let mut roots = BTreeSet::new();
        for edge in edges {
            edge.target.root_instances(&mut roots);
        }
        for root in roots {
            self.reverse_index
                .entry(root)
                .or_default()
                .insert(holder.clone());
        }
    }

    /// Invalidate all holders whose edges depend on a killed view/instance
    /// (matching generation `killed_gen`, or matching symbolic view).
    pub fn invalidate_killed_view(
        &mut self,
        killed_view: &ViewIdentity,
        killed_instance: Option<(&ResourceInstanceId, GenId)>,
        kill: &KillProvenance,
        facts: &AlgebraFacts,
    ) {
        let mut candidate_holders = BTreeSet::new();
        if let Some((inst, _)) = killed_instance {
            if let Some(holders) = self.reverse_index.get(inst) {
                candidate_holders.extend(holders.iter().cloned());
            }
        }
        let mut view_roots = BTreeSet::new();
        killed_view.root_instances(&mut view_roots);
        for root in &view_roots {
            if let Some(holders) = self.reverse_index.get(root) {
                candidate_holders.extend(holders.iter().cloned());
            }
        }
        for holder in candidate_holders {
            let Some(edges) = self.holder_deps.get(&holder) else {
                continue;
            };
            for edge in edges {
                let hit_by_instance = killed_instance.is_some_and(|(inst, generation)| {
                    matches!(
                        &edge.target,
                        ViewIdentity::Grounded { instance, generation: eg, .. }
                            if instance == inst && (generation == GenId(0) || *eg == generation)
                    )
                });
                let hit_by_view = !matches!(killed_view, ViewIdentity::Empty)
                    && (view_subset(&edge.target, killed_view, facts) == TriBool::True
                        || view_separated(&edge.target, killed_view, facts) == TriBool::False
                        || symbolic_view_killed_by(&edge.target, killed_view, facts));
                if hit_by_instance || hit_by_view {
                    self.invalidated.entry(holder.clone()).or_insert_with(|| {
                        InvalidationRecord::Killed {
                            target: edge.target.clone(),
                            kill: kill.clone(),
                            edge_provenance: edge.provenance.description.clone(),
                            edge_source: edge.provenance.source,
                        }
                    });
                    break;
                }
            }
        }
    }

    /// Conservatively invalidate all dependent holders targeting owned heap
    /// resources or encapsulated symbolic sub-views rooted at `container`
    /// (e.g., `v.at(0)` depending on `v.buffer()`) when a `*T` container pointer
    /// crosses an unannotated/indirect/effect boundary, while keeping the
    /// container's own storage slot `Alive`.
    pub fn invalidate_owned_subresources(
        &mut self,
        container: &ResourceInstanceId,
        kill: &KillProvenance,
    ) {
        let Some(holders) = self.reverse_index.get(container).cloned() else {
            return;
        };
        for holder in holders {
            let Some(edges) = self.holder_deps.get(&holder) else {
                continue;
            };
            for edge in edges {
                let is_owned_subresource = match &edge.target {
                    ViewIdentity::Symbolic { .. } => {
                        let mut roots = BTreeSet::new();
                        edge.target.root_instances(&mut roots);
                        roots.contains(container)
                    }
                    ViewIdentity::Grounded {
                        instance: ResourceInstanceId::ParamOwnedHeap { param, .. },
                        ..
                    } => matches!(
                        container,
                        ResourceInstanceId::ParamPointee { param: cp, .. } if cp == param
                    ),
                    _ => false,
                };
                if is_owned_subresource {
                    self.invalidated.entry(holder.clone()).or_insert_with(|| {
                        InvalidationRecord::Killed {
                            target: edge.target.clone(),
                            kill: kill.clone(),
                            edge_provenance: edge.provenance.description.clone(),
                            edge_source: edge.provenance.source,
                        }
                    });
                    break;
                }
            }
        }
    }

    /// Invalidate all `DepKind::LayoutStable` edges targeting `written_instance`
    /// (called on whole-enum overwrite `write(v'cell)`).
    pub fn invalidate_layout_stable(
        &mut self,
        written_instance: &ResourceInstanceId,
        overwrite_source: SourceRange,
        overwrite_desc: impl Into<String>,
    ) {
        let desc = overwrite_desc.into();
        let Some(holders) = self.reverse_index.get(written_instance).cloned() else {
            return;
        };
        for holder in holders {
            let Some(edges) = self.holder_deps.get(&holder) else {
                continue;
            };
            for edge in edges {
                if edge.kind != DepKind::LayoutStable {
                    continue;
                }
                let mut roots = BTreeSet::new();
                edge.target.root_instances(&mut roots);
                if roots.contains(written_instance) {
                    self.invalidated.entry(holder.clone()).or_insert_with(|| {
                        InvalidationRecord::LayoutOverwritten {
                            target: edge.target.clone(),
                            overwrite_source,
                            overwrite_desc: desc.clone(),
                            edge_provenance: edge.provenance.description.clone(),
                            edge_source: edge.provenance.source,
                        }
                    });
                    break;
                }
            }
        }
    }

    /// Verify a holder has no pending invalidation before dereferencing/using it.
    pub fn check_holder_valid(
        &self,
        holder: &HolderKey,
        use_source: SourceRange,
    ) -> Result<(), Error> {
        if let Some(record) = self.invalidated.get(holder) {
            return Err(invalidation_to_error(record, use_source));
        }
        Ok(())
    }

    /// May-union of two dependency graphs at a CFG join.
    pub fn join(&self, other: &Self) -> Self {
        let mut merged = DepGraph::default();
        let all_holders: BTreeSet<_> = self
            .holder_deps
            .keys()
            .chain(other.holder_deps.keys())
            .cloned()
            .collect();
        for holder in all_holders {
            let mut edges = Vec::new();
            if let Some(left) = self.holder_deps.get(&holder) {
                edges.extend(left.iter().cloned());
            }
            if let Some(right) = other.holder_deps.get(&holder) {
                edges.extend(right.iter().cloned());
            }
            let deduped = dedup_edges(edges);
            if !deduped.is_empty() {
                merged.index_holder(&holder, &deduped);
                merged.holder_deps.insert(holder, deduped);
            }
        }
        for (holder, rec) in &self.invalidated {
            merged.invalidated.insert(holder.clone(), rec.clone());
        }
        for (holder, rec) in &other.invalidated {
            merged
                .invalidated
                .entry(holder.clone())
                .or_insert_with(|| rec.clone());
        }
        merged
    }
}

fn invalidation_to_error(record: &InvalidationRecord, use_source: SourceRange) -> Error {
    match record {
        InvalidationRecord::Killed {
            kill,
            edge_provenance,
            edge_source,
            ..
        } => {
            let label_suffix = kill
                .label
                .as_deref()
                .map(|l| format!(" (case:{l})"))
                .unwrap_or_default();
            Error::new(
                ErrorKind::UseAfterKill,
                use_source,
                format!(
                    "memory view `{edge_provenance}` cannot be used because its target was killed by {}{label_suffix}",
                    kill.reason
                ),
            )
            .with_note(*edge_source, format!("view `{edge_provenance}` was acquired here"))
            .with_note(
                kill.source,
                format!("target resource was killed here by {}{label_suffix}", kill.reason),
            )
        }
        InvalidationRecord::LayoutOverwritten {
            overwrite_source,
            overwrite_desc,
            edge_provenance,
            edge_source,
            ..
        } => Error::new(
            ErrorKind::LayoutInvalidated,
            use_source,
            format!(
                "variant payload view `{edge_provenance}` cannot be used after overwriting the enclosing enum ({overwrite_desc})"
            ),
        )
        .with_note(
            *edge_source,
            format!("`LayoutStable` payload view `{edge_provenance}` was acquired here"),
        )
        .with_note(
            *overwrite_source,
            format!("enclosing enum was overwritten here ({overwrite_desc})"),
        ),
    }
}

fn dedup_edges(edges: Vec<DepEdge>) -> Vec<DepEdge> {
    let mut out: Vec<DepEdge> = Vec::new();
    for edge in edges {
        if matches!(edge.target, ViewIdentity::Empty) {
            continue;
        }
        if let Some(existing) = out.iter_mut().find(|e| e.target == edge.target) {
            // LayoutStable is strictly stronger than Alive.
            if edge.kind == DepKind::LayoutStable {
                existing.kind = DepKind::LayoutStable;
            }
        } else {
            out.push(edge);
        }
    }
    out
}

fn symbolic_view_killed_by(
    edge: &ViewIdentity,
    killed: &ViewIdentity,
    facts: &AlgebraFacts,
) -> bool {
    match (edge, killed) {
        (ViewIdentity::Union(parts), _) => parts
            .iter()
            .any(|p| symbolic_view_killed_by(p, killed, facts)),
        (_, ViewIdentity::Union(parts)) => parts
            .iter()
            .any(|p| symbolic_view_killed_by(edge, p, facts)),
        (
            ViewIdentity::Symbolic {
                spec_fn: f1,
                receiver: r1,
                args: a1,
                snapshot_ver: v1,
            },
            ViewIdentity::Symbolic {
                spec_fn: f2,
                receiver: r2,
                args: a2,
                snapshot_ver: v2,
            },
        ) => {
            if r1 != r2 || v1 > v2 {
                return false;
            }
            if f1 == f2 && a1 == a2 {
                return true;
            }
            facts
                .view_containments
                .contains(&super::view_algebra::ExportedViewContainment {
                    sub_spec: *f1,
                    sup_spec: *f2,
                })
        }
        _ => false,
    }
}

/// Accumulated memory side-effect footprint across the six orthogonal effects.
#[derive(Clone, Debug, Default)]
pub struct EffectFootprint {
    pub reads: Vec<ViewRecord>,
    pub writes: Vec<ViewRecord>,
    pub kills: Vec<ViewRecord>,
    pub moves: Vec<ViewRecord>,
    pub connects: Vec<(ViewRecord, ViewRecord)>,
    pub has_system: bool,
    pub system_sources: Vec<SourceRange>,
}

impl EffectFootprint {
    pub fn record_read(&mut self, view: ViewRecord) {
        if !matches!(view.identity, ViewIdentity::Empty) && !self.reads.contains(&view) {
            self.reads.push(view);
        }
    }

    pub fn record_write(&mut self, view: ViewRecord) {
        if !matches!(view.identity, ViewIdentity::Empty) && !self.writes.contains(&view) {
            self.writes.push(view);
        }
    }

    pub fn record_kill(&mut self, view: ViewRecord) {
        if !matches!(view.identity, ViewIdentity::Empty) && !self.kills.contains(&view) {
            self.kills.push(view);
        }
    }

    pub fn record_move(&mut self, view: ViewRecord) {
        if !matches!(view.identity, ViewIdentity::Empty) && !self.moves.contains(&view) {
            self.moves.push(view);
        }
    }

    pub fn record_connect(&mut self, holder: ViewRecord, target: ViewRecord) {
        if !self.connects.contains(&(holder.clone(), target.clone())) {
            self.connects.push((holder, target));
        }
    }

    pub fn record_system(&mut self, source: SourceRange) {
        self.has_system = true;
        if !self.system_sources.contains(&source) {
            self.system_sources.push(source);
        }
    }

    pub fn union_with(&mut self, other: &Self) {
        for v in &other.reads {
            self.record_read(v.clone());
        }
        for v in &other.writes {
            self.record_write(v.clone());
        }
        for v in &other.kills {
            self.record_kill(v.clone());
        }
        for v in &other.moves {
            self.record_move(v.clone());
        }
        for (h, t) in &other.connects {
            self.record_connect(h.clone(), t.clone());
        }
        if other.has_system {
            self.has_system = true;
            for s in &other.system_sources {
                if !self.system_sources.contains(s) {
                    self.system_sources.push(*s);
                }
            }
        }
    }

    pub fn is_read_only(&self) -> bool {
        self.writes.is_empty() && self.kills.is_empty() && !self.has_system
    }

    pub fn is_empty(&self) -> bool {
        self.reads.is_empty()
            && self.writes.is_empty()
            && self.kills.is_empty()
            && self.moves.is_empty()
            && self.connects.is_empty()
            && !self.has_system
    }

    /// Hide callee-private non-escaping local stack storage (`LocalSlot`/`ParamSlot`
    /// and private scratch `AllocSite`) and immutable `.constant` reads when
    /// forming a function's observable boundary footprint.
    pub fn external_only(&self) -> Self {
        let keep_view = |v: &ViewRecord| !is_private_local_view(&v.identity);
        let keep_read =
            |v: &ViewRecord| !is_private_local_view(&v.identity) && !is_constant_view(&v.identity);
        Self {
            reads: self
                .reads
                .iter()
                .filter(|v| keep_read(v))
                .cloned()
                .collect(),
            writes: self
                .writes
                .iter()
                .filter(|v| keep_view(v))
                .cloned()
                .collect(),
            kills: self
                .kills
                .iter()
                .filter(|v| keep_view(v))
                .cloned()
                .collect(),
            moves: self
                .moves
                .iter()
                .filter(|v| keep_view(v))
                .cloned()
                .collect(),
            connects: self
                .connects
                .iter()
                .filter(|(h, t)| keep_view(h) || keep_view(t))
                .cloned()
                .collect(),
            has_system: self.has_system,
            system_sources: self.system_sources.clone(),
        }
    }
}

pub fn is_private_local_view(identity: &ViewIdentity) -> bool {
    match identity {
        ViewIdentity::Grounded { instance, .. } => instance.is_callee_local(),
        ViewIdentity::RootTop(MemoryRootKind::Local) => true,
        ViewIdentity::Empty => true,
        ViewIdentity::Union(items) => items.iter().all(is_private_local_view),
        _ => false,
    }
}

pub fn is_constant_view(identity: &ViewIdentity) -> bool {
    match identity {
        ViewIdentity::Grounded { instance, .. } => {
            matches!(
                instance,
                ResourceInstanceId::ConstSlot(_)
                    | ResourceInstanceId::Root(MemoryRootKind::Constant)
            )
        }
        ViewIdentity::RootTop(MemoryRootKind::Constant) => true,
        ViewIdentity::Empty => true,
        ViewIdentity::Union(items) => items.iter().all(is_constant_view),
        _ => false,
    }
}

impl fmt::Display for EffectFootprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(footprint")?;
        if !self.reads.is_empty() {
            f.write_str(" (read")?;
            for r in &self.reads {
                write!(f, " {}", r.identity)?;
            }
            f.write_str(")")?;
        }
        if !self.writes.is_empty() {
            f.write_str(" (write")?;
            for w in &self.writes {
                write!(f, " {}", w.identity)?;
            }
            f.write_str(")")?;
        }
        if !self.kills.is_empty() {
            f.write_str(" (kill")?;
            for k in &self.kills {
                write!(f, " {}", k.identity)?;
            }
            f.write_str(")")?;
        }
        if !self.moves.is_empty() {
            f.write_str(" (move")?;
            for m in &self.moves {
                write!(f, " {}", m.identity)?;
            }
            f.write_str(")")?;
        }
        if !self.connects.is_empty() {
            f.write_str(" (connect")?;
            for (h, t) in &self.connects {
                write!(f, " ({} {})", h.identity, t.identity)?;
            }
            f.write_str(")")?;
        }
        if self.has_system {
            f.write_str(" (system)")?;
        }
        f.write_str(")")
    }
}

/// Complete two-graph abstract state $\Sigma = (G_R, G_D, \mathcal{F})$.
#[derive(Clone, Debug, Default)]
pub struct TwoGraphState {
    pub resources: ResourceGraph,
    pub deps: DepGraph,
    pub facts: AlgebraFacts,
    pub bool_facts: BTreeMap<LocalId, bool>,
    pub local_versions: BTreeMap<LocalId, u64>,
    pub local_int_values: BTreeMap<LocalId, IndexTerm>,
    pub local_views: BTreeMap<LocalId, Vec<ViewRecord>>,
    pub local_types: BTreeMap<LocalId, Term>,
    /// Pattern bindings aliasing a variant payload slot inside an enclosing enum;
    /// taking their address (`n.ref`) yields a `LayoutStable` pointer into that enum,
    /// whereas moving/copying the binding by value does not retain a stack pointer.
    pub variant_payload_origins: BTreeMap<LocalId, DepEdge>,
    pub param_by_local: BTreeMap<LocalId, u32>,
    pub param_labels: BTreeMap<u32, String>,
    pub env_param_locals: Vec<LocalId>,
    pub scope_stack: Vec<Vec<LocalId>>,
    pub footprint: EffectFootprint,
    pub return_deps: Vec<DepEdge>,
    pub terminated: bool,
    pub snapshot_counter: u64,
}

impl TwoGraphState {
    pub fn next_snapshot(&mut self) -> u64 {
        self.snapshot_counter = self.snapshot_counter.saturating_add(1);
        self.snapshot_counter
    }

    pub fn local_version(&self, local: LocalId) -> u64 {
        self.local_versions.get(&local).copied().unwrap_or(0)
    }

    pub fn bump_local_version(&mut self, local: LocalId) -> u64 {
        let entry = self.local_versions.entry(local).or_insert(0);
        *entry = entry.saturating_add(1);
        *entry
    }

    /// Join two surviving CFG paths: may-union for footprint/$G_D$/views;
    /// must-intersection for $G_R$ liveness/init and $\mathcal{F}$ facts.
    pub fn join(&self, other: &Self) -> Self {
        if self.terminated && !other.terminated {
            let mut merged = other.clone();
            merged.footprint.union_with(&self.footprint);
            merged.return_deps = dedup_edges(
                merged
                    .return_deps
                    .into_iter()
                    .chain(self.return_deps.iter().cloned())
                    .collect(),
            );
            return merged;
        }
        if other.terminated && !self.terminated {
            let mut merged = self.clone();
            merged.footprint.union_with(&other.footprint);
            merged.return_deps = dedup_edges(
                merged
                    .return_deps
                    .into_iter()
                    .chain(other.return_deps.iter().cloned())
                    .collect(),
            );
            return merged;
        }
        let mut footprint = self.footprint.clone();
        footprint.union_with(&other.footprint);
        let mut local_views = self.local_views.clone();
        for (local, views) in &other.local_views {
            let entry = local_views.entry(*local).or_default();
            for v in views {
                if !entry.contains(v) {
                    entry.push(v.clone());
                }
            }
        }
        let bool_facts = self
            .bool_facts
            .iter()
            .filter(|(k, v)| other.bool_facts.get(k) == Some(*v))
            .map(|(k, v)| (*k, *v))
            .collect();
        let local_int_values = self
            .local_int_values
            .iter()
            .filter(|(k, v)| other.local_int_values.get(k) == Some(*v))
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        let mut local_versions = self.local_versions.clone();
        for (k, v) in &other.local_versions {
            let entry = local_versions.entry(*k).or_insert(0);
            *entry = (*entry).max(*v);
        }
        let mut local_types = self.local_types.clone();
        for (k, t) in &other.local_types {
            local_types.entry(*k).or_insert_with(|| t.clone());
        }
        let mut variant_payload_origins = self.variant_payload_origins.clone();
        for (k, e) in &other.variant_payload_origins {
            variant_payload_origins
                .entry(*k)
                .or_insert_with(|| e.clone());
        }
        Self {
            resources: self.resources.join(&other.resources),
            deps: self.deps.join(&other.deps),
            facts: self.facts.intersect(&other.facts),
            bool_facts,
            local_versions,
            local_int_values,
            local_views,
            local_types,
            variant_payload_origins,
            param_by_local: self.param_by_local.clone(),
            param_labels: self.param_labels.clone(),
            env_param_locals: self.env_param_locals.clone(),
            scope_stack: self.scope_stack.clone(),
            footprint,
            return_deps: dedup_edges(
                self.return_deps
                    .iter()
                    .chain(&other.return_deps)
                    .cloned()
                    .collect(),
            ),
            terminated: self.terminated && other.terminated,
            snapshot_counter: self.snapshot_counter.max(other.snapshot_counter),
        }
    }
}

/// Abstract value summary returned by evaluating an expression in $\Sigma$.
#[derive(Clone, Debug, Default)]
pub struct ExprValue {
    /// Target memory views if this expression evaluates to a pointer or view.
    pub views: Vec<ViewRecord>,
    /// Reachability dependencies carried by this value in $G_D$.
    pub deps: Vec<DepEdge>,
    /// Separated error-channel `(views, deps)` when an `!E T` value was built
    /// from distinct `Success` / `Failure` / `Embed` conversions. `None` means
    /// error-channel views/deps are conservatively approximated by `(views, deps)`.
    pub error_channel: Option<(Vec<ViewRecord>, Vec<DepEdge>)>,
    /// Exact integer snapshot term if this expression is a trackable integer.
    pub int_term: Option<IndexTerm>,
    /// Source local if this expression directly named a local binding.
    pub source_local: Option<LocalId>,
    /// Source holder key if this expression directly read a tracked holder.
    pub source_holder: Option<HolderKey>,
}

/// Complete output of analyzing one function body under entry state $\sigma_0$.
#[derive(Clone, Debug)]
pub struct BodyAnalysis {
    pub entry_state: TwoGraphState,
    pub exit_state: TwoGraphState,
    pub external_footprint: EffectFootprint,
    pub return_deps: Vec<DepEdge>,
    pub required_separations: Vec<(ViewIdentity, ViewIdentity)>,
}

/// Pre-built package-level lookup indexes shared across all functions verified
/// in a single package pass, eliminating per-function O(N) map rebuilds and
/// linear scans over `package.implementations`.
pub struct AnalyzerIndex<'a> {
    pub enum_decls: BTreeSet<DeclarationId>,
    pub drop_trait: Option<DeclarationId>,
    pub as_cell_trait: Option<DeclarationId>,
    pub as_cell_nominals: BTreeSet<DeclarationId>,
    pub functions_by_id: BTreeMap<DeclarationId, &'a Function>,
    pub trait_methods_by_id:
        BTreeMap<(DeclarationId, DeclarationId), &'a nir::program::MethodContract>,
    pub drop_impls_by_nominal: BTreeMap<DeclarationId, DeclarationId>,
    pub structs_by_id: std::collections::HashMap<DeclarationId, &'a nir::program::Struct>,
    pub enums_by_id: std::collections::HashMap<DeclarationId, &'a nir::program::Enum>,
    pub newtypes_by_id: std::collections::HashMap<DeclarationId, &'a nir::newtypes::Newtype>,
    pub impls_by_interface:
        std::collections::HashMap<DeclarationId, Vec<&'a nir::program::Implementation>>,
    pub method_decls: std::collections::HashSet<DeclarationId>,
}

impl<'a> AnalyzerIndex<'a> {
    pub fn new(package: &'a Package) -> Self {
        let enum_decls = package.enums.iter().map(|e| e.declaration).collect();
        let drop_trait = package
            .traits
            .iter()
            .find(|t| t.name == "Drop")
            .map(|t| t.declaration);
        let as_cell_trait = package
            .traits
            .iter()
            .find(|t| t.name == "AsCell")
            .map(|t| t.declaration);
        let mut as_cell_nominals = BTreeSet::new();
        let mut drop_impls_by_nominal = BTreeMap::new();
        let mut impls_by_interface: std::collections::HashMap<
            DeclarationId,
            Vec<&'a nir::program::Implementation>,
        > = std::collections::HashMap::new();
        let mut method_decls: std::collections::HashSet<DeclarationId> =
            package.method_links.iter().map(|m| m.declaration).collect();
        for imp in &package.implementations {
            if let Some(interface) = imp.interface {
                impls_by_interface.entry(interface).or_default().push(imp);
            }
            for &(_, body_id) in &imp.methods {
                method_decls.insert(body_id);
            }
            if let Some(as_cell_id) = as_cell_trait
                && imp.interface == Some(as_cell_id)
                && let Term::Nominal { declaration, .. } = &imp.subject
            {
                as_cell_nominals.insert(*declaration);
            }
            if let Some(drop_id) = drop_trait
                && imp.interface == Some(drop_id)
                && let Term::Nominal { declaration, .. } = &imp.subject
                && let Some((_, drop_fn_id)) = imp.methods.iter().find(|(name, _)| name == "drop")
            {
                drop_impls_by_nominal
                    .entry(*declaration)
                    .or_insert(*drop_fn_id);
            }
        }
        let functions_by_id = package
            .functions
            .iter()
            .map(|f| (f.declaration, f))
            .collect();
        let mut trait_methods_by_id = BTreeMap::new();
        for tr in &package.traits {
            for method in &tr.methods {
                trait_methods_by_id.insert((tr.declaration, method.declaration), method);
            }
        }
        let mut structs_by_id = std::collections::HashMap::with_capacity(package.structs.len());
        for s in &package.structs {
            structs_by_id.entry(s.declaration).or_insert(s);
        }
        let mut enums_by_id = std::collections::HashMap::with_capacity(package.enums.len());
        for e in &package.enums {
            enums_by_id.entry(e.declaration).or_insert(e);
        }
        let mut newtypes_by_id = std::collections::HashMap::with_capacity(package.newtypes.len());
        for n in &package.newtypes {
            newtypes_by_id.entry(n.declaration).or_insert(n);
        }
        Self {
            enum_decls,
            drop_trait,
            as_cell_trait,
            as_cell_nominals,
            functions_by_id,
            trait_methods_by_id,
            drop_impls_by_nominal,
            structs_by_id,
            enums_by_id,
            newtypes_by_id,
            impls_by_interface,
            method_decls,
        }
    }
}

enum IndexRef<'a> {
    Borrowed(&'a AnalyzerIndex<'a>),
    Owned(Box<AnalyzerIndex<'a>>),
}

impl<'a> std::ops::Deref for IndexRef<'a> {
    type Target = AnalyzerIndex<'a>;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(idx) => idx,
            Self::Owned(idx) => idx,
        }
    }
}

/// Package-scoped forward two-graph analyzer.
pub struct Analyzer<'a> {
    pub package: &'a Package,
    pub oracle: &'a dyn ContractOracle,
    pub current_package_id: u64,
    index: IndexRef<'a>,
    active_impl: Option<(&'a nir::program::Implementation, DeclarationId)>,
    call_self_subst: std::cell::RefCell<Option<(DeclarationId, Term)>>,
}

impl<'a> Analyzer<'a> {
    pub fn new(
        package: &'a Package,
        oracle: &'a dyn ContractOracle,
        current_package_id: u64,
    ) -> Self {
        Self {
            package,
            oracle,
            current_package_id,
            index: IndexRef::Owned(Box::new(AnalyzerIndex::new(package))),
            active_impl: None,
            call_self_subst: std::cell::RefCell::new(None),
        }
    }

    pub fn with_index(
        package: &'a Package,
        index: &'a AnalyzerIndex<'a>,
        oracle: &'a dyn ContractOracle,
        current_package_id: u64,
    ) -> Self {
        Self {
            package,
            oracle,
            current_package_id,
            index: IndexRef::Borrowed(index),
            active_impl: None,
            call_self_subst: std::cell::RefCell::new(None),
        }
    }

    pub fn with_active_impl(
        mut self,
        imp: &'a nir::program::Implementation,
        self_param: DeclarationId,
    ) -> Self {
        self.active_impl = Some((imp, self_param));
        self
    }

    fn resolve_concrete_trait_spec_method(
        &self,
        interface: DeclarationId,
        member: DeclarationId,
        subject: &Term,
        interface_arguments: &[Term],
    ) -> Option<(&'a Function, bool)> {
        let trait_method = self
            .index
            .trait_methods_by_id
            .get(&(interface, member))
            .copied()?;
        // First apply any active call-site `K::TraitMethod` `Self -> subject` binding
        // (e.g., calling `self.next()` on `OnceWithIter<T, c>` from `DoubleEndedIterator`).
        let call_subst_owned: Option<Term> = {
            let guard = self.call_self_subst.borrow();
            match (guard.as_ref(), subject) {
                (Some((call_self_param, call_subject)), Term::Rigid { declaration, .. })
                    if declaration == call_self_param =>
                {
                    Some(call_subject.clone())
                }
                _ => None,
            }
        };
        let effective_subject = call_subst_owned.as_ref().unwrap_or(subject);
        // Second: if we are currently verifying a method of `active_impl`, and this
        // `TraitMethod` targets the active impl itself (including blanket impls such
        // as `impl AsRef<T> for T where T`), resolve directly against `active_impl`.
        if let Some((imp, self_param)) = self.active_impl
            && imp.interface == Some(interface)
        {
            let is_trait_self = matches!(
                effective_subject,
                Term::Rigid { declaration, .. } if *declaration == self_param
            );
            let is_impl_self = effective_subject == &imp.subject
                && (interface_arguments.is_empty()
                    || interface_arguments == imp.interface_arguments.as_slice());
            if is_trait_self || is_impl_self {
                if let Some((_, body_id)) = imp
                    .methods
                    .iter()
                    .find(|(name, _)| *name == trait_method.name)
                {
                    return self
                        .index
                        .functions_by_id
                        .get(body_id)
                        .copied()
                        .map(|func| (func, trait_method.default == Some(*body_id)));
                }
                if let Some(default_id) = trait_method.default
                    && let Some(func) = self.index.functions_by_id.get(&default_id).copied()
                {
                    return Some((func, true));
                }
                return None;
            }
        }
        let resolved_subject = match (self.active_impl, effective_subject) {
            (Some((imp, self_param)), Term::Rigid { declaration, .. })
                if *declaration == self_param =>
            {
                &imp.subject
            }
            _ => effective_subject,
        };
        // Never resolve a concrete implementation for an unresolved generic `Rigid` subject.
        if matches!(resolved_subject, Term::Rigid { .. }) {
            return None;
        }
        if let Some(impls) = self.index.impls_by_interface.get(&interface) {
            for &imp in impls {
                if terms_same_concrete_head(&imp.subject, resolved_subject)
                    && let Some((_, body_id)) = imp
                        .methods
                        .iter()
                        .find(|(name, _)| *name == trait_method.name)
                {
                    if let Some(func) = self.index.functions_by_id.get(body_id).copied() {
                        let is_default = trait_method.default == Some(*body_id);
                        return Some((func, is_default));
                    }
                    // Concrete impl overrode this method, so never fall back to the trait default.
                    return None;
                }
            }
        }
        if let Some(default_id) = trait_method.default
            && let Some(func) = self.index.functions_by_id.get(&default_id).copied()
        {
            return Some((func, true));
        }
        None
    }

    fn can_unfold_trait_spec_fn(&self, callee_fn: &Function, is_default: bool) -> bool {
        is_default
            || callee_fn.declaration.package == self.current_package_id
            || spec_body_is_encapsulation_safe(&callee_fn.body, 0)
    }

    fn trait_spec_default_is_empty_view(
        &self,
        interface: DeclarationId,
        member: DeclarationId,
    ) -> bool {
        let Some(method) = self.index.trait_methods_by_id.get(&(interface, member)).copied() else {
            return false;
        };
        let Some(default_id) = method.default else {
            return false;
        };
        let Some(func) = self.index.functions_by_id.get(&default_id).copied() else {
            return false;
        };
        let body = match &func.body.kind {
            K::Block {
                statements,
                result: Some(r),
            } if statements.is_empty() => r.as_ref(),
            _ => &func.body,
        };
        match &body.kind {
            K::MemoryViewEmpty => true,
            K::Call { callee, .. } => self.is_named_builtin_spec(callee, "empty_view"),
            _ => false,
        }
    }

    fn trait_method_provenance_name(
        &self,
        interface: DeclarationId,
        member: DeclarationId,
    ) -> String {
        if let Some(method) = self.index.trait_methods_by_id.get(&(interface, member)) {
            format!("{}(...)", method.name)
        } else {
            format!("trait_spec#{member}")
        }
    }

    pub fn is_enum_type(&self, ty: &Term) -> bool {
        match ty {
            Term::Nominal { declaration, .. } => self.index.enum_decls.contains(declaration),
            Term::Optional(_) | Term::ErrorResult { .. } => true,
            _ => false,
        }
    }

    pub fn is_pointer_or_view_type(&self, ty: &Term) -> bool {
        self.is_pointer_or_view_type_inner(ty, 0)
    }

    fn is_pointer_or_view_type_inner(&self, ty: &Term, depth: usize) -> bool {
        if depth >= 4 {
            return false;
        }
        match ty {
            Term::Pointer(_) => true,
            Term::Primitive(P::Str | P::MemoryView) => true,
            Term::Nominal {
                declaration,
                arguments,
            } => {
                if self.index.as_cell_nominals.contains(declaration) {
                    return true;
                }
                if let Some(st) = self.index.structs_by_id.get(declaration).copied() {
                    if st.fields.iter().any(|(_, field_ty)| {
                        self.is_pointer_or_view_type_inner(field_ty, depth + 1)
                    }) {
                        return true;
                    }
                }
                if let Some(en) = self.index.enums_by_id.get(declaration).copied() {
                    if en.variants.iter().any(|v| {
                        v.fields
                            .iter()
                            .any(|field_ty| self.is_pointer_or_view_type_inner(field_ty, depth + 1))
                    }) {
                        return true;
                    }
                }
                if let Some(nt) = self.index.newtypes_by_id.get(declaration).copied()
                    && self.is_pointer_or_view_type_inner(&nt.representation, depth + 1)
                {
                    return true;
                }
                arguments
                    .iter()
                    .any(|arg| self.is_pointer_or_view_type_inner(arg, depth + 1))
            }
            Term::Optional(inner) => self.is_pointer_or_view_type_inner(inner, depth + 1),
            Term::ErrorResult { result, .. } => {
                self.is_pointer_or_view_type_inner(result, depth + 1)
            }
            Term::Record(fields) => fields
                .iter()
                .any(|(_, ty)| self.is_pointer_or_view_type_inner(ty, depth + 1)),
            Term::Tuple(items) => items
                .iter()
                .any(|ty| self.is_pointer_or_view_type_inner(ty, depth + 1)),
            Term::Closure { environment, .. } => environment
                .iter()
                .any(|ty| self.is_pointer_or_view_type_inner(ty, depth + 1)),
            _ => false,
        }
    }

    pub fn is_pure_scalar_type(&self, ty: &Term) -> bool {
        match ty {
            Term::Primitive(p) => !matches!(p, P::Str | P::MemoryView | P::MemoryEffect),
            _ => false,
        }
    }

    /// Returns `true` only when `ty` is statically proven to contain no pointers,
    /// `str`, `MemoryView`, `AsCell` views, closures, trait objects, runtime
    /// identities, or unresolved generic type parameters (e.g., primitives,
    /// unit/scalar enums such as `AllocErr`, `?bool`, `!AllocErr void`).
    pub fn type_contains_no_views(&self, ty: &Term) -> bool {
        self.type_contains_no_views_inner(ty, 0)
    }

    fn type_contains_no_views_inner(&self, ty: &Term, depth: usize) -> bool {
        if depth >= 6 {
            return false;
        }
        match ty {
            Term::Primitive(p) => !matches!(p, P::Str | P::MemoryView | P::MemoryEffect),
            Term::Optional(inner) => self.type_contains_no_views_inner(inner, depth + 1),
            Term::ErrorResult { errors, result } => {
                errors
                    .iter()
                    .all(|e| self.type_contains_no_views_inner(e, depth + 1))
                    && self.type_contains_no_views_inner(result, depth + 1)
            }
            Term::Tuple(items) => items
                .iter()
                .all(|t| self.type_contains_no_views_inner(t, depth + 1)),
            Term::Record(fields) => fields
                .iter()
                .all(|(_, t)| self.type_contains_no_views_inner(t, depth + 1)),
            Term::Nominal {
                declaration,
                arguments,
            } => {
                if self.index.as_cell_nominals.contains(declaration) {
                    return false;
                }
                if !arguments
                    .iter()
                    .all(|a| self.type_contains_no_views_inner(a, depth + 1))
                {
                    return false;
                }
                if let Some(st) = self.index.structs_by_id.get(declaration).copied() {
                    return st
                        .fields
                        .iter()
                        .all(|(_, f)| self.type_contains_no_views_inner(f, depth + 1));
                }
                if let Some(en) = self.index.enums_by_id.get(declaration).copied() {
                    return en.variants.iter().all(|v| {
                        v.fields
                            .iter()
                            .all(|f| self.type_contains_no_views_inner(f, depth + 1))
                    });
                }
                if let Some(nt) = self.index.newtypes_by_id.get(declaration).copied() {
                    return self.type_contains_no_views_inner(&nt.representation, depth + 1);
                }
                false
            }
            _ => false,
        }
    }

    /// Returns true if a container/object of type `container_ty` can store a value
    /// of type `value_ty` (matching directly, via type arguments such as `Vec<*i32>`,
    /// or inside struct/enum/newtype/tuple/record fields). Used so mutating methods
    /// like `Vec<*i32>.push(local.ref)` propagate dependencies onto the container,
    /// while read-only consumers like `Formatter<W>.write_str(name)` or
    /// `String.push_str(text)` do not spuriously bind the container to `str`.
    fn type_can_store_value_type(
        &self,
        container_ty: &Term,
        value_ty: &Term,
        depth: usize,
    ) -> bool {
        if depth >= 4 {
            return false;
        }
        if container_ty == value_ty {
            return true;
        }
        match container_ty {
            Term::Nominal {
                declaration,
                arguments,
            } => {
                if arguments
                    .iter()
                    .any(|arg| self.type_can_store_value_type(arg, value_ty, depth + 1))
                {
                    return true;
                }
                if let Some(st) = self.index.structs_by_id.get(declaration).copied()
                    && st.fields.iter().any(|(_, field_ty)| {
                        !matches!(field_ty, Term::Rigid { .. })
                            && self.type_can_store_value_type(field_ty, value_ty, depth + 1)
                    })
                {
                    return true;
                }
                if let Some(en) = self.index.enums_by_id.get(declaration).copied()
                    && en.variants.iter().any(|v| {
                        v.fields.iter().any(|field_ty| {
                            !matches!(field_ty, Term::Rigid { .. })
                                && self.type_can_store_value_type(field_ty, value_ty, depth + 1)
                        })
                    })
                {
                    return true;
                }
                if let Some(nt) = self.index.newtypes_by_id.get(declaration).copied()
                    && !matches!(nt.representation, Term::Rigid { .. })
                    && self.type_can_store_value_type(&nt.representation, value_ty, depth + 1)
                {
                    return true;
                }
                false
            }
            Term::Optional(inner) => self.type_can_store_value_type(inner, value_ty, depth + 1),
            Term::ErrorResult { result, .. } => {
                self.type_can_store_value_type(result, value_ty, depth + 1)
            }
            Term::Tuple(items) => items
                .iter()
                .any(|item| self.type_can_store_value_type(item, value_ty, depth + 1)),
            Term::Record(fields) => fields
                .iter()
                .any(|(_, ty)| self.type_can_store_value_type(ty, value_ty, depth + 1)),
            _ => false,
        }
    }

    /// Build initial entry state $\sigma_0$ for `function`, installing parameter
    /// resource nodes, pointer pointees, and `requires` facts.
    pub fn build_entry_state(
        &self,
        function: &Function,
        limits: &mut Limits,
    ) -> Result<(TwoGraphState, Vec<(ViewIdentity, ViewIdentity)>), Error> {
        let mut state = TwoGraphState::default();
        state.facts.view_containments = self.oracle.exported_containments().clone();
        state.scope_stack.push(Vec::new());
        let param_specs: Vec<(nir::Sort, Term)> = match function.signature.callable_signature() {
            Term::Function { parameters, .. } => {
                parameters.iter().map(|p| (p.sort, p.ty.clone())).collect()
            }
            _ => vec![],
        };
        let is_method = self.index.method_decls.contains(&function.declaration);

        for (idx, &local) in function.parameters.iter().enumerate() {
            let idx_u32 = idx as u32;
            let (sort, ty) = param_specs
                .get(idx)
                .cloned()
                .unwrap_or((nir::Sort::Runtime, Term::Primitive(P::Void)));
            let label = self
                .oracle
                .parameter_names(function.declaration)
                .and_then(|names| names.get(idx))
                .cloned()
                .unwrap_or_else(|| {
                    if idx == 0 && is_method {
                        "self".to_string()
                    } else {
                        format!("arg{idx}")
                    }
                });
            state.param_by_local.insert(local, idx_u32);
            state.param_labels.insert(idx_u32, label.clone());
            state.local_types.insert(local, ty.clone());
            if is_unsigned_int_type(&ty) {
                state.facts.add_relation(IntRelation::Le(
                    IndexTerm::Const(0),
                    IndexTerm::Param(idx_u32),
                ));
            }
            state
                .local_int_values
                .insert(local, IndexTerm::Param(idx_u32));

            let slot_inst = ResourceInstanceId::ParamSlot(idx_u32);
            state.resources.insert_alive(
                slot_inst,
                MemoryRootKind::Local,
                Cardinality::Singleton,
                self.is_enum_type(&ty),
                function.source,
                label.clone(),
            );

            // Staged `comptime` parameters (e.g. `comptime data: str` in `Splice`) live
            // in static `.constant` storage, not mutable runtime memory.
            if sort != nir::Sort::Runtime {
                if self.is_pointer_or_view_type(&ty) {
                    let view = ViewRecord::new(
                        ViewIdentity::RootTop(MemoryRootKind::Constant),
                        Cardinality::Singleton,
                        ViewProvenance::new(function.source, ".constant"),
                    );
                    state.local_views.insert(local, vec![view]);
                }
                continue;
            }

            // Establish pointee/view nodes for `*T`, `**T`, `str`, `Slice<T>`, and
            // struct parameters containing pointer/str fields.
            if let Term::Pointer(inner) = &ty {
                let pointee_inst = ResourceInstanceId::ParamPointee {
                    param: idx_u32,
                    deref_depth: 1,
                };
                let g1 = state.resources.insert_alive(
                    pointee_inst.clone(),
                    MemoryRootKind::External,
                    Cardinality::Summary,
                    self.is_enum_type(inner),
                    function.source,
                    label.clone(),
                );
                let view = ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: pointee_inst.clone(),
                        generation: g1,
                        path: ViewPath::Whole,
                    },
                    Cardinality::Summary,
                    ViewProvenance::new(function.source, label.clone()),
                );
                let dep = DepEdge {
                    target: view.identity.clone(),
                    kind: DepKind::Alive,
                    provenance: view.provenance.clone(),
                };
                state.local_views.insert(local, vec![view]);
                state.deps.set_strong(HolderKey::Local(local), vec![dep]);

                // Double-pointer or pointer-to-view parameter (`**T`, `*Slice<T>`, `*Iter`):
                // also seed depth-2 pointee for `p.*` / `p.field.*`.
                if self.is_pointer_or_view_type(inner) {
                    let depth2 = ResourceInstanceId::ParamPointee {
                        param: idx_u32,
                        deref_depth: 2,
                    };
                    state.resources.insert_alive(
                        depth2,
                        MemoryRootKind::External,
                        Cardinality::Summary,
                        false,
                        function.source,
                        format!("{label}.*"),
                    );
                }
            } else if self.is_pointer_or_view_type(&ty) {
                let pointee_inst = ResourceInstanceId::ParamPointee {
                    param: idx_u32,
                    deref_depth: 1,
                };
                let g1 = state.resources.insert_alive(
                    pointee_inst.clone(),
                    MemoryRootKind::External,
                    Cardinality::Summary,
                    false,
                    function.source,
                    label.clone(),
                );
                let view = ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: pointee_inst,
                        generation: g1,
                        path: ViewPath::Whole,
                    },
                    Cardinality::Summary,
                    ViewProvenance::new(function.source, label.clone()),
                );
                let dep = DepEdge {
                    target: view.identity.clone(),
                    kind: DepKind::Alive,
                    provenance: view.provenance.clone(),
                };
                state.local_views.insert(local, vec![view]);
                state.deps.set_strong(HolderKey::Local(local), vec![dep]);
            }
        }

        // Install `env_parameters` (e.g., runtime-dependent `quote .allocator: lift *A`).
        for (env_idx, env) in function.env_parameters.iter().enumerate() {
            let slot_id = (function.parameters.len() + env_idx) as u32;
            state.env_param_locals.push(env.binding);
            state.param_by_local.insert(env.binding, slot_id);
            state.param_labels.insert(slot_id, format!("env{env_idx}"));
            state.local_types.insert(env.binding, env.ty.clone());
            let pointee = ResourceInstanceId::ParamPointee {
                param: slot_id,
                deref_depth: 1,
            };
            let generation = state.resources.insert_alive(
                pointee.clone(),
                MemoryRootKind::External,
                Cardinality::Summary,
                false,
                function.source,
                format!("env{env_idx}"),
            );
            let view = ViewRecord::new(
                ViewIdentity::Grounded {
                    instance: pointee,
                    generation,
                    path: ViewPath::Whole,
                },
                Cardinality::Summary,
                ViewProvenance::new(function.source, format!("env{env_idx}")),
            );
            state.local_views.insert(env.binding, vec![view.clone()]);
            state.deps.set_strong(
                HolderKey::Local(env.binding),
                vec![DepEdge {
                    target: view.identity,
                    kind: DepKind::Alive,
                    provenance: view.provenance,
                }],
            );
        }

        // Install `requires` preconditions (extracting `separated` and scalar facts).
        let mut required_separations = Vec::new();
        for pre in &function.preconditions {
            self.assume_predicate(&mut state, pre, true, &mut required_separations, limits, 0)?;
        }
        Ok((state, required_separations))
    }

    /// Analyze a function body starting from `entry_state` (optionally enriched
    /// with a conditional `outcomes` case guard).
    pub fn analyze_body(
        &self,
        function: &Function,
        mut state: TwoGraphState,
        required_separations: Vec<(ViewIdentity, ViewIdentity)>,
        limits: &mut Limits,
    ) -> Result<BodyAnalysis, Error> {
        let entry_state = state.clone();
        let result = self.eval_expr(&mut state, &function.body, limits, 0)?;
        if !state.terminated {
            self.finish_return(&mut state, &result, function.body.source, limits, 0)?;
        }
        let external_footprint = state.footprint.external_only();
        let return_deps = state.return_deps.clone();
        Ok(BodyAnalysis {
            entry_state,
            exit_state: state,
            external_footprint,
            return_deps,
            required_separations,
        })
    }

    fn charge(&self, limits: &mut Limits, source: SourceRange) -> Result<(), Error> {
        limits.step(1).map_err(|_| {
            Error::new(
                ErrorKind::BudgetExceeded,
                source,
                "memory verification step budget exceeded",
            )
        })
    }

    /// Install facts from a predicate (`requires`, `if` branch, `case` guard).
    pub fn assume_predicate(
        &self,
        state: &mut TwoGraphState,
        pred: &Expr,
        truth: bool,
        separations_out: &mut Vec<(ViewIdentity, ViewIdentity)>,
        limits: &mut Limits,
        depth: usize,
    ) -> Result<(), Error> {
        self.charge(limits, pred.source)?;
        if depth >= MAX_EVAL_DEPTH {
            return Ok(());
        }
        match &pred.kind {
            K::And(a, b) if truth => {
                self.assume_predicate(state, a, true, separations_out, limits, depth + 1)?;
                self.assume_predicate(state, b, true, separations_out, limits, depth + 1)?;
            }
            K::Or(a, b) if !truth => {
                self.assume_predicate(state, a, false, separations_out, limits, depth + 1)?;
                self.assume_predicate(state, b, false, separations_out, limits, depth + 1)?;
            }
            K::Not(inner) => {
                self.assume_predicate(state, inner, !truth, separations_out, limits, depth + 1)?;
            }
            K::MemorySeparated(a, b) if truth => {
                let va = self.eval_view_expr(state, a, limits, depth + 1)?;
                let vb = self.eval_view_expr(state, b, limits, depth + 1)?;
                state
                    .facts
                    .add_separated(va.identity.clone(), vb.identity.clone());
                separations_out.push((va.identity, vb.identity));
            }
            K::Call {
                callee, arguments, ..
            } if truth
                && self.is_named_builtin_spec(callee, "separated")
                && arguments.len() == 2 =>
            {
                let va = self.eval_view_expr(state, &arguments[0].value, limits, depth + 1)?;
                let vb = self.eval_view_expr(state, &arguments[1].value, limits, depth + 1)?;
                state
                    .facts
                    .add_separated(va.identity.clone(), vb.identity.clone());
                separations_out.push((va.identity, vb.identity));
            }
            K::Call {
                callee, arguments, ..
            } => {
                let resolved_spec_fn = if let Some(decl) = self.callee_decl_id(callee)
                    && self.package.safety_contracts.is_spec(decl)
                {
                    self.index.functions_by_id.get(&decl).copied()
                } else if let K::TraitMethod {
                    interface,
                    interface_arguments,
                    member,
                    subject,
                    ..
                } = &callee.kind
                {
                    self.resolve_concrete_trait_spec_method(
                        *interface,
                        *member,
                        subject,
                        interface_arguments,
                    )
                    .filter(|(f, is_def)| self.can_unfold_trait_spec_fn(f, *is_def))
                    .map(|(f, _)| f)
                } else {
                    None
                };
                if let Some(callee_fn) = resolved_spec_fn
                    && arguments.len() == callee_fn.parameters.len()
                {
                    let mut sub_state = state.clone();
                    for (arg, &param_local) in arguments.iter().zip(&callee_fn.parameters) {
                        sub_state.param_by_local.remove(&param_local);
                        if arg.value.ty == Term::Primitive(nir::Primitive::MemoryView) {
                            if let Ok(v) =
                                self.eval_view_expr(state, &arg.value, limits, depth + 1)
                            {
                                sub_state.local_views.insert(param_local, vec![v]);
                            }
                        } else if let Ok(v) = self.eval_pointer_target_view(
                            state,
                            &arg.value,
                            pred.source,
                            depth + 1,
                        ) {
                            sub_state.local_views.insert(param_local, vec![v]);
                        }
                        if let K::Local(arg_id) = &arg.value.kind {
                            if let Some(&p) = state.param_by_local.get(arg_id) {
                                sub_state.param_by_local.insert(param_local, p);
                            }
                            if let Some(&b) = state.bool_facts.get(arg_id) {
                                sub_state.bool_facts.insert(param_local, b);
                            }
                        }
                        sub_state.local_int_values.insert(
                            param_local,
                            self.eval_index_term(state, &arg.value, depth + 1),
                        );
                    }
                    self.assume_predicate(
                        &mut sub_state,
                        &callee_fn.body,
                        truth,
                        separations_out,
                        limits,
                        depth + 1,
                    )?;
                    for (a, b) in sub_state.facts.separated_pairs {
                        state.facts.add_separated(a, b);
                    }
                    for rel in sub_state.facts.int_relations {
                        state.facts.add_relation(rel);
                    }
                }
            }
            K::Local(id) => {
                state.bool_facts.insert(*id, truth);
            }
            K::ScalarLess(a, b) => {
                let ta = self.eval_index_term(state, a, depth + 1);
                let tb = self.eval_index_term(state, b, depth + 1);
                if truth {
                    state.facts.add_relation(IntRelation::Lt(ta, tb));
                } else {
                    state.facts.add_relation(IntRelation::Le(tb, ta));
                }
            }
            K::ScalarLessEqual(a, b) => {
                let ta = self.eval_index_term(state, a, depth + 1);
                let tb = self.eval_index_term(state, b, depth + 1);
                if truth {
                    state.facts.add_relation(IntRelation::Le(ta, tb));
                } else {
                    state.facts.add_relation(IntRelation::Lt(tb, ta));
                }
            }
            K::ScalarGreater(a, b) => {
                let ta = self.eval_index_term(state, a, depth + 1);
                let tb = self.eval_index_term(state, b, depth + 1);
                if truth {
                    state.facts.add_relation(IntRelation::Lt(tb, ta));
                } else {
                    state.facts.add_relation(IntRelation::Le(ta, tb));
                }
            }
            K::ScalarGreaterEqual(a, b) => {
                let ta = self.eval_index_term(state, a, depth + 1);
                let tb = self.eval_index_term(state, b, depth + 1);
                if truth {
                    state.facts.add_relation(IntRelation::Le(tb, ta));
                } else {
                    state.facts.add_relation(IntRelation::Lt(ta, tb));
                }
            }
            K::ScalarEqual(a, b) => {
                let ta = self.eval_index_term(state, a, depth + 1);
                let tb = self.eval_index_term(state, b, depth + 1);
                if truth {
                    state.facts.add_relation(IntRelation::Eq(ta, tb));
                } else {
                    state.facts.add_relation(IntRelation::Ne(ta, tb));
                }
            }
            K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } => {
                self.assume_predicate(state, inner, truth, separations_out, limits, depth + 1)?;
            }
            K::Block {
                statements,
                result: Some(res),
            }
            | K::CallPreparation {
                statements,
                result: Some(res),
            } => {
                for stmt in statements {
                    self.exec_spec_view_stmt(state, stmt, limits, depth + 1)?;
                }
                self.assume_predicate(state, res, truth, separations_out, limits, depth + 1)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Evaluate a boolean condition against snapshot `state` with strict 3-valued semantics.
    pub fn eval_bool_condition(
        &self,
        state: &TwoGraphState,
        cond: &Expr,
        limits: &mut Limits,
        depth: usize,
    ) -> Result<TriBool, Error> {
        self.charge(limits, cond.source)?;
        if depth >= MAX_EVAL_DEPTH {
            return Ok(TriBool::Unknown);
        }
        Ok(match &cond.kind {
            K::Literal(Literal::Bool(b)) => {
                if *b {
                    TriBool::True
                } else {
                    TriBool::False
                }
            }
            K::Local(id) => match state.bool_facts.get(id) {
                Some(true) => TriBool::True,
                Some(false) => TriBool::False,
                None => TriBool::Unknown,
            },
            K::Not(inner) => self
                .eval_bool_condition(state, inner, limits, depth + 1)?
                .not(),
            K::And(a, b) => {
                let la = self.eval_bool_condition(state, a, limits, depth + 1)?;
                if la == TriBool::False {
                    return Ok(TriBool::False);
                }
                let lb = self.eval_bool_condition(state, b, limits, depth + 1)?;
                la.and(lb)
            }
            K::Or(a, b) => {
                let la = self.eval_bool_condition(state, a, limits, depth + 1)?;
                if la == TriBool::True {
                    return Ok(TriBool::True);
                }
                let lb = self.eval_bool_condition(state, b, limits, depth + 1)?;
                la.or(lb)
            }
            K::ScalarLess(a, b) => {
                let ta = self.eval_index_term(state, a, depth + 1);
                let tb = self.eval_index_term(state, b, depth + 1);
                state.facts.prove_lt(&ta, &tb)
            }
            K::ScalarLessEqual(a, b) => {
                let ta = self.eval_index_term(state, a, depth + 1);
                let tb = self.eval_index_term(state, b, depth + 1);
                state.facts.prove_le(&ta, &tb)
            }
            K::ScalarGreater(a, b) => {
                let ta = self.eval_index_term(state, a, depth + 1);
                let tb = self.eval_index_term(state, b, depth + 1);
                state.facts.prove_lt(&tb, &ta)
            }
            K::ScalarGreaterEqual(a, b) => {
                let ta = self.eval_index_term(state, a, depth + 1);
                let tb = self.eval_index_term(state, b, depth + 1);
                state.facts.prove_le(&tb, &ta)
            }
            K::ScalarEqual(a, b) => {
                let ta = self.eval_index_term(state, a, depth + 1);
                let tb = self.eval_index_term(state, b, depth + 1);
                state.facts.prove_eq(&ta, &tb)
            }
            K::MemorySeparated(a, b) => {
                let va = self.eval_view_expr(state, a, limits, depth + 1)?;
                let vb = self.eval_view_expr(state, b, limits, depth + 1)?;
                view_separated(&va.identity, &vb.identity, &state.facts)
            }
            K::Call {
                callee, arguments, ..
            } if self.is_named_builtin_spec(callee, "separated") && arguments.len() == 2 => {
                let va = self.eval_view_expr(state, &arguments[0].value, limits, depth + 1)?;
                let vb = self.eval_view_expr(state, &arguments[1].value, limits, depth + 1)?;
                view_separated(&va.identity, &vb.identity, &state.facts)
            }
            K::Call {
                callee, arguments, ..
            } => {
                let resolved_spec_fn = if let Some(decl) = self.callee_decl_id(callee)
                    && self.package.safety_contracts.is_spec(decl)
                {
                    self.index.functions_by_id.get(&decl).copied()
                } else if let K::TraitMethod {
                    interface,
                    interface_arguments,
                    member,
                    subject,
                    ..
                } = &callee.kind
                {
                    self.resolve_concrete_trait_spec_method(
                        *interface,
                        *member,
                        subject,
                        interface_arguments,
                    )
                    .filter(|(f, is_def)| self.can_unfold_trait_spec_fn(f, *is_def))
                    .map(|(f, _)| f)
                } else {
                    None
                };
                if let Some(callee_fn) = resolved_spec_fn
                    && arguments.len() == callee_fn.parameters.len()
                {
                    let mut sub_state = state.clone();
                    for (arg, &param_local) in arguments.iter().zip(&callee_fn.parameters) {
                        sub_state.param_by_local.remove(&param_local);
                        if arg.value.ty == Term::Primitive(nir::Primitive::MemoryView) {
                            if let Ok(v) =
                                self.eval_view_expr(state, &arg.value, limits, depth + 1)
                            {
                                sub_state.local_views.insert(param_local, vec![v]);
                            }
                        } else if let Ok(v) = self.eval_pointer_target_view(
                            state,
                            &arg.value,
                            cond.source,
                            depth + 1,
                        ) {
                            sub_state.local_views.insert(param_local, vec![v]);
                        }
                        if let K::Local(arg_id) = &arg.value.kind {
                            if let Some(&p) = state.param_by_local.get(arg_id) {
                                sub_state.param_by_local.insert(param_local, p);
                            }
                            if let Some(&b) = state.bool_facts.get(arg_id) {
                                sub_state.bool_facts.insert(param_local, b);
                            }
                        }
                        sub_state.local_int_values.insert(
                            param_local,
                            self.eval_index_term(state, &arg.value, depth + 1),
                        );
                    }
                    self.eval_bool_condition(&sub_state, &callee_fn.body, limits, depth + 1)?
                } else {
                    TriBool::Unknown
                }
            }
            K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } => {
                self.eval_bool_condition(state, inner, limits, depth + 1)?
            }
            K::Block {
                statements,
                result: Some(res),
            }
            | K::CallPreparation {
                statements,
                result: Some(res),
            } => {
                let mut block_state = state.clone();
                for stmt in statements {
                    self.exec_spec_view_stmt(&mut block_state, stmt, limits, depth + 1)?;
                }
                self.eval_bool_condition(&block_state, res, limits, depth + 1)?
            }
            _ => TriBool::Unknown,
        })
    }

    /// Evaluate a symbolic integer/SSA snapshot term (Hard Boundary 2).
    pub fn eval_index_term(&self, state: &TwoGraphState, expr: &Expr, depth: usize) -> IndexTerm {
        if depth >= MAX_EVAL_DEPTH {
            return IndexTerm::Opaque(expr.source.start as u64);
        }
        match &expr.kind {
            K::Literal(Literal::Integer(s)) => parse_int_literal(s, false).map_or_else(
                || IndexTerm::Opaque(expr.source.start as u64),
                IndexTerm::Const,
            ),
            K::Literal(Literal::PendingInteger { spelling, negative }) => {
                parse_int_literal(spelling, *negative).map_or_else(
                    || IndexTerm::Opaque(expr.source.start as u64),
                    IndexTerm::Const,
                )
            }
            K::Literal(Literal::SignedInteger(n)) => IndexTerm::Const(*n),
            K::Literal(Literal::UnsignedInteger(n)) => IndexTerm::Const(*n as i128),
            K::ComptimeValue(Term::Integer(int)) => int.to_signed(128).ok().map_or_else(
                || IndexTerm::Opaque(expr.source.start as u64),
                IndexTerm::Const,
            ),
            K::Local(id) => {
                if let Some(term) = state.local_int_values.get(id) {
                    term.clone()
                } else if let Some(&p) = state.param_by_local.get(id) {
                    IndexTerm::Param(p)
                } else {
                    IndexTerm::LocalSnap {
                        local: *id,
                        version: state.local_version(*id),
                    }
                }
            }
            K::IntegerBinary { op, left, right } => {
                let l = self.eval_index_term(state, left, depth + 1);
                let r = self.eval_index_term(state, right, depth + 1);
                match op {
                    nir::program::IntegerOp::Add => {
                        IndexTerm::Add(Box::new(l), Box::new(r)).simplify()
                    }
                    nir::program::IntegerOp::Subtract => {
                        IndexTerm::Sub(Box::new(l), Box::new(r)).simplify()
                    }
                    _ => IndexTerm::Opaque(expr.source.start as u64),
                }
            }
            K::Call {
                callee, arguments, ..
            } => {
                // Suffixed integer literals (`0usize`, `1u32`, etc.) lower to `LiteralInto.literal_into`.
                if let K::TraitMethod {
                    interface, member, ..
                } = &callee.kind
                    && arguments.len() == 1
                    && is_int_primitive_type(&expr.ty)
                    && self
                        .index
                        .trait_methods_by_id
                        .get(&(*interface, *member))
                        .is_some_and(|m| {
                            m.name == "literal_into" || m.name == "comptime_literal_into"
                        })
                {
                    return self.eval_index_term(state, &arguments[0].value, depth + 1);
                }
                if let Some(decl) = self.callee_decl_id(callee) {
                    // Unfold same-package `spec fn -> int` (e.g. `self.length()` -> `self.raw_len.*`)
                    // while keeping cross-package calls symbolic (Hard Boundary 1).
                    if decl.package == self.current_package_id
                        && let Some(callee_fn) = self.index.functions_by_id.get(&decl).copied()
                        && self.package.safety_contracts.is_spec(decl)
                        && arguments.len() == callee_fn.parameters.len()
                    {
                        let mut sub_state = state.clone();
                        for (arg, &param_local) in arguments.iter().zip(&callee_fn.parameters) {
                            sub_state.param_by_local.remove(&param_local);
                            if let Ok(v) = self.eval_pointer_target_view(
                                state,
                                &arg.value,
                                expr.source,
                                depth + 1,
                            ) {
                                sub_state.local_views.insert(param_local, vec![v]);
                            }
                            if let K::Local(arg_id) = &arg.value.kind
                                && let Some(&p) = state.param_by_local.get(arg_id)
                            {
                                sub_state.param_by_local.insert(param_local, p);
                            }
                            sub_state.local_int_values.insert(
                                param_local,
                                self.eval_index_term(state, &arg.value, depth + 1),
                            );
                        }
                        let body = match &callee_fn.body.kind {
                            K::Block {
                                statements,
                                result: Some(r),
                            } if statements.is_empty() => r.as_ref(),
                            _ => &callee_fn.body,
                        };
                        return self.eval_index_term(&sub_state, body, depth + 1);
                    }
                    let recv = arguments
                        .first()
                        .map(|a| Box::new(self.eval_symbolic_arg(state, &a.value, depth + 1)));
                    let rest = arguments
                        .iter()
                        .skip(1)
                        .map(|a| self.eval_symbolic_arg(state, &a.value, depth + 1))
                        .collect();
                    let snap_ver = recv
                        .as_deref()
                        .and_then(SymbolicArg::instance)
                        .and_then(|inst| state.resources.nodes.get(inst).map(|n| n.content_version))
                        .unwrap_or(0);
                    IndexTerm::SpecCall {
                        decl,
                        receiver: recv,
                        args: rest,
                        snapshot_ver: snap_ver,
                    }
                } else {
                    IndexTerm::Opaque(expr.source.start as u64)
                }
            }
            K::ReadPointer(ptr) => {
                if let Ok(view) = self.eval_pointer_target_view(state, ptr, expr.source, depth + 1)
                    && let Some(target) = Self::symbolic_arg_from_view(&view.identity)
                {
                    let content_ver = target
                        .instance()
                        .and_then(|inst| state.resources.nodes.get(inst).map(|n| n.content_version))
                        .unwrap_or(0);
                    return IndexTerm::FieldRead {
                        target: Box::new(target),
                        content_ver,
                    };
                }
                IndexTerm::Opaque(expr.source.start as u64)
            }
            K::Field { .. } | K::AnonymousField { .. } => {
                if let Ok(view) = self.eval_pointer_target_view(state, expr, expr.source, depth + 1)
                    && let Some(target) = Self::symbolic_arg_from_view(&view.identity)
                {
                    let content_ver = target
                        .instance()
                        .and_then(|inst| state.resources.nodes.get(inst).map(|n| n.content_version))
                        .unwrap_or(0);
                    return IndexTerm::FieldRead {
                        target: Box::new(target),
                        content_ver,
                    };
                }
                IndexTerm::Opaque(expr.source.start as u64)
            }
            K::NewtypeConvert(inner)
            | K::PrimitiveConvert(inner)
            | K::UnsafeScope(inner)
            | K::AssertReachability { value: inner, .. } => {
                self.eval_index_term(state, inner, depth + 1)
            }
            K::Block {
                statements,
                result: Some(res),
            }
            | K::CallPreparation {
                statements,
                result: Some(res),
            } => {
                let mut block_state = state.clone();
                let mut limits = Limits::default();
                for stmt in statements {
                    let _ =
                        self.exec_spec_view_stmt(&mut block_state, stmt, &mut limits, depth + 1);
                }
                self.eval_index_term(&block_state, res, depth + 1)
            }
            _ => IndexTerm::Opaque(expr.source.start as u64),
        }
    }

    fn symbolic_arg_from_view(view: &ViewIdentity) -> Option<SymbolicArg> {
        match view {
            ViewIdentity::Grounded {
                instance,
                generation,
                path,
            } => {
                match path {
                    ViewPath::Whole => Some(SymbolicArg::Instance(instance.clone(), *generation)),
                    ViewPath::Fields(steps) if !steps.is_empty() => Some(
                        SymbolicArg::InstancePath(instance.clone(), *generation, steps.clone()),
                    ),
                    _ => Some(SymbolicArg::Instance(instance.clone(), *generation)),
                }
            }
            _ => None,
        }
    }

    fn eval_symbolic_arg(&self, state: &TwoGraphState, expr: &Expr, depth: usize) -> SymbolicArg {
        match &expr.kind {
            K::Local(id) => {
                if let Some(views) = state.local_views.get(id)
                    && let Some(sym) = views
                        .first()
                        .and_then(|v| Self::symbolic_arg_from_view(&v.identity))
                {
                    return sym;
                }
                if let Some(&p) = state.param_by_local.get(id) {
                    let inst = ResourceInstanceId::ParamSlot(p);
                    return SymbolicArg::Instance(inst.clone(), state.resources.current_gen(&inst));
                }
                let inst = ResourceInstanceId::LocalSlot(*id);
                if state.resources.nodes.contains_key(&inst) {
                    return SymbolicArg::Instance(inst.clone(), state.resources.current_gen(&inst));
                }
                SymbolicArg::Int(self.eval_index_term(state, expr, depth + 1))
            }
            K::PointerField { .. }
            | K::PointerAnonymousField { .. }
            | K::Field { .. }
            | K::AnonymousField { .. }
            | K::ReadPointer(_)
            | K::MemoryAddrPtr(_)
            | K::Call { .. } => {
                if let Ok(view) = self.eval_pointer_target_view(state, expr, expr.source, depth + 1)
                    && let Some(sym) = Self::symbolic_arg_from_view(&view.identity)
                {
                    return sym;
                }
                SymbolicArg::Int(self.eval_index_term(state, expr, depth + 1))
            }
            K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } => {
                self.eval_symbolic_arg(state, inner, depth + 1)
            }
            K::Block {
                statements,
                result: Some(res),
            }
            | K::CallPreparation {
                statements,
                result: Some(res),
            } => {
                let mut block_state = state.clone();
                let mut limits = Limits::default();
                for stmt in statements {
                    let _ =
                        self.exec_spec_view_stmt(&mut block_state, stmt, &mut limits, depth + 1);
                }
                self.eval_symbolic_arg(&block_state, res, depth + 1)
            }
            K::Literal(Literal::Bool(b)) => SymbolicArg::Bool(*b),
            K::Literal(
                Literal::Integer(_) | Literal::SignedInteger(_) | Literal::UnsignedInteger(_),
            ) => SymbolicArg::Int(self.eval_index_term(state, expr, depth + 1)),
            K::AddressOf(inner) => self.eval_symbolic_arg(state, inner, depth + 1),
            _ => SymbolicArg::Int(self.eval_index_term(state, expr, depth + 1)),
        }
    }

    /// Evaluate a specification-layer `MemoryView` expression against snapshot `state`,
    /// respecting Hard Boundary 1 (encapsulation-aware `spec fn` unfolding).
    pub fn eval_view_expr(
        &self,
        state: &TwoGraphState,
        expr: &Expr,
        limits: &mut Limits,
        depth: usize,
    ) -> Result<ViewRecord, Error> {
        self.charge(limits, expr.source)?;
        if depth >= MAX_EVAL_DEPTH {
            return Err(Error::new(
                ErrorKind::BudgetExceeded,
                expr.source,
                "specification memory view evaluation exceeded maximum depth",
            ));
        }
        match &expr.kind {
            K::MemoryViewEmpty => Ok(ViewRecord::empty(expr.source)),
            K::MemoryViewRoot(root) => Ok(ViewRecord::new(
                ViewIdentity::RootTop(*root),
                Cardinality::Summary,
                ViewProvenance::new(expr.source, format!(".{}", root.as_str())),
            )),
            K::MemoryViewUnion(views) => {
                let mut records = Vec::with_capacity(views.len());
                for v in views {
                    records.push(self.eval_view_expr(state, v, limits, depth + 1)?);
                }
                Ok(ViewRecord::union(records, expr.source))
            }
            K::MemoryCellView(place_expr) => {
                self.eval_cell_place_view(state, place_expr, expr.source, depth + 1)
            }
            K::MemoryRefCellView { target, range } => {
                let base = self.eval_pointer_target_view(state, target, expr.source, depth + 1)?;
                let Some(range_expr) = range.as_deref() else {
                    return Ok(base);
                };
                let refined_path = self.eval_refcell_range_path(state, range_expr, depth + 1);
                let is_interval = matches!(refined_path, ViewPath::Interval { .. });
                let identity = refine_view_path(&base.identity, refined_path);
                let card = if is_interval {
                    Cardinality::Summary
                } else {
                    base.cardinality
                };
                Ok(ViewRecord::new(identity, card, base.provenance))
            }
            K::MemoryStrView(str_expr) => {
                self.eval_pointer_target_view(state, str_expr, expr.source, depth + 1)
            }
            K::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                // Builtin `union_view` / `empty_view` / `AsCell.as_cell` / user `spec fn`.
                if self.is_named_builtin_spec(callee, "empty_view") {
                    return Ok(ViewRecord::empty(expr.source));
                }
                if self.is_named_builtin_spec(callee, "union_view") {
                    let mut recs = Vec::new();
                    for arg in arguments {
                        recs.push(self.eval_view_expr(state, &arg.value, limits, depth + 1)?);
                    }
                    return Ok(ViewRecord::union(recs, expr.source));
                }
                // Unwrap `AsCell.as_cell(x)` directly to `x`'s pointer/str/view target
                // representation (including `ReadPointer` dereferences of `*Slice<T>`,
                // `*NonNull<T>`, or any user `AsCell` view value).
                if self.is_as_cell_call(callee) && arguments.len() == 1 {
                    let arg = &arguments[0].value;
                    if arg.ty == Term::Primitive(P::MemoryView) {
                        return self.eval_view_expr(state, arg, limits, depth + 1);
                    }
                    return self.eval_pointer_target_view(state, arg, expr.source, depth + 1);
                }
                // Hard Boundary 1: unfold `spec fn` ONLY if defined in the same package
                // (private fields visible); cross-package or trait `spec fn` stays Symbolic!
                if let Some(decl_id) = self.callee_decl_id(callee) {
                    if decl_id.package == self.current_package_id
                        && let Some(callee_fn) = self.index.functions_by_id.get(&decl_id).copied()
                        && self.package.safety_contracts.is_spec(decl_id)
                        && arguments.len() == callee_fn.parameters.len()
                    {
                        if let Some(unfolded) = self.try_unfold_spec_view(
                            state,
                            callee_fn,
                            arguments,
                            env_arguments,
                            limits,
                            depth + 1,
                        )? {
                            return Ok(unfolded);
                        }
                    }
                    let recv = arguments
                        .first()
                        .map(|a| self.eval_symbolic_arg(state, &a.value, depth + 1));
                    let rest = arguments
                        .iter()
                        .skip(1)
                        .map(|a| self.eval_symbolic_arg(state, &a.value, depth + 1))
                        .collect();
                    let snap_ver = recv
                        .as_ref()
                        .and_then(SymbolicArg::instance)
                        .and_then(|inst| state.resources.nodes.get(inst).map(|n| n.content_version))
                        .unwrap_or(0);
                    let name = self
                        .index
                        .functions_by_id
                        .get(&decl_id)
                        .map(|f| f.name.clone())
                        .unwrap_or_else(|| format!("spec#{decl_id}"));
                    return Ok(ViewRecord::new(
                        ViewIdentity::Symbolic {
                            spec_fn: decl_id,
                            receiver: recv,
                            args: rest,
                            snapshot_ver: snap_ver,
                        },
                        Cardinality::Summary,
                        ViewProvenance::new(expr.source, format!("{name}(...)")),
                    ));
                }
                if let K::TraitMethod {
                    interface,
                    interface_arguments,
                    member,
                    subject,
                    ..
                } = &callee.kind
                {
                    if let Some((callee_fn, is_default)) = self.resolve_concrete_trait_spec_method(
                        *interface,
                        *member,
                        subject,
                        interface_arguments,
                    ) && self.can_unfold_trait_spec_fn(callee_fn, is_default)
                        && arguments.len() == callee_fn.parameters.len()
                        && let Some(unfolded) = self.try_unfold_spec_view(
                            state,
                            callee_fn,
                            arguments,
                            env_arguments,
                            limits,
                            depth + 1,
                        )?
                    {
                        return Ok(unfolded);
                    }
                    let recv = arguments
                        .first()
                        .map(|a| self.eval_symbolic_arg(state, &a.value, depth + 1));
                    // Non-lending trait view protocols whose default is `empty_view()`
                    // (e.g. `Clone.clone_view`, `StepIterator.item_view`, `IntoIterator.iter_view`)
                    // never borrow a local variable's own stack slot; when invoked on a local
                    // slot `val.ref` for an opaque generic `T`, propagate only the views/deps
                    // already carried inside `val` (`docs/resource-management/reachability.md:56`).
                    if self.trait_spec_default_is_empty_view(*interface, *member) {
                        if let Some(ResourceInstanceId::LocalSlot(slot_local)) =
                            recv.as_ref().and_then(SymbolicArg::instance)
                        {
                            let mut contained = Vec::new();
                            if let Some(views) = state.local_views.get(slot_local) {
                                for v in views {
                                    if v.identity != ViewIdentity::Empty {
                                        contained.push(v.clone());
                                    }
                                }
                            }
                            for dep in state.deps.deps_of(&HolderKey::Local(*slot_local)) {
                                if dep.target != ViewIdentity::Empty {
                                    contained.push(ViewRecord::new(
                                        dep.target,
                                        Cardinality::Summary,
                                        dep.provenance,
                                    ));
                                }
                            }
                            if contained.is_empty() {
                                return Ok(ViewRecord::empty(expr.source));
                            }
                            return Ok(ViewRecord::union(contained, expr.source));
                        }
                        if let Some(arg0) = arguments.first()
                            && let K::Local(id) = &arg0.value.kind
                            && let Some(views) = state.local_views.get(id)
                            && !views.is_empty()
                        {
                            if views.iter().all(|v| v.identity == ViewIdentity::Empty) {
                                return Ok(ViewRecord::empty(expr.source));
                            }
                            if views
                                .iter()
                                .all(|v| matches!(v.identity, ViewIdentity::Symbolic { .. }))
                            {
                                return Ok(ViewRecord::union(views.clone(), expr.source));
                            }
                        }
                    }
                    let rest = arguments
                        .iter()
                        .skip(1)
                        .map(|a| self.eval_symbolic_arg(state, &a.value, depth + 1))
                        .collect();
                    let prov_name = self.trait_method_provenance_name(*interface, *member);
                    return Ok(ViewRecord::new(
                        ViewIdentity::Symbolic {
                            spec_fn: *member,
                            receiver: recv,
                            args: rest,
                            snapshot_ver: 0,
                        },
                        Cardinality::Summary,
                        ViewProvenance::new(expr.source, prov_name),
                    ));
                }
                Ok(ViewRecord::new(
                    ViewIdentity::RootTop(MemoryRootKind::External),
                    Cardinality::Summary,
                    ViewProvenance::new(expr.source, "external"),
                ))
            }
            K::Local(id) => {
                if let Some(views) = state.local_views.get(id)
                    && !views.is_empty()
                {
                    return Ok(ViewRecord::union(views.clone(), expr.source));
                }
                self.eval_pointer_target_view(state, expr, expr.source, depth + 1)
            }
            K::UnsafeScope(inner)
            | K::NewtypeConvert(inner)
            | K::AssertReachability { value: inner, .. } => {
                self.eval_view_expr(state, inner, limits, depth + 1)
            }
            K::Block { statements, result } | K::CallPreparation { statements, result } => {
                let mut block_state = state.clone();
                for stmt in statements {
                    self.exec_spec_view_stmt(&mut block_state, stmt, limits, depth + 1)?;
                }
                if let Some(res) = result {
                    self.eval_view_expr(&block_state, res, limits, depth + 1)
                } else {
                    Ok(ViewRecord::empty(expr.source))
                }
            }
            K::If {
                then_branch,
                else_branch,
                ..
            } => {
                let mut views = vec![self.eval_view_expr(state, then_branch, limits, depth + 1)?];
                if let Some(el) = else_branch {
                    views.push(self.eval_view_expr(state, el, limits, depth + 1)?);
                }
                Ok(ViewRecord::union(views, expr.source))
            }
            K::Match { value, arms } => {
                let scrutinee_view =
                    self.eval_pointer_target_view(state, value, expr.source, depth + 1)?;
                let scrutinee = ExprValue {
                    views: vec![scrutinee_view],
                    ..Default::default()
                };
                let mut views = Vec::new();
                for arm in arms {
                    let mut arm_state = state.clone();
                    self.bind_pattern(
                        &mut arm_state,
                        &arm.pattern,
                        &scrutinee,
                        &value.ty,
                        arm.body.source,
                        false,
                    )?;
                    views.push(self.eval_view_expr(&arm_state, &arm.body, limits, depth + 1)?);
                }
                Ok(ViewRecord::union(views, expr.source))
            }
            _ => self.eval_pointer_target_view(state, expr, expr.source, depth + 1),
        }
    }

    fn exec_spec_view_stmt(
        &self,
        state: &mut TwoGraphState,
        stmt: &Expr,
        limits: &mut Limits,
        depth: usize,
    ) -> Result<(), Error> {
        self.charge(limits, stmt.source)?;
        if depth >= MAX_EVAL_DEPTH {
            return Err(Error::new(
                ErrorKind::BudgetExceeded,
                stmt.source,
                "specification view statement evaluation exceeded maximum depth",
            ));
        }
        match &stmt.kind {
            K::Let { binding, value } => {
                match self.eval_view_expr(state, value, limits, depth + 1) {
                    Ok(view) => {
                        state.local_views.insert(*binding, vec![view]);
                    }
                    Err(err) if err.kind == ErrorKind::BudgetExceeded => return Err(err),
                    Err(_) => {}
                }
                if let K::Local(src_local) = &value.kind
                    && let Some(&param) = state.param_by_local.get(src_local)
                {
                    state.param_by_local.insert(*binding, param);
                }
                state
                    .local_int_values
                    .insert(*binding, self.eval_index_term(state, value, depth + 1));
            }
            K::Assign { place, value } if place.fields.is_empty() => {
                match self.eval_view_expr(state, value, limits, depth + 1) {
                    Ok(view) => {
                        state.local_views.insert(place.root, vec![view]);
                    }
                    Err(err) if err.kind == ErrorKind::BudgetExceeded => return Err(err),
                    Err(_) => {}
                }
                state
                    .local_int_values
                    .insert(place.root, self.eval_index_term(state, value, depth + 1));
            }
            K::Block { statements, result } | K::CallPreparation { statements, result } => {
                for inner in statements {
                    self.exec_spec_view_stmt(state, inner, limits, depth + 1)?;
                }
                if let Some(res) = result {
                    self.exec_spec_view_stmt(state, res, limits, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn try_unfold_spec_view(
        &self,
        caller_state: &TwoGraphState,
        callee: &Function,
        arguments: &[nir::program::CallArgument],
        env_arguments: &[Expr],
        limits: &mut Limits,
        depth: usize,
    ) -> Result<Option<ViewRecord>, Error> {
        if depth >= MAX_EVAL_DEPTH - 4 {
            return Ok(None);
        }
        let mut sub_state = caller_state.clone();
        for (arg, &param_local) in arguments.iter().zip(&callee.parameters) {
            match self.eval_view_expr(caller_state, &arg.value, limits, depth + 1) {
                Ok(view) => {
                    sub_state.local_views.insert(param_local, vec![view]);
                }
                Err(err) if err.kind == ErrorKind::BudgetExceeded => return Err(err),
                Err(_) => {}
            }
            if let K::Local(src_local) = &arg.value.kind {
                if let Some(&caller_param) = caller_state.param_by_local.get(src_local) {
                    sub_state.param_by_local.insert(param_local, caller_param);
                }
                let src_deps = caller_state.deps.deps_of(&HolderKey::Local(*src_local));
                if !src_deps.is_empty() {
                    sub_state
                        .deps
                        .set_strong(HolderKey::Local(param_local), src_deps);
                }
            }
            sub_state.local_int_values.insert(
                param_local,
                self.eval_index_term(caller_state, &arg.value, depth + 1),
            );
        }
        if !env_arguments.is_empty() {
            for (env_expr, callee_env) in env_arguments.iter().zip(&callee.env_parameters) {
                match self.eval_view_expr(caller_state, env_expr, limits, depth + 1) {
                    Ok(view) => {
                        sub_state.local_views.insert(callee_env.binding, vec![view]);
                    }
                    Err(err) if err.kind == ErrorKind::BudgetExceeded => return Err(err),
                    Err(_) => {}
                }
                if let K::Local(src_local) = &env_expr.kind {
                    if let Some(&caller_param) = caller_state.param_by_local.get(src_local) {
                        sub_state
                            .param_by_local
                            .insert(callee_env.binding, caller_param);
                    }
                    let src_deps = caller_state.deps.deps_of(&HolderKey::Local(*src_local));
                    if !src_deps.is_empty() {
                        sub_state
                            .deps
                            .set_strong(HolderKey::Local(callee_env.binding), src_deps);
                    }
                }
            }
        } else if !callee.env_parameters.is_empty() {
            for (&caller_env_local, callee_env) in caller_state
                .env_param_locals
                .iter()
                .zip(&callee.env_parameters)
            {
                if let Some(views) = caller_state.local_views.get(&caller_env_local) {
                    sub_state
                        .local_views
                        .insert(callee_env.binding, views.clone());
                }
                if let Some(&caller_param) = caller_state.param_by_local.get(&caller_env_local) {
                    sub_state
                        .param_by_local
                        .insert(callee_env.binding, caller_param);
                }
                let src_deps = caller_state
                    .deps
                    .deps_of(&HolderKey::Local(caller_env_local));
                if !src_deps.is_empty() {
                    sub_state
                        .deps
                        .set_strong(HolderKey::Local(callee_env.binding), src_deps);
                }
            }
        }
        // Unfold straight-line body expression.
        let body_expr = match &callee.body.kind {
            K::Block {
                statements,
                result: Some(res),
            } if statements.is_empty() => res.as_ref(),
            _ => &callee.body,
        };
        let view = self.eval_view_expr(&sub_state, body_expr, limits, depth + 1)?;
        Ok(Some(view))
    }

    fn eval_cell_place_view(
        &self,
        state: &TwoGraphState,
        place_expr: &Expr,
        site: SourceRange,
        depth: usize,
    ) -> Result<ViewRecord, Error> {
        if depth >= MAX_EVAL_DEPTH {
            return Ok(ViewRecord::new(
                ViewIdentity::RootTop(MemoryRootKind::External),
                Cardinality::Summary,
                ViewProvenance::new(site, "'cell"),
            ));
        }
        match &place_expr.kind {
            K::Local(id) => {
                let (inst, label) = if let Some(&p) = state.param_by_local.get(id) {
                    (
                        ResourceInstanceId::ParamSlot(p),
                        state
                            .param_labels
                            .get(&p)
                            .cloned()
                            .unwrap_or_else(|| format!("arg{p}")),
                    )
                } else {
                    (
                        ResourceInstanceId::LocalSlot(*id),
                        format!("local#{}", id.index),
                    )
                };
                let generation = state.resources.current_gen(&inst);
                let card = state
                    .resources
                    .nodes
                    .get(&inst)
                    .map_or(Cardinality::Singleton, |n| n.cardinality);
                Ok(ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: inst,
                        generation,
                        path: ViewPath::Whole,
                    },
                    card,
                    ViewProvenance::new(site, format!("{label}'cell")),
                ))
            }
            K::StaticAddress(decl) => {
                let inst = ResourceInstanceId::StaticSlot(*decl);
                let generation = state.resources.current_gen(&inst);
                Ok(ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: inst,
                        generation,
                        path: ViewPath::Whole,
                    },
                    Cardinality::Singleton,
                    ViewProvenance::new(site, format!("static#{decl}'cell")),
                ))
            }
            K::ReadPointer(ptr) => {
                // `(*ptr)'cell` or static `total` (`ReadPointer(StaticAddress(total))`)
                if let K::StaticAddress(decl) = &ptr.kind {
                    let inst = ResourceInstanceId::StaticSlot(*decl);
                    let generation = state.resources.current_gen(&inst);
                    return Ok(ViewRecord::new(
                        ViewIdentity::Grounded {
                            instance: inst,
                            generation,
                            path: ViewPath::Whole,
                        },
                        Cardinality::Singleton,
                        ViewProvenance::new(site, format!("static#{decl}'cell")),
                    ));
                }
                self.eval_pointer_target_view(state, ptr, site, depth + 1)
            }
            K::Field { value, index, .. } | K::AnonymousField { value, index, .. } => {
                let base = self.eval_cell_place_view(state, value, site, depth + 1)?;
                let step = FieldStep::StructField(*index as u32);
                Ok(ViewRecord::new(
                    append_view_field(&base.identity, step),
                    base.cardinality,
                    ViewProvenance::new(
                        site,
                        format!("{}.field{index}", base.provenance.description),
                    ),
                ))
            }
            K::PointerField { pointer, index, .. }
            | K::PointerAnonymousField { pointer, index, .. } => {
                let base = self.eval_pointer_target_view(state, pointer, site, depth + 1)?;
                let step = FieldStep::StructField(*index as u32);
                Ok(ViewRecord::new(
                    append_view_field(&base.identity, step),
                    base.cardinality,
                    ViewProvenance::new(
                        site,
                        format!("{}.field{index}", base.provenance.description),
                    ),
                ))
            }
            K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } => {
                self.eval_cell_place_view(state, inner, site, depth + 1)
            }
            _ => self.eval_pointer_target_view(state, place_expr, site, depth + 1),
        }
    }

    fn eval_pointer_target_view(
        &self,
        state: &TwoGraphState,
        ptr_expr: &Expr,
        site: SourceRange,
        depth: usize,
    ) -> Result<ViewRecord, Error> {
        if depth >= MAX_EVAL_DEPTH {
            return Ok(ViewRecord::new(
                ViewIdentity::RootTop(MemoryRootKind::External),
                Cardinality::Summary,
                ViewProvenance::new(site, "external"),
            ));
        }
        match &ptr_expr.kind {
            K::Local(id) => {
                if let Some(views) = state.local_views.get(id)
                    && !views.is_empty()
                {
                    return Ok(ViewRecord::union(views.clone(), site));
                }
                let local_deps = state.deps.deps_of(&HolderKey::Local(*id));
                if !local_deps.is_empty() {
                    let recs = local_deps
                        .into_iter()
                        .map(|d| ViewRecord::new(d.target, Cardinality::Summary, d.provenance))
                        .collect();
                    return Ok(ViewRecord::union(recs, site));
                }
                if let Some(&p) = state.param_by_local.get(id) {
                    let inst = ResourceInstanceId::ParamPointee {
                        param: p,
                        deref_depth: 1,
                    };
                    let generation = state.resources.current_gen(&inst);
                    let label = state
                        .param_labels
                        .get(&p)
                        .cloned()
                        .unwrap_or_else(|| format!("arg{p}"));
                    return Ok(ViewRecord::new(
                        ViewIdentity::Grounded {
                            instance: inst,
                            generation,
                            path: ViewPath::Whole,
                        },
                        Cardinality::Summary,
                        ViewProvenance::new(site, label),
                    ));
                }
                let inst = ResourceInstanceId::LocalSlot(*id);
                let generation = state.resources.current_gen(&inst);
                Ok(ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: inst,
                        generation,
                        path: ViewPath::Whole,
                    },
                    Cardinality::Singleton,
                    ViewProvenance::new(site, format!("local#{}", id.index)),
                ))
            }
            K::AddressOf(inner) => self.eval_cell_place_view(state, inner, site, depth + 1),
            K::StaticAddress(decl) => {
                let inst = ResourceInstanceId::StaticSlot(*decl);
                let generation = state.resources.current_gen(&inst);
                Ok(ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: inst,
                        generation,
                        path: ViewPath::Whole,
                    },
                    Cardinality::Singleton,
                    ViewProvenance::new(site, format!("static#{decl}")),
                ))
            }
            K::ConstAddress { declaration, .. } => {
                let inst = ResourceInstanceId::ConstSlot(*declaration);
                let generation = state.resources.current_gen(&inst);
                Ok(ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: inst,
                        generation,
                        path: ViewPath::Whole,
                    },
                    Cardinality::Singleton,
                    ViewProvenance::new(site, ".constant"),
                ))
            }
            K::Literal(Literal::String(_)) => Ok(ViewRecord::new(
                ViewIdentity::RootTop(MemoryRootKind::Constant),
                Cardinality::Singleton,
                ViewProvenance::new(site, ".constant"),
            )),
            K::PointerField { pointer, index, .. }
            | K::PointerAnonymousField { pointer, index, .. } => {
                let base = self.eval_pointer_target_view(state, pointer, site, depth + 1)?;
                let step = FieldStep::StructField(*index as u32);
                Ok(ViewRecord::new(
                    append_view_field(&base.identity, step),
                    base.cardinality,
                    ViewProvenance::new(
                        site,
                        format!("{}.field{index}", base.provenance.description),
                    ),
                ))
            }
            K::ReadPointer(inner) => {
                // E.g. `self.pointer.*` (where `self.pointer: **i32`), `s.subslice_from(...)`
                // (`AsCell.as_cell((s.ref).*)` -> reads `LocalSlot(s)`'s tracked views), or `target_ptr`.
                let base = self.eval_pointer_target_view(state, inner, site, depth + 1)?;
                Ok(deref_view_record(state, &base, site, 0))
            }
            K::Field { value, index, .. } | K::AnonymousField { value, index, .. } => {
                let base = self.eval_pointer_target_view(state, value, site, depth + 1)?;
                let step = FieldStep::StructField(*index as u32);
                Ok(ViewRecord::new(
                    append_view_field(&base.identity, step),
                    base.cardinality,
                    ViewProvenance::new(
                        site,
                        format!("{}.field{index}", base.provenance.description),
                    ),
                ))
            }
            K::MemoryAddrPtr(addr_expr) => {
                // Spec pointer cast (`spec_ptr_cast<From, To>(ptr)`) preserves pointer target view;
                // address-to-pointer (`ptr_from_addr<T>(self.raw_addr.*)`) tracks container owned heap.
                if matches!(addr_expr.ty, Term::Pointer(_)) {
                    self.eval_pointer_target_view(state, addr_expr, site, depth + 1)
                } else {
                    self.eval_addr_origin_view(state, addr_expr, site, depth + 1)
                }
            }
            K::Call {
                callee, arguments, ..
            } => {
                if let Some(decl_id) = self.callee_decl_id(callee)
                    && let Some(callee_fn) = self.index.functions_by_id.get(&decl_id).copied()
                {
                    let body = match &callee_fn.body.kind {
                        K::Block {
                            statements,
                            result: Some(r),
                        } if statements.is_empty() => r.as_ref(),
                        _ => &callee_fn.body,
                    };
                    // Unfold spec pointer helper functions (e.g. `spec_ptr_cast`, `ptr_from_addr`).
                    if self.package.safety_contracts.is_spec(decl_id)
                        && arguments.len() == callee_fn.parameters.len()
                    {
                        if let K::MemoryAddrPtr(inner_arg) = &body.kind
                            && let K::Local(param_id) = &inner_arg.kind
                            && callee_fn.parameters.first() == Some(param_id)
                            && arguments.len() == 1
                        {
                            let arg = &arguments[0].value;
                            return if matches!(arg.ty, Term::Pointer(_)) {
                                self.eval_pointer_target_view(state, arg, site, depth + 1)
                            } else {
                                self.eval_addr_origin_view(state, arg, site, depth + 1)
                            };
                        }
                        let mut sub_state = state.clone();
                        for (arg, &param_local) in arguments.iter().zip(&callee_fn.parameters) {
                            sub_state.param_by_local.remove(&param_local);
                            if let Ok(v) =
                                self.eval_pointer_target_view(state, &arg.value, site, depth + 1)
                            {
                                sub_state.local_views.insert(param_local, vec![v]);
                            }
                            if let K::Local(arg_id) = &arg.value.kind
                                && let Some(&p) = state.param_by_local.get(arg_id)
                            {
                                sub_state.param_by_local.insert(param_local, p);
                            }
                        }
                        return self.eval_pointer_target_view(&sub_state, body, site, depth + 1);
                    }
                    // Check if callee directly wraps `MemRawPtr` (e.g. `builtin.mem.raw_ptr(addr)`).
                    let inner_body = match &body.kind {
                        K::UnsafeScope(inner) => inner.as_ref(),
                        _ => body,
                    };
                    if matches!(
                        &inner_body.kind,
                        K::Intrinsic {
                            binding: Some(b),
                            ..
                        } if matches!(b.operation(), IntrinsicOp::MemRawPtr)
                    ) && arguments.len() == 1
                    {
                        return self.eval_addr_origin_view(
                            state,
                            &arguments[0].value,
                            site,
                            depth + 1,
                        );
                    }
                    // Otherwise, if callee declares `&r T` return reachability (e.g. `ManuallyDrop.get(*self) -> &self *T`),
                    // evaluate its declared reachability targets in the argument snapshot.
                    if !callee_fn.result_reachability.is_empty()
                        && arguments.len() == callee_fn.parameters.len()
                    {
                        let mut sub_state = state.clone();
                        for (arg, &param_local) in arguments.iter().zip(&callee_fn.parameters) {
                            sub_state.param_by_local.remove(&param_local);
                            if let Ok(v) =
                                self.eval_pointer_target_view(state, &arg.value, site, depth + 1)
                            {
                                sub_state.local_views.insert(param_local, vec![v]);
                            }
                        }
                        let mut mapped = Vec::new();
                        let mut limits = Limits::default();
                        for target in &callee_fn.result_reachability {
                            if let Ok(v) = self.eval_view_expr(
                                &sub_state,
                                &target.view,
                                &mut limits,
                                depth + 1,
                            ) {
                                mapped.push(v);
                            }
                        }
                        if !mapped.is_empty() {
                            return Ok(ViewRecord::union(mapped, site));
                        }
                    }
                }
                Ok(ViewRecord::new(
                    ViewIdentity::RootTop(MemoryRootKind::External),
                    Cardinality::Summary,
                    ViewProvenance::new(site, "external"),
                ))
            }
            K::UnsafeScope(inner)
            | K::NewtypeConvert(inner)
            | K::AssertReachability { value: inner, .. } => {
                self.eval_pointer_target_view(state, inner, site, depth + 1)
            }
            K::Block {
                statements,
                result: Some(res),
            }
            | K::CallPreparation {
                statements,
                result: Some(res),
            } => {
                let mut block_state = state.clone();
                let mut limits = Limits::default();
                for stmt in statements {
                    let _ =
                        self.exec_spec_view_stmt(&mut block_state, stmt, &mut limits, depth + 1);
                }
                self.eval_pointer_target_view(&block_state, res, site, depth + 1)
            }
            _ => Ok(ViewRecord::new(
                ViewIdentity::RootTop(MemoryRootKind::External),
                Cardinality::Summary,
                ViewProvenance::new(site, "external"),
            )),
        }
    }

    fn eval_addr_origin_view(
        &self,
        state: &TwoGraphState,
        addr_expr: &Expr,
        site: SourceRange,
        depth: usize,
    ) -> Result<ViewRecord, Error> {
        if depth >= MAX_EVAL_DEPTH {
            return Ok(ViewRecord::new(
                ViewIdentity::RootTop(MemoryRootKind::Heap),
                Cardinality::Summary,
                ViewProvenance::new(site, ".heap"),
            ));
        }
        match &addr_expr.kind {
            K::Field { value, .. } | K::AnonymousField { value, .. } => {
                if let K::Local(id) = &value.kind
                    && let Some(&param) = state.param_by_local.get(id)
                {
                    let inst = ResourceInstanceId::ParamOwnedHeap { param, tag: 0 };
                    let generation = state.resources.current_gen(&inst);
                    let label = state
                        .param_labels
                        .get(&param)
                        .cloned()
                        .unwrap_or_else(|| format!("arg{param}"));
                    return Ok(ViewRecord::new(
                        ViewIdentity::Grounded {
                            instance: inst,
                            generation,
                            path: ViewPath::Whole,
                        },
                        Cardinality::Summary,
                        ViewProvenance::new(site, format!("{label}.buffer()")),
                    ));
                }
                self.eval_addr_origin_view(state, value, site, depth + 1)
            }
            K::ReadPointer(ptr) => self.eval_addr_origin_view(state, ptr, site, depth + 1),
            K::PointerField { pointer, .. } | K::PointerAnonymousField { pointer, .. } => {
                if let K::Local(id) = &pointer.kind {
                    let param_opt = state.param_by_local.get(id).copied().or_else(|| {
                        state.local_views.get(id).and_then(|views| {
                            views.iter().find_map(|v| match &v.identity {
                                ViewIdentity::Grounded {
                                    instance: ResourceInstanceId::ParamPointee { param, .. },
                                    ..
                                } => Some(*param),
                                _ => None,
                            })
                        })
                    });
                    if let Some(param) = param_opt {
                        let inst = ResourceInstanceId::ParamOwnedHeap { param, tag: 0 };
                        let generation = state.resources.current_gen(&inst);
                        let label = state
                            .param_labels
                            .get(&param)
                            .cloned()
                            .unwrap_or_else(|| format!("arg{param}"));
                        return Ok(ViewRecord::new(
                            ViewIdentity::Grounded {
                                instance: inst,
                                generation,
                                path: ViewPath::Whole,
                            },
                            Cardinality::Summary,
                            ViewProvenance::new(site, format!("{label}.buffer()")),
                        ));
                    }
                }
                self.eval_addr_origin_view(state, pointer, site, depth + 1)
            }
            _ => Ok(ViewRecord::new(
                ViewIdentity::RootTop(MemoryRootKind::Heap),
                Cardinality::Summary,
                ViewProvenance::new(site, ".heap"),
            )),
        }
    }

    fn eval_refcell_range_path(
        &self,
        state: &TwoGraphState,
        range_expr: &Expr,
        depth: usize,
    ) -> ViewPath {
        match &range_expr.kind {
            K::Record {
                declaration,
                fields,
            } => {
                let name = self
                    .index
                    .structs_by_id
                    .get(declaration)
                    .map(|s| s.name.as_str())
                    .unwrap_or("");
                match (name, fields.as_slice()) {
                    ("Range", [start, end]) => ViewPath::Interval {
                        start: self.eval_index_term(state, start, depth + 1),
                        end: self.eval_index_term(state, end, depth + 1),
                        inclusive: false,
                    },
                    ("RangeInclusive", [start, end]) => ViewPath::Interval {
                        start: self.eval_index_term(state, start, depth + 1),
                        end: self.eval_index_term(state, end, depth + 1),
                        inclusive: true,
                    },
                    ("RangeTo", [end]) => ViewPath::Interval {
                        start: IndexTerm::Const(0),
                        end: self.eval_index_term(state, end, depth + 1),
                        inclusive: false,
                    },
                    ("RangeToInclusive", [end]) => ViewPath::Interval {
                        start: IndexTerm::Const(0),
                        end: self.eval_index_term(state, end, depth + 1),
                        inclusive: true,
                    },
                    _ => ViewPath::Whole,
                }
            }
            _ => ViewPath::Element(self.eval_index_term(state, range_expr, depth + 1)),
        }
    }

    /// Evaluate a specification-layer `MemoryEffect` expression against snapshot `state`.
    pub fn eval_effect_expr(
        &self,
        state: &TwoGraphState,
        expr: &Expr,
        limits: &mut Limits,
        depth: usize,
    ) -> Result<EffectFootprint, Error> {
        self.charge(limits, expr.source)?;
        if depth >= MAX_EVAL_DEPTH {
            return Err(Error::new(
                ErrorKind::BudgetExceeded,
                expr.source,
                "specification memory effect evaluation exceeded maximum depth",
            ));
        }
        let mut out = EffectFootprint::default();
        match &expr.kind {
            K::MemoryEffectAtomic { kind, view, target } => match kind {
                AtomicMemoryEffectKind::Read => {
                    if let Some(v) = view {
                        out.record_read(self.eval_view_expr(state, v, limits, depth + 1)?);
                    }
                }
                AtomicMemoryEffectKind::Write => {
                    if let Some(v) = view {
                        out.record_write(self.eval_view_expr(state, v, limits, depth + 1)?);
                    }
                }
                AtomicMemoryEffectKind::Kill => {
                    if let Some(v) = view {
                        out.record_kill(self.eval_view_expr(state, v, limits, depth + 1)?);
                    }
                }
                AtomicMemoryEffectKind::Move => {
                    if let Some(v) = view {
                        out.record_move(self.eval_view_expr(state, v, limits, depth + 1)?);
                    }
                }
                AtomicMemoryEffectKind::Connect => {
                    if let (Some(h), Some(t)) = (view, target) {
                        let hv = self.eval_view_expr(state, h, limits, depth + 1)?;
                        let tv = self.eval_view_expr(state, t, limits, depth + 1)?;
                        out.record_connect(hv, tv);
                    }
                }
                AtomicMemoryEffectKind::System => {
                    out.record_system(expr.source);
                }
                AtomicMemoryEffectKind::Empty => {}
            },
            K::MemoryEffectJoin(a, b) | K::And(a, b) => {
                let fa = self.eval_effect_expr(state, a, limits, depth + 1)?;
                let fb = self.eval_effect_expr(state, b, limits, depth + 1)?;
                out.union_with(&fa);
                out.union_with(&fb);
            }
            K::Call {
                callee, arguments, ..
            } => {
                if self.is_named_builtin_spec(callee, "read") {
                    for arg in arguments {
                        out.record_read(self.eval_view_expr(
                            state,
                            &arg.value,
                            limits,
                            depth + 1,
                        )?);
                    }
                } else if self.is_named_builtin_spec(callee, "write") {
                    for arg in arguments {
                        out.record_write(self.eval_view_expr(
                            state,
                            &arg.value,
                            limits,
                            depth + 1,
                        )?);
                    }
                } else if self.is_named_builtin_spec(callee, "kill") {
                    for arg in arguments {
                        out.record_kill(self.eval_view_expr(
                            state,
                            &arg.value,
                            limits,
                            depth + 1,
                        )?);
                    }
                } else if self.is_named_builtin_spec(callee, "move") {
                    for arg in arguments {
                        out.record_move(self.eval_view_expr(
                            state,
                            &arg.value,
                            limits,
                            depth + 1,
                        )?);
                    }
                } else if self.is_named_builtin_spec(callee, "modify") {
                    for arg in arguments {
                        let v = self.eval_view_expr(state, &arg.value, limits, depth + 1)?;
                        out.record_read(v.clone());
                        out.record_write(v);
                    }
                } else if self.is_named_builtin_spec(callee, "connect") && arguments.len() == 2 {
                    let h = self.eval_view_expr(state, &arguments[0].value, limits, depth + 1)?;
                    let t = self.eval_view_expr(state, &arguments[1].value, limits, depth + 1)?;
                    out.record_connect(h, t);
                } else if self.is_named_builtin_spec(callee, "system") {
                    out.record_system(expr.source);
                } else if self.is_named_builtin_spec(callee, "empty_effect") {
                    // Empty footprint.
                } else if let Some(decl_id) = self.callee_decl_id(callee)
                    && let Some(callee_fn) = self.index.functions_by_id.get(&decl_id).copied()
                    && self.package.safety_contracts.is_spec(decl_id)
                    && arguments.len() == callee_fn.parameters.len()
                {
                    // Expand `spec fn` effect combinator (e.g., user-defined or builtin combinators).
                    let mut sub_state = state.clone();
                    for (arg, &param_local) in arguments.iter().zip(&callee_fn.parameters) {
                        if let Ok(v) = self.eval_view_expr(state, &arg.value, limits, depth + 1) {
                            sub_state.local_views.insert(param_local, vec![v]);
                        }
                        sub_state.local_int_values.insert(
                            param_local,
                            self.eval_index_term(state, &arg.value, depth + 1),
                        );
                    }
                    let body = match &callee_fn.body.kind {
                        K::Block {
                            statements,
                            result: Some(res),
                        } if statements.is_empty() => res.as_ref(),
                        _ => &callee_fn.body,
                    };
                    let sub_eff = self.eval_effect_expr(&sub_state, body, limits, depth + 1)?;
                    out.union_with(&sub_eff);
                } else if let K::TraitMethod {
                    interface,
                    interface_arguments,
                    member,
                    subject,
                    ..
                } = &callee.kind
                    && let Some((callee_fn, is_default)) = self.resolve_concrete_trait_spec_method(
                        *interface,
                        *member,
                        subject,
                        interface_arguments,
                    )
                    && self.can_unfold_trait_spec_fn(callee_fn, is_default)
                    && arguments.len() == callee_fn.parameters.len()
                {
                    let mut sub_state = state.clone();
                    for (arg, &param_local) in arguments.iter().zip(&callee_fn.parameters) {
                        if let Ok(v) = self.eval_view_expr(state, &arg.value, limits, depth + 1) {
                            sub_state.local_views.insert(param_local, vec![v]);
                        }
                        sub_state.local_int_values.insert(
                            param_local,
                            self.eval_index_term(state, &arg.value, depth + 1),
                        );
                    }
                    let body = match &callee_fn.body.kind {
                        K::Block {
                            statements,
                            result: Some(res),
                        } if statements.is_empty() => res.as_ref(),
                        _ => &callee_fn.body,
                    };
                    let sub_eff = self.eval_effect_expr(&sub_state, body, limits, depth + 1)?;
                    out.union_with(&sub_eff);
                }
            }
            K::Block {
                statements,
                result: Some(res),
            }
            | K::CallPreparation {
                statements,
                result: Some(res),
            } => {
                let mut block_state = state.clone();
                for stmt in statements {
                    self.exec_spec_view_stmt(&mut block_state, stmt, limits, depth + 1)?;
                }
                let inner = self.eval_effect_expr(&block_state, res, limits, depth + 1)?;
                out.union_with(&inner);
            }
            K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } => {
                let inner = self.eval_effect_expr(state, inner, limits, depth + 1)?;
                out.union_with(&inner);
            }
            _ => {}
        }
        Ok(out)
    }

    /// Forward flow-sensitive transfer of an executable NIR expression.
    pub fn eval_expr(
        &self,
        state: &mut TwoGraphState,
        expr: &Expr,
        limits: &mut Limits,
        depth: usize,
    ) -> Result<ExprValue, Error> {
        self.charge(limits, expr.source)?;
        if state.terminated {
            return Ok(ExprValue::default());
        }
        if depth >= MAX_EVAL_DEPTH {
            return Err(Error::new(
                ErrorKind::BudgetExceeded,
                expr.source,
                "memory verification expression nesting depth exceeded",
            ));
        }
        match &expr.kind {
            K::Literal(Literal::String(_)) => {
                let view = ViewRecord::new(
                    ViewIdentity::RootTop(MemoryRootKind::Constant),
                    Cardinality::Singleton,
                    ViewProvenance::new(expr.source, ".constant"),
                );
                Ok(ExprValue {
                    views: vec![view],
                    deps: vec![],
                    error_channel: None,
                    int_term: None,
                    source_local: None,
                    source_holder: None,
                })
            }
            K::Literal(
                Literal::Integer(_) | Literal::SignedInteger(_) | Literal::UnsignedInteger(_),
            ) => Ok(ExprValue {
                int_term: Some(self.eval_index_term(state, expr, depth + 1)),
                ..Default::default()
            }),
            K::Literal(_) | K::Unit | K::OptionalAbsent | K::TypeValue(_) | K::ComptimeValue(_) => {
                Ok(ExprValue::default())
            }
            K::Local(id) => {
                let holder = HolderKey::Local(*id);
                let int_term = state.local_int_values.get(id).cloned();
                // Values whose type is statically proven view-free (e.g., `bool`/`i64`
                // extracted from a mixed enum, or `AllocErr` extracted on the failure
                // branch of `expr!`) cannot carry memory view dependencies.
                if self.type_contains_no_views(&expr.ty) {
                    return Ok(ExprValue {
                        views: Vec::new(),
                        deps: Vec::new(),
                        error_channel: None,
                        int_term,
                        source_local: Some(*id),
                        source_holder: None,
                    });
                }
                // Copying/moving a view propagates its target edges without creating a
                // dependency on the intermediate variable slot.
                let views = state.local_views.get(id).cloned().unwrap_or_default();
                let deps = state.deps.deps_of(&holder);
                Ok(ExprValue {
                    views,
                    deps,
                    error_channel: None,
                    int_term,
                    source_local: Some(*id),
                    source_holder: Some(holder),
                })
            }
            K::StaticAddress(decl) => {
                let inst = ResourceInstanceId::StaticSlot(*decl);
                if !state.resources.nodes.contains_key(&inst) {
                    state.resources.insert_preexisting_alive(
                        inst.clone(),
                        MemoryRootKind::Global,
                        Cardinality::Singleton,
                        false,
                        expr.source,
                        format!("static#{decl}"),
                    );
                }
                let generation = state.resources.current_gen(&inst);
                let view = ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: inst,
                        generation,
                        path: ViewPath::Whole,
                    },
                    Cardinality::Singleton,
                    ViewProvenance::new(expr.source, format!("static#{decl}")),
                );
                let dep = DepEdge {
                    target: view.identity.clone(),
                    kind: DepKind::Alive,
                    provenance: view.provenance.clone(),
                };
                Ok(ExprValue {
                    views: vec![view],
                    deps: vec![dep],
                    ..Default::default()
                })
            }
            K::ConstAddress { declaration, value } => {
                let _ = self.eval_expr(state, value, limits, depth + 1)?;
                let inst = ResourceInstanceId::ConstSlot(*declaration);
                let generation = state.resources.current_gen(&inst);
                let view = ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: inst,
                        generation,
                        path: ViewPath::Whole,
                    },
                    Cardinality::Singleton,
                    ViewProvenance::new(expr.source, ".constant"),
                );
                Ok(ExprValue {
                    views: vec![view],
                    deps: vec![],
                    ..Default::default()
                })
            }
            K::AddressOf(inner) => {
                // Take address of a local/field place -> establish `DepEdge` (`Alive`
                // for ordinary storage, `LayoutStable` if inside an enum variant payload).
                // When `inner` is a pattern binding into an enum variant payload, taking
                // its address targets the enclosing enum's payload (`LayoutStable`), NOT
                // a transient arm-local binding slot!
                if let K::Local(id) = &inner.kind
                    && let Some(mut payload_edge) = state.variant_payload_origins.get(id).cloned()
                {
                    let view = ViewRecord::new(
                        payload_edge.target.clone(),
                        Cardinality::Singleton,
                        ViewProvenance::new(
                            expr.source,
                            payload_edge.provenance.description.clone(),
                        ),
                    );
                    payload_edge.provenance.source = expr.source;
                    return Ok(ExprValue {
                        views: vec![view],
                        deps: vec![payload_edge],
                        ..Default::default()
                    });
                }
                let view = self.eval_cell_place_view(state, inner, expr.source, depth + 1)?;
                let dep_kind = if self.expr_is_variant_payload_place(state, inner) {
                    DepKind::LayoutStable
                } else {
                    DepKind::Alive
                };
                let deps = vec![DepEdge {
                    target: view.identity.clone(),
                    kind: dep_kind,
                    provenance: view.provenance.clone(),
                }];
                Ok(ExprValue {
                    views: vec![view],
                    deps: dedup_edges(deps),
                    ..Default::default()
                })
            }
            K::PointerField { pointer, index, .. }
            | K::PointerAnonymousField { pointer, index, .. } => {
                let base = self.eval_expr(state, pointer, limits, depth + 1)?;
                if let Some(holder) = &base.source_holder {
                    state.deps.check_holder_valid(holder, expr.source)?;
                }
                self.check_deps_live(state, &base.deps, expr.source)?;
                let step = FieldStep::StructField(*index as u32);
                let views: Vec<ViewRecord> = base
                    .views
                    .into_iter()
                    .map(|v| {
                        ViewRecord::new(
                            append_view_field(&v.identity, step.clone()),
                            v.cardinality,
                            ViewProvenance::new(
                                expr.source,
                                format!("{}.field{index}", v.provenance.description),
                            ),
                        )
                    })
                    .collect();
                let deps = views
                    .iter()
                    .map(|v| DepEdge {
                        target: v.identity.clone(),
                        kind: DepKind::Alive,
                        provenance: v.provenance.clone(),
                    })
                    .collect();
                Ok(ExprValue {
                    views,
                    deps: dedup_edges(deps),
                    ..Default::default()
                })
            }
            K::EnumVariantFieldPtr {
                pointer,
                variant,
                field,
            } => {
                let base = self.eval_expr(state, pointer, limits, depth + 1)?;
                let _ = self.eval_expr(state, variant, limits, depth + 1)?;
                let _ = self.eval_expr(state, field, limits, depth + 1)?;
                if let Some(holder) = &base.source_holder {
                    state.deps.check_holder_valid(holder, expr.source)?;
                }
                self.check_deps_live(state, &base.deps, expr.source)?;
                let step = FieldStep::VariantPayload {
                    variant: 0,
                    field: 0,
                };
                let views: Vec<ViewRecord> = base
                    .views
                    .into_iter()
                    .map(|v| {
                        ViewRecord::new(
                            append_view_field(&v.identity, step.clone()),
                            v.cardinality,
                            ViewProvenance::new(
                                expr.source,
                                format!("{}.variant_payload", v.provenance.description),
                            ),
                        )
                    })
                    .collect();
                let deps = views
                    .iter()
                    .map(|v| DepEdge {
                        target: v.identity.clone(),
                        kind: DepKind::LayoutStable,
                        provenance: v.provenance.clone(),
                    })
                    .collect();
                Ok(ExprValue {
                    views,
                    deps: dedup_edges(deps),
                    ..Default::default()
                })
            }
            K::ReadPointer(pointer) => {
                let ptr_val = self.eval_expr(state, pointer, limits, depth + 1)?;
                if let Some(holder) = &ptr_val.source_holder {
                    state.deps.check_holder_valid(holder, expr.source)?;
                }
                self.check_deps_live(state, &ptr_val.deps, expr.source)?;
                for v in &ptr_val.views {
                    let mut read_roots = BTreeSet::new();
                    v.identity.root_instances(&mut read_roots);
                    for root in read_roots {
                        if let ResourceInstanceId::LocalSlot(local_id) = root {
                            state
                                .deps
                                .check_holder_valid(&HolderKey::Local(local_id), expr.source)?;
                        }
                    }
                    state.footprint.record_read(v.clone());
                }
                // Reading an independent non-pointer/non-view value detaches from source storage
                // ("数值已经交付，不需要让原来的存储继续存在"), while preserving its integer
                // snapshot term so field reads like `let len = self.raw_len.*` connect to specs.
                if !self.is_pointer_or_view_type(&expr.ty) {
                    let int_term = self.eval_index_term(state, expr, depth + 1);
                    if is_unsigned_int_type(&expr.ty) {
                        state
                            .facts
                            .add_relation(IntRelation::Le(IndexTerm::Const(0), int_term.clone()));
                    }
                    return Ok(ExprValue {
                        int_term: Some(int_term),
                        ..Default::default()
                    });
                }
                // Reading a pointer/view through a pointer (e.g., `self.pointer.*`
                // on `self.pointer: **i32`): compute the loaded pointer's target view!
                let mut loaded_views = Vec::new();
                let mut loaded_deps = Vec::new();
                for v in &ptr_val.views {
                    if let ViewIdentity::Grounded {
                        instance: ResourceInstanceId::ParamPointee { param, deref_depth },
                        ..
                    } = &v.identity
                    {
                        let deeper = ResourceInstanceId::ParamPointee {
                            param: *param,
                            deref_depth: deref_depth.saturating_add(1),
                        };
                        let generation = if state.resources.nodes.contains_key(&deeper) {
                            state.resources.current_gen(&deeper)
                        } else {
                            state.resources.insert_preexisting_alive(
                                deeper.clone(),
                                MemoryRootKind::External,
                                Cardinality::Summary,
                                false,
                                expr.source,
                                format!("{}.*", v.provenance.description),
                            )
                        };
                        let inner_view = ViewRecord::new(
                            ViewIdentity::Grounded {
                                instance: deeper,
                                generation,
                                path: ViewPath::Whole,
                            },
                            Cardinality::Summary,
                            ViewProvenance::new(
                                expr.source,
                                format!("{}.*", v.provenance.description),
                            ),
                        );
                        loaded_deps.push(DepEdge {
                            target: inner_view.identity.clone(),
                            kind: DepKind::Alive,
                            provenance: inner_view.provenance.clone(),
                        });
                        loaded_views.push(inner_view);
                    } else if let ViewIdentity::Grounded {
                        instance: ResourceInstanceId::LocalSlot(local_id),
                        ..
                    } = &v.identity
                    {
                        if let Some(inner_views) = state.local_views.get(local_id) {
                            loaded_views.extend(inner_views.iter().cloned());
                        }
                        loaded_deps.extend(state.deps.deps_of(&HolderKey::Local(*local_id)));
                    } else if let ViewIdentity::Grounded {
                        instance: ResourceInstanceId::StaticSlot(_),
                        ..
                    } = &v.identity
                    {
                        let ext = ViewRecord::new(
                            ViewIdentity::RootTop(MemoryRootKind::External),
                            Cardinality::Summary,
                            ViewProvenance::new(
                                expr.source,
                                format!("{}.*", v.provenance.description),
                            ),
                        );
                        loaded_deps.push(DepEdge {
                            target: ext.identity.clone(),
                            kind: DepKind::Alive,
                            provenance: ext.provenance.clone(),
                        });
                        loaded_views.push(ext);
                    }
                }
                Ok(ExprValue {
                    views: loaded_views,
                    deps: dedup_edges(loaded_deps),
                    ..Default::default()
                })
            }
            K::WritePointer { pointer, value } | K::BitWritePointer { pointer, value, .. } => {
                let ptr_val = self.eval_expr(state, pointer, limits, depth + 1)?;
                let rhs = self.eval_expr(state, value, limits, depth + 1)?;
                if let Some(holder) = &ptr_val.source_holder {
                    state.deps.check_holder_valid(holder, expr.source)?;
                }
                self.check_deps_live(state, &ptr_val.deps, expr.source)?;
                let writing_enum = self.is_enum_type(&value.ty);
                for v in &ptr_val.views {
                    state.footprint.record_write(v.clone());
                    let is_external_slot = !is_private_local_view(&v.identity);
                    if is_external_slot {
                        // Writing a local stack address into external storage escapes local!
                        self.check_no_local_escape(&rhs.deps, expr.source)?;
                    }
                    let mut roots = BTreeSet::new();
                    v.identity.root_instances(&mut roots);
                    for root in roots {
                        state.resources.bump_content_version(&root);
                        if writing_enum
                            || state.resources.nodes.get(&root).is_some_and(|n| n.is_enum)
                        {
                            state.deps.invalidate_layout_stable(
                                &root,
                                expr.source,
                                format!("write({})", v.provenance.description),
                            );
                        }
                        if let ResourceInstanceId::LocalSlot(local_id) = root {
                            if v.cardinality == Cardinality::Singleton && ptr_val.views.len() == 1 {
                                state
                                    .deps
                                    .set_strong(HolderKey::Local(local_id), rhs.deps.clone());
                                state.local_views.insert(local_id, rhs.views.clone());
                            } else {
                                state
                                    .deps
                                    .add_weak(HolderKey::Local(local_id), rhs.deps.clone());
                                state
                                    .local_views
                                    .entry(local_id)
                                    .or_default()
                                    .extend(rhs.views.iter().cloned());
                            }
                        }
                    }
                }
                Ok(ExprValue::default())
            }
            K::Let { binding, value } => {
                let rhs = self.eval_expr(state, value, limits, depth + 1)?;
                let is_enum = self.is_enum_type(&value.ty);
                let slot = ResourceInstanceId::LocalSlot(*binding);
                state.resources.insert_alive(
                    slot.clone(),
                    MemoryRootKind::Local,
                    Cardinality::Singleton,
                    is_enum,
                    expr.source,
                    format!("local#{}", binding.index),
                );
                state.local_types.insert(*binding, value.ty.clone());
                if let Some(scope) = state.scope_stack.last_mut() {
                    scope.push(*binding);
                }
                if let Some(int_term) = rhs.int_term {
                    state.local_int_values.insert(*binding, int_term);
                } else {
                    let ver = state.bump_local_version(*binding);
                    state.local_int_values.insert(
                        *binding,
                        IndexTerm::LocalSnap {
                            local: *binding,
                            version: ver,
                        },
                    );
                }
                // Move transfers `owns` without killing owned heap allocations!
                if let Some(src_local) = rhs.source_local
                    && !self.is_pure_scalar_type(&value.ty)
                {
                    let src_slot = self.slot_for_local(state, src_local);
                    state
                        .resources
                        .move_ownership(&src_slot, Some(&slot), expr.source);
                }
                if !rhs.views.is_empty() {
                    state.local_views.insert(*binding, rhs.views);
                }
                state.deps.set_strong(HolderKey::Local(*binding), rhs.deps);
                Ok(ExprValue::default())
            }
            K::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                let scrutinee = self.eval_expr(state, value, limits, depth + 1)?;
                let mut on_match = state.clone();
                self.bind_pattern(
                    &mut on_match,
                    pattern,
                    &scrutinee,
                    &value.ty,
                    expr.source,
                    false,
                )?;
                if let Some(g) = guard {
                    let _ = self.eval_expr(&mut on_match, g, limits, depth + 1)?;
                }
                if let Some(alt) = otherwise {
                    let mut on_else = state.clone();
                    let _ = self.eval_expr(&mut on_else, alt, limits, depth + 1)?;
                    *state = on_match.join(&on_else);
                } else {
                    *state = on_match;
                }
                Ok(ExprValue::default())
            }
            K::Assign { place, value }
            | K::BitAssign { place, value, .. }
            | K::BitUpdate { place, value, .. } => {
                let rhs = self.eval_expr(state, value, limits, depth + 1)?;
                let root_inst = self.slot_for_local(state, place.root);
                let is_whole_overwrite = place.fields.is_empty();
                let root_is_enum = state
                    .resources
                    .nodes
                    .get(&root_inst)
                    .is_some_and(|n| n.is_enum)
                    || (is_whole_overwrite && self.is_enum_type(&value.ty));
                let generation = state.resources.current_gen(&root_inst);
                let path = if place.fields.is_empty() {
                    ViewPath::Whole
                } else {
                    ViewPath::Fields(
                        place
                            .fields
                            .iter()
                            .map(|(_, idx)| FieldStep::StructField(*idx as u32))
                            .collect(),
                    )
                };
                state.footprint.record_write(ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: root_inst.clone(),
                        generation,
                        path,
                    },
                    Cardinality::Singleton,
                    ViewProvenance::new(expr.source, format!("local#{}'cell", place.root.index)),
                ));
                state.resources.bump_content_version(&root_inst);
                // Whole-enum overwrite invalidates all `LayoutStable` variant payload views!
                if is_whole_overwrite && root_is_enum {
                    state.deps.invalidate_layout_stable(
                        &root_inst,
                        expr.source,
                        format!("write(local#{}'cell)", place.root.index),
                    );
                }
                // Update SSA snapshot & strong update on Singleton local slot.
                if is_whole_overwrite {
                    let ver = state.bump_local_version(place.root);
                    if let Some(int_term) = rhs.int_term {
                        state.local_int_values.insert(place.root, int_term);
                    } else {
                        state.local_int_values.insert(
                            place.root,
                            IndexTerm::LocalSnap {
                                local: place.root,
                                version: ver,
                            },
                        );
                    }
                    state.local_views.insert(place.root, rhs.views);
                    state
                        .deps
                        .set_strong(HolderKey::Local(place.root), rhs.deps);
                } else {
                    state
                        .local_views
                        .entry(place.root)
                        .or_default()
                        .extend(rhs.views);
                    state.deps.add_weak(HolderKey::Local(place.root), rhs.deps);
                }
                Ok(ExprValue::default())
            }
            K::AssertReachability { value, targets } => {
                // Zero-cost local reachability annotation `let p: &r T = value`:
                // verify inferred deps of `value` are covered by declared `targets`!
                let inner = self.eval_expr(state, value, limits, depth + 1)?;
                let mut declared_views = Vec::with_capacity(targets.len());
                for t in targets {
                    declared_views.push(self.eval_view_expr(state, t, limits, depth + 1)?);
                }
                let declared_union =
                    ViewIdentity::union(declared_views.iter().map(|v| v.identity.clone()));
                for dep in &inner.deps {
                    if is_constant_view(&dep.target) {
                        continue;
                    }
                    if view_subset(&dep.target, &declared_union, &state.facts) != TriBool::True {
                        return Err(Error::new(
                            ErrorKind::LocalReachabilityViolation,
                            expr.source,
                            format!(
                                "value depends on memory view `{}` which is not covered by the declared `&...` reachability targets",
                                dep.provenance.description
                            ),
                        )
                        .with_note(
                            dep.provenance.source,
                            format!("dependency `{}` originated here", dep.provenance.description),
                        ));
                    }
                }
                Ok(inner)
            }
            K::Block { statements, result } => {
                state.scope_stack.push(Vec::new());
                for stmt in statements {
                    let _ = self.eval_expr(state, stmt, limits, depth + 1)?;
                    if state.terminated {
                        break;
                    }
                }
                let val = if !state.terminated {
                    if let Some(res) = result {
                        self.eval_expr(state, res, limits, depth + 1)?
                    } else {
                        ExprValue::default()
                    }
                } else {
                    ExprValue::default()
                };
                self.pop_scope(state, expr.source, &val.deps, limits, depth + 1)?;
                Ok(val)
            }
            K::CallPreparation { statements, result } => {
                for stmt in statements {
                    let _ = self.eval_expr(state, stmt, limits, depth + 1)?;
                    if state.terminated {
                        break;
                    }
                }
                if !state.terminated
                    && let Some(res) = result
                {
                    return self.eval_expr(state, res, limits, depth + 1);
                }
                Ok(ExprValue::default())
            }
            K::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let _ = self.eval_expr(state, condition, limits, depth + 1)?;
                let cond_val = self.eval_bool_condition(state, condition, limits, depth + 1)?;
                if cond_val == TriBool::True {
                    let mut ignored = Vec::new();
                    self.assume_predicate(state, condition, true, &mut ignored, limits, depth + 1)?;
                    return self.eval_expr(state, then_branch, limits, depth + 1);
                }
                if cond_val == TriBool::False {
                    let mut ignored = Vec::new();
                    self.assume_predicate(
                        state,
                        condition,
                        false,
                        &mut ignored,
                        limits,
                        depth + 1,
                    )?;
                    return if let Some(el) = else_branch {
                        self.eval_expr(state, el, limits, depth + 1)
                    } else {
                        Ok(ExprValue::default())
                    };
                }
                let mut then_state = state.clone();
                let mut ignored = Vec::new();
                self.assume_predicate(
                    &mut then_state,
                    condition,
                    true,
                    &mut ignored,
                    limits,
                    depth + 1,
                )?;
                let then_val = self.eval_expr(&mut then_state, then_branch, limits, depth + 1)?;

                let mut else_state = state.clone();
                self.assume_predicate(
                    &mut else_state,
                    condition,
                    false,
                    &mut ignored,
                    limits,
                    depth + 1,
                )?;
                let else_val = if let Some(el) = else_branch {
                    self.eval_expr(&mut else_state, el, limits, depth + 1)?
                } else {
                    ExprValue::default()
                };

                *state = then_state.join(&else_state);
                Ok(merge_expr_values(
                    then_val,
                    then_state.terminated,
                    else_val,
                    else_state.terminated,
                ))
            }
            K::Match { value, arms } => {
                let scrutinee = self.eval_expr(state, value, limits, depth + 1)?;
                let is_enum_match = self.is_enum_type(&value.ty);
                let mut merged_state: Option<TwoGraphState> = None;
                let mut merged_val: Option<(ExprValue, bool)> = None;
                for arm in arms {
                    let mut arm_state = state.clone();
                    arm_state.scope_stack.push(Vec::new());
                    self.bind_pattern(
                        &mut arm_state,
                        &arm.pattern,
                        &scrutinee,
                        &value.ty,
                        arm.body.source,
                        is_enum_match,
                    )?;
                    if let Some(guard) = &arm.guard {
                        let _ = self.eval_expr(&mut arm_state, guard, limits, depth + 1)?;
                    }
                    let arm_val = self.eval_expr(&mut arm_state, &arm.body, limits, depth + 1)?;
                    self.pop_scope(
                        &mut arm_state,
                        arm.body.source,
                        &arm_val.deps,
                        limits,
                        depth + 1,
                    )?;
                    let arm_term = arm_state.terminated;
                    merged_state = Some(match merged_state {
                        None => arm_state,
                        Some(prev) => prev.join(&arm_state),
                    });
                    merged_val = Some(match merged_val {
                        None => (arm_val, arm_term),
                        Some((prev_v, prev_t)) => {
                            let both_term = prev_t && arm_term;
                            (
                                merge_expr_values(prev_v, prev_t, arm_val, arm_term),
                                both_term,
                            )
                        }
                    });
                }
                if let Some(ms) = merged_state {
                    *state = ms;
                }
                Ok(merged_val.map_or_else(ExprValue::default, |(v, _)| v))
            }
            K::Loop { body, .. } => {
                // Bounded fixed-point with 1-step recency abstraction (Hard Boundary 3):
                // current-iteration allocations demote to `History` (`Summary`) on backedge.
                let pre_loop = state.clone();
                let mut current = state.clone();
                let mut converged = false;
                for _iter in 0..MAX_LOOP_ITERATIONS {
                    let mut iter_state = current.clone();
                    iter_state.terminated = false;
                    let _ = self.eval_expr(&mut iter_state, body, limits, depth + 1)?;
                    // Demote `AllocSite { site, Current }` -> `History` (`Summary`) across backedge.
                    demote_loop_allocations(&mut iter_state);
                    let joined = current.join(&iter_state);
                    if loop_state_converged(&current, &joined).is_ok() {
                        current = joined;
                        converged = true;
                        break;
                    }
                    current = joined;
                }
                if !converged {
                    // Sound widening pass: stabilize loop-modified generations/snapshots
                    // into Summary/widened identities, preserve all invalidations and
                    // kills, then verify one more iteration is a post-fixpoint.
                    widen_loop_state(&pre_loop, &mut current);
                    let mut verify_state = current.clone();
                    verify_state.terminated = false;
                    let _ = self.eval_expr(&mut verify_state, body, limits, depth + 1)?;
                    demote_loop_allocations(&mut verify_state);
                    let joined = current.join(&verify_state);
                    let mut widened_joined = joined.clone();
                    widen_loop_state(&pre_loop, &mut widened_joined);
                    if let Err(reason) = loop_state_converged(&current, &widened_joined) {
                        return Err(Error::new(
                            ErrorKind::BudgetExceeded,
                            expr.source,
                            format!(
                                "loop memory-effect fixed-point failed to converge within iteration budget ({reason})"
                            ),
                        ));
                    }
                    current = widened_joined;
                }
                current.terminated = false;
                *state = current;
                Ok(ExprValue::default())
            }
            K::Break(_) | K::Continue(_) => {
                state.terminated = true;
                Ok(ExprValue::default())
            }
            K::Return(opt_val) => {
                let val = if let Some(v) = opt_val {
                    self.eval_expr(state, v, limits, depth + 1)?
                } else {
                    ExprValue::default()
                };
                self.finish_return(state, &val, expr.source, limits, depth + 1)?;
                state.terminated = true;
                Ok(ExprValue::default())
            }
            K::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => self.eval_call(
                state,
                expr,
                callee,
                arguments,
                env_arguments,
                limits,
                depth + 1,
            ),
            K::DynCall(dyn_call) => {
                let recv = self.eval_expr(state, &dyn_call.receiver, limits, depth + 1)?;
                if let Some(holder) = &recv.source_holder {
                    state.deps.check_holder_valid(holder, dyn_call.receiver.source)?;
                }
                self.check_deps_live(state, &recv.deps, dyn_call.receiver.source)?;
                let mut arg_vals = vec![recv];
                let mut arg_tys = vec![dyn_call.receiver.ty.clone()];
                for arg in &dyn_call.arguments {
                    let val = self.eval_expr(state, &arg.value, limits, depth + 1)?;
                    if let Some(holder) = &val.source_holder {
                        state.deps.check_holder_valid(holder, arg.value.source)?;
                    }
                    self.check_deps_live(state, &val.deps, arg.value.source)?;
                    arg_vals.push(val);
                    arg_tys.push(arg.value.ty.clone());
                }
                let trait_method = self
                    .index
                    .trait_methods_by_id
                    .get(&(dyn_call.interface.declaration, dyn_call.member))
                    .copied();
                if let Some(method) = trait_method {
                    let mut call_state = state.clone();
                    for (idx, val) in arg_vals.iter().enumerate() {
                        if let Some(&param_local) = method.parameter_bindings.get(idx) {
                            call_state.param_by_local.remove(&param_local);
                            if !val.views.is_empty() {
                                call_state
                                    .local_views
                                    .insert(param_local, val.views.clone());
                            }
                        }
                    }
                    if let Some(outcomes) = &method.program.outcomes {
                        let fp = match outcomes {
                            OutcomeContract::Unconditional { effect, .. } => {
                                self.eval_effect_expr(&call_state, effect, limits, depth + 1)?
                            }
                            OutcomeContract::Conditional { cases, .. } => {
                                let mut combined = EffectFootprint::default();
                                for case in cases {
                                    let verdict = match &case.condition {
                                        Some(cond) => self.eval_bool_condition(
                                            &call_state,
                                            cond,
                                            limits,
                                            depth + 1,
                                        )?,
                                        None => TriBool::True,
                                    };
                                    if verdict != TriBool::False {
                                        let fp = self.eval_effect_expr(
                                            &call_state,
                                            &case.effect,
                                            limits,
                                            depth + 1,
                                        )?;
                                        combined.union_with(&fp);
                                        if verdict == TriBool::True {
                                            break;
                                        }
                                    }
                                }
                                combined
                            }
                        };
                        self.apply_footprint(state, &fp, &method.name, None, expr.source);
                    } else if !method.pure {
                        self.apply_conservative_boundary_effects(
                            state,
                            &arg_vals,
                            &arg_tys,
                            &method.name,
                            expr.source,
                        );
                    }
                    let mut return_views = Vec::new();
                    let mut return_deps = Vec::new();
                    if !method.program.result_reachability.is_empty() {
                        for target in &method.program.result_reachability {
                            let view = self.eval_view_expr(
                                &call_state,
                                &target.view,
                                limits,
                                depth + 1,
                            )?;
                            return_views.push(view.clone());
                            if !is_constant_view(&view.identity) {
                                return_deps.push(DepEdge {
                                    target: view.identity,
                                    kind: DepKind::Alive,
                                    provenance: view.provenance,
                                });
                            }
                        }
                    } else if !self.is_pure_scalar_type(&expr.ty) {
                        // Without explicit `&r` on the trait method, parameters cannot
                        // escape into the return value (enforced by E7304/E7308 at impl
                        // definition), but a by-value `dyn Trait` receiver's captured
                        // environment may still be carried in the result.
                        if let (Some(recv_val), Some(recv_ty)) = (arg_vals.first(), arg_tys.first())
                            && !matches!(recv_ty, Term::Pointer(_))
                        {
                            return_deps.extend(recv_val.deps.iter().cloned());
                        }
                    }
                    return Ok(ExprValue {
                        views: return_views,
                        deps: dedup_edges(return_deps),
                        ..Default::default()
                    });
                }
                self.apply_conservative_boundary_effects(
                    state,
                    &arg_vals,
                    &arg_tys,
                    "dyn call",
                    expr.source,
                );
                let mut return_deps = Vec::new();
                if !self.is_pure_scalar_type(&expr.ty) {
                    for (val, ty) in arg_vals.iter().zip(&arg_tys) {
                        if !matches!(ty, Term::Pointer(_)) {
                            return_deps.extend(val.deps.iter().cloned());
                        }
                    }
                }
                Ok(ExprValue {
                    deps: dedup_edges(return_deps),
                    ..Default::default()
                })
            }
            K::DynCast(cast) => {
                let inner = self.eval_expr(state, &cast.value, limits, depth + 1)?;
                for env in &cast.env_arguments {
                    let _ = self.eval_expr(state, env, limits, depth + 1)?;
                }
                // Type erasure NEVER drops external reachability requirements!
                Ok(inner)
            }
            K::Closure {
                parameters,
                captures,
                body,
            } => {
                let mut captured_deps = Vec::new();
                for cap in captures {
                    if let Some(init) = &cap.value {
                        let val = self.eval_expr(state, init, limits, depth + 1)?;
                        captured_deps.extend(val.deps);
                    } else {
                        captured_deps.extend(state.deps.deps_of(&HolderKey::Local(cap.binding)));
                    }
                }
                // Verify closure body in an isolated child state so dangling views,
                // local escapes, and unproven separations inside closures are caught,
                // without polluting the enclosing function's immediate footprint.
                let mut closure_state = state.clone();
                closure_state.footprint = EffectFootprint::default();
                closure_state.return_deps.clear();
                closure_state.terminated = false;
                let closure_param_tys: Vec<Term> = match expr.ty.callable_signature() {
                    Term::Function {
                        parameters: sig_params,
                        ..
                    } => sig_params.iter().map(|p| p.ty.clone()).collect(),
                    _ => Vec::new(),
                };
                let mut closure_scope = Vec::new();
                for (idx, &param_local) in parameters.iter().enumerate() {
                    let param_ty = closure_param_tys
                        .get(idx)
                        .cloned()
                        .unwrap_or(Term::Primitive(nir::Primitive::Void));
                    let slot = ResourceInstanceId::LocalSlot(param_local);
                    let generation = closure_state.resources.insert_alive(
                        slot.clone(),
                        MemoryRootKind::Local,
                        Cardinality::Singleton,
                        self.is_enum_type(&param_ty),
                        expr.source,
                        format!("closure_arg{idx}"),
                    );
                    closure_state
                        .local_types
                        .insert(param_local, param_ty.clone());
                    if matches!(param_ty, Term::Pointer(_)) {
                        let pointee = ResourceInstanceId::ParamPointee {
                            param: u32::MAX.saturating_sub(idx as u32),
                            deref_depth: 0,
                        };
                        let pgen = closure_state.resources.insert_preexisting_alive(
                            pointee.clone(),
                            MemoryRootKind::External,
                            Cardinality::Summary,
                            false,
                            expr.source,
                            format!("*closure_arg{idx}"),
                        );
                        let pv = ViewRecord::new(
                            ViewIdentity::Grounded {
                                instance: pointee,
                                generation: pgen,
                                path: ViewPath::Whole,
                            },
                            Cardinality::Summary,
                            ViewProvenance::new(expr.source, format!("closure_arg{idx}")),
                        );
                        closure_state.local_views.insert(param_local, vec![pv]);
                    } else {
                        let lv = ViewRecord::new(
                            ViewIdentity::Grounded {
                                instance: slot,
                                generation,
                                path: ViewPath::Whole,
                            },
                            Cardinality::Singleton,
                            ViewProvenance::new(expr.source, format!("closure_arg{idx}")),
                        );
                        closure_state.local_views.insert(param_local, vec![lv]);
                    }
                    closure_scope.push(param_local);
                }
                closure_state.scope_stack.push(closure_scope);
                let body_val = self.eval_expr(&mut closure_state, body, limits, depth + 1)?;
                if !closure_state.terminated {
                    self.pop_scope(
                        &mut closure_state,
                        body.source,
                        &body_val.deps,
                        limits,
                        depth + 1,
                    )?;
                }
                // Keep closure capture dependencies attached to the closure value so
                // escaping closures cannot smuggle dangling local references!
                Ok(ExprValue {
                    deps: dedup_edges(captured_deps),
                    ..Default::default()
                })
            }
            K::Intrinsic {
                binding, inputs, ..
            } => {
                let mut vals = Vec::with_capacity(inputs.len());
                for input in inputs {
                    vals.push(self.eval_expr(state, input, limits, depth + 1)?);
                }
                self.eval_intrinsic(state, expr, binding.as_ref(), &vals)
            }
            K::CheckPredicate(pred) | K::RequirePredicate(pred) => {
                let is_require = matches!(expr.kind, K::RequirePredicate(_));
                if nir::program::is_spec_only_predicate_in_package(
                    pred,
                    self.package,
                    &mut 10_000,
                )
                .unwrap_or(false)
                {
                    let verdict = self.eval_bool_condition(state, pred, limits, depth + 1)?;
                    match verdict {
                        TriBool::True => {}
                        TriBool::False | TriBool::Unknown => {
                            let label = self
                                .package
                                .safety_contracts
                                .predicate_labels
                                .get(&pred.source)
                                .map(|l| format!(" (:{l})"))
                                .unwrap_or_default();
                            let verb = if is_require { "asserts" } else { "assumes" };
                            let reason = if verdict == TriBool::False {
                                "falsified"
                            } else {
                                "not statically proven (and has no runtime checker)"
                            };
                            return Err(Error::new(
                                ErrorKind::SeparatedUnproven,
                                pred.source,
                                format!("specification predicate in `{verb}`{label} is {reason}"),
                            ));
                        }
                    }
                } else {
                    let _ = self.eval_expr(state, pred, limits, depth + 1)?;
                    let mut ignored = Vec::new();
                    self.assume_predicate(state, pred, true, &mut ignored, limits, depth + 1)?;
                }
                Ok(ExprValue::default())
            }
            K::EnsurePredicate(pred) => {
                if !nir::program::is_spec_only_predicate_in_package(
                    pred,
                    self.package,
                    &mut 10_000,
                )
                .unwrap_or(false)
                {
                    let _ = self.eval_expr(state, pred, limits, depth + 1)?;
                }
                Ok(ExprValue::default())
            }
            K::Record { fields, .. }
            | K::AnonymousRecord { fields }
            | K::Tuple(fields)
            | K::Array(fields)
            | K::Variant { fields, .. } => {
                let mut deps = Vec::new();
                let mut views = Vec::new();
                for f in fields {
                    let v = self.eval_expr(state, f, limits, depth + 1)?;
                    deps.extend(v.deps);
                    views.extend(v.views);
                }
                Ok(ExprValue {
                    views,
                    deps: dedup_edges(deps),
                    ..Default::default()
                })
            }
            K::Field { value, index, .. } | K::AnonymousField { value, index, .. } => {
                let base = self.eval_expr(state, value, limits, depth + 1)?;
                if !self.is_pointer_or_view_type(&expr.ty) {
                    return Ok(ExprValue::default());
                }
                let step = FieldStep::StructField(*index as u32);
                let views = base
                    .views
                    .into_iter()
                    .map(|v| {
                        ViewRecord::new(
                            append_view_field(&v.identity, step.clone()),
                            v.cardinality,
                            v.provenance,
                        )
                    })
                    .collect();
                Ok(ExprValue {
                    views,
                    deps: base.deps,
                    ..Default::default()
                })
            }
            K::ErrorConvert {
                value: inner,
                conversion,
            } => {
                let mut v = self.eval_expr(state, inner, limits, depth + 1)?;
                match conversion {
                    nir::error_results::Conversion::Success => {
                        v.error_channel = Some((Vec::new(), Vec::new()));
                    }
                    nir::error_results::Conversion::Failure => {
                        v.error_channel = Some((v.views.clone(), v.deps.clone()));
                    }
                    nir::error_results::Conversion::Embed
                    | nir::error_results::Conversion::Product => {}
                }
                Ok(v)
            }
            K::OptionalPresent(inner)
            | K::NewtypeConvert(inner)
            | K::UnsafeScope(inner)
            | K::Snapshot(inner) => self.eval_expr(state, inner, limits, depth + 1),
            K::Discard(inner) => {
                let _ = self.eval_expr(state, inner, limits, depth + 1)?;
                Ok(ExprValue::default())
            }
            K::TextQuery { subject, query } => {
                let sub = self.eval_expr(state, subject, limits, depth + 1)?;
                if let Some(holder) = &sub.source_holder {
                    state.deps.check_holder_valid(holder, expr.source)?;
                }
                self.check_deps_live(state, &sub.deps, expr.source)?;
                match query {
                    // `str.len()` reads the descriptor length only — does NOT read the
                    // external character buffer (`docs/resource-management/reachability.md:160`)!
                    nir::program::TextQueryKind::ByteLength
                    | nir::program::TextQueryKind::SymbolByteLength
                    | nir::program::TextQueryKind::SymbolByte => Ok(ExprValue::default()),
                    nir::program::TextQueryKind::Byte => {
                        for v in &sub.views {
                            state.footprint.record_read(v.clone());
                        }
                        Ok(ExprValue::default())
                    }
                    nir::program::TextQueryKind::Slice
                    | nir::program::TextQueryKind::Concat
                    | nir::program::TextQueryKind::FromChar => Ok(ExprValue {
                        views: sub.views,
                        deps: sub.deps,
                        ..Default::default()
                    }),
                }
            }
            K::IntegerBinary { left, right, .. }
            | K::FloatBinary { left, right, .. }
            | K::ScalarEqual(left, right)
            | K::ScalarLess(left, right)
            | K::ScalarLessEqual(left, right)
            | K::ScalarGreater(left, right)
            | K::ScalarGreaterEqual(left, right)
            | K::BitEqual(left, right)
            | K::BitConcat(left, right)
            | K::BitIndex(left, right)
            | K::And(left, right)
            | K::Or(left, right) => {
                let _ = self.eval_expr(state, left, limits, depth + 1)?;
                let _ = self.eval_expr(state, right, limits, depth + 1)?;
                let int_term = if matches!(expr.kind, K::IntegerBinary { .. }) {
                    Some(self.eval_index_term(state, expr, depth + 1))
                } else {
                    None
                };
                Ok(ExprValue {
                    int_term,
                    ..Default::default()
                })
            }
            K::IntegerNegate(inner)
            | K::FloatNegate(inner)
            | K::Not(inner)
            | K::PrimitiveConvert(inner)
            | K::TryIntegerConvert(inner)
            | K::BitConvert(inner)
            | K::BitSlice { value: inner, .. }
            | K::TakeBits(inner)
            | K::EnumName(inner)
            | K::EnumVariantIndex(inner) => {
                let _ = self.eval_expr(state, inner, limits, depth + 1)?;
                Ok(ExprValue::default())
            }
            K::BitWindow { value, start, end } => {
                let _ = self.eval_expr(state, value, limits, depth + 1)?;
                let _ = self.eval_expr(state, start, limits, depth + 1)?;
                let _ = self.eval_expr(state, end, limits, depth + 1)?;
                Ok(ExprValue::default())
            }
            K::EffectRequest { arguments, .. } => {
                let mut arg_vals = Vec::with_capacity(arguments.len());
                let mut arg_tys = Vec::with_capacity(arguments.len());
                for arg in arguments {
                    let val = self.eval_expr(state, arg, limits, depth + 1)?;
                    if let Some(holder) = &val.source_holder {
                        state.deps.check_holder_valid(holder, arg.source)?;
                    }
                    self.check_deps_live(state, &val.deps, arg.source)?;
                    arg_vals.push(val);
                    arg_tys.push(arg.ty.clone());
                }
                // Effect suspension may allow an enclosing handler to mutate or
                // reallocate any `*T` container passed across the boundary.
                self.apply_conservative_boundary_effects(
                    state,
                    &arg_vals,
                    &arg_tys,
                    "effect request",
                    expr.source,
                );
                let mut return_deps = Vec::new();
                if !self.is_pure_scalar_type(&expr.ty) {
                    for (val, ty) in arg_vals.iter().zip(&arg_tys) {
                        if !matches!(ty, Term::Pointer(_)) {
                            return_deps.extend(val.deps.iter().cloned());
                        }
                    }
                }
                Ok(ExprValue {
                    deps: dedup_edges(return_deps),
                    ..Default::default()
                })
            }
            K::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                let mut merged_state = state.clone();
                let res = self.eval_expr(&mut merged_state, computation, limits, depth + 1)?;
                let mut merged_val = res;
                let mut merged_term = merged_state.terminated;
                for h in handlers {
                    for arm in &h.arms {
                        let mut h_state = merged_state.clone();
                        h_state.terminated = false;
                        h_state.scope_stack.push(Vec::new());
                        if let Some(guard) = &arm.guard {
                            let _ = self.eval_expr(&mut h_state, guard, limits, depth + 1)?;
                        }
                        let arm_val = self.eval_expr(&mut h_state, &arm.body, limits, depth + 1)?;
                        self.pop_scope(
                            &mut h_state,
                            arm.body.source,
                            &arm_val.deps,
                            limits,
                            depth + 1,
                        )?;
                        let arm_term = h_state.terminated;
                        merged_state = merged_state.join(&h_state);
                        merged_val = merge_expr_values(merged_val, merged_term, arm_val, arm_term);
                        merged_term = merged_term && arm_term;
                    }
                }
                *state = merged_state;
                Ok(merged_val)
            }
            K::EffectRun { computation, .. }
            | K::EffectComputation {
                body: computation, ..
            } => self.eval_expr(state, computation, limits, depth + 1),
            K::EffectResume(inner) => self.eval_expr(state, inner, limits, depth + 1),
            K::FieldPtr { pointer, field } => {
                let base = self.eval_expr(state, pointer, limits, depth + 1)?;
                let _ = self.eval_expr(state, field, limits, depth + 1)?;
                if let Some(holder) = &base.source_holder {
                    state.deps.check_holder_valid(holder, expr.source)?;
                }
                self.check_deps_live(state, &base.deps, expr.source)?;
                Ok(ExprValue {
                    views: base.views,
                    deps: base.deps,
                    ..Default::default()
                })
            }
            K::FieldValue { value, field } => {
                let base = self.eval_expr(state, value, limits, depth + 1)?;
                let _ = self.eval_expr(state, field, limits, depth + 1)?;
                if let Some(holder) = &base.source_holder {
                    state.deps.check_holder_valid(holder, expr.source)?;
                }
                self.check_deps_live(state, &base.deps, expr.source)?;
                Ok(ExprValue {
                    views: base.views,
                    deps: base.deps,
                    ..Default::default()
                })
            }
            K::NamedField { value, .. } | K::TupleElem(value) | K::ConstructStruct { fields: value } => {
                let inner = self.eval_expr(state, value, limits, depth + 1)?;
                if let Some(holder) = &inner.source_holder {
                    state.deps.check_holder_valid(holder, expr.source)?;
                }
                self.check_deps_live(state, &inner.deps, expr.source)?;
                Ok(ExprValue {
                    views: inner.views,
                    deps: inner.deps,
                    ..Default::default()
                })
            }
            K::ConstructEnum { variant, fields } => {
                let _ = self.eval_expr(state, variant, limits, depth + 1)?;
                let inner = self.eval_expr(state, fields, limits, depth + 1)?;
                Ok(ExprValue {
                    views: inner.views,
                    deps: inner.deps,
                    ..Default::default()
                })
            }
            K::TupleAppend { tuple, element } => {
                let t = self.eval_expr(state, tuple, limits, depth + 1)?;
                let e = self.eval_expr(state, element, limits, depth + 1)?;
                let mut views = t.views;
                views.extend(e.views);
                let mut deps = t.deps;
                deps.extend(e.deps);
                Ok(ExprValue {
                    views,
                    deps: dedup_edges(deps),
                    ..Default::default()
                })
            }
            K::WithTypeInputs { body, .. } => self.eval_expr(state, body, limits, depth + 1),
            K::PublishLocalDef { captures, .. } => {
                for (_, cap_expr) in captures {
                    let _ = self.eval_expr(state, cap_expr, limits, depth + 1)?;
                }
                Ok(ExprValue::default())
            }
            // Pure compile-time, type-level, reflection, and specification-only nodes
            // carry zero runtime memory side effects.
            K::OptionalType(_)
            | K::TraitObjectType { .. }
            | K::StagedValue(_)
            | K::BuildMetadata { .. }
            | K::TypeList(_)
            | K::TypeListIndex { .. }
            | K::ListLength(_)
            | K::TupleLen(_)
            | K::CompileError(_)
            | K::EmitDiagnostic(_)
            | K::BoundedStackBytes(_)
            | K::NewtypeRepresentation(_)
            | K::DefinitionAttributes(_)
            | K::StructFieldTypes(_)
            | K::StructFieldNames(_)
            | K::RecordFieldTypes(_)
            | K::RecordFieldNames(_)
            | K::ReflectCallable(_)
            | K::TypeId(_)
            | K::TypeName(_)
            | K::ImplicitQuery { .. }
            | K::TypeHasField { .. }
            | K::TypeFieldType { .. }
            | K::StructFieldType { .. }
            | K::VariantFieldType { .. }
            | K::ComptimeFieldEntry { .. }
            | K::StructFieldSpans(_)
            | K::StructFieldAttributes(_)
            | K::RecordFieldSpans(_)
            | K::DeclarationSpan(_)
            | K::EnumVariantSpans(_)
            | K::EnumVariantAttributes(_)
            | K::EnumVariantFieldSpans(_)
            | K::ComptimeEnumVariantIndex(_)
            | K::ComptimeEnumVariantFieldValues(_)
            | K::BuildStruct(_)
            | K::BuildNewtype(_)
            | K::BuildEnum(_)
            | K::EnumStructure { .. }
            | K::ComptimeFunctionInstance { .. }
            | K::PlannedFunctionInstance { .. }
            | K::ObjectEdit { .. }
            | K::ObjectQuery { .. }
            | K::ListConcat(..)
            | K::AssociatedValue { .. }
            | K::BitVecType(_)
            | K::TypeEqual(..)
            | K::TypeKind { .. }
            | K::TypeQualified { .. }
            | K::TypeNotSized { .. }
            | K::TypeLayout { .. }
            | K::TemplateEqual(..)
            | K::NominalType { .. }
            | K::CheckTypeAlias { .. }
            | K::PointerType(_)
            | K::ClosureType { .. }
            | K::FunctionType { .. }
            | K::FunctionResultType { .. }
            | K::NormalFormType { .. }
            | K::ApplyNormalForm { .. }
            | K::Function(_)
            | K::TraitMethod { .. }
            | K::FunctionInstance { .. }
            | K::Object { .. }
            | K::SymbolName(_)
            | K::IntegerRepresentation(_)
            | K::ComptimeIntegerConvert(_)
            | K::ComptimeFloatConvert(_)
            | K::MemoryCellView(_)
            | K::MemoryRefCellView { .. }
            | K::MemoryViewRoot(_)
            | K::MemoryViewUnion(_)
            | K::MemoryViewEmpty
            | K::MemoryStrView(_)
            | K::MemoryAddrPtr(_)
            | K::MemoryEffectAtomic { .. }
            | K::MemoryEffectJoin(..)
            | K::MemorySeparated(..) => Ok(ExprValue::default()),
        }
    }

    fn eval_intrinsic(
        &self,
        state: &mut TwoGraphState,
        expr: &Expr,
        binding: Option<&nir::intrinsics::Checked>,
        vals: &[ExprValue],
    ) -> Result<ExprValue, Error> {
        let Some(op) = binding.map(|b| b.operation()) else {
            return Ok(ExprValue::default());
        };
        if op.is_pure() {
            return Ok(ExprValue::default());
        }
        match op {
            IntrinsicOp::LinuxAlloc => {
                let site = ResourceInstanceId::AllocSite {
                    site: expr.source,
                    recency: Recency::Current,
                };
                let generation = state.resources.insert_alive(
                    site.clone(),
                    MemoryRootKind::Heap,
                    Cardinality::Singleton,
                    false,
                    expr.source,
                    "heap_alloc",
                );
                let view = ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: site,
                        generation,
                        path: ViewPath::Whole,
                    },
                    Cardinality::Singleton,
                    ViewProvenance::new(expr.source, "heap_alloc"),
                );
                Ok(ExprValue {
                    views: vec![view],
                    deps: vec![],
                    ..Default::default()
                })
            }
            IntrinsicOp::LinuxDealloc => {
                if let Some(arg) = vals.first() {
                    let prov = KillProvenance::new(expr.source, "deallocate", None);
                    for v in &arg.views {
                        self.apply_kill(state, v, &prov);
                    }
                }
                Ok(ExprValue::default())
            }
            IntrinsicOp::MemBorrowStr => {
                // `borrow_str(owner: *T, addr, len) -> str` connects result str to `owner`.
                if let Some(owner) = vals.first() {
                    return Ok(ExprValue {
                        views: owner.views.clone(),
                        deps: owner.deps.clone(),
                        ..Default::default()
                    });
                }
                Ok(ExprValue::default())
            }
            IntrinsicOp::MemPtrRead
            | IntrinsicOp::MemRawRead
            | IntrinsicOp::MemVolatileRead
            | IntrinsicOp::MemReadUnaligned
            | IntrinsicOp::MemCompareBytes => {
                if let Some(ptr) = vals.first() {
                    if let Some(holder) = &ptr.source_holder {
                        state.deps.check_holder_valid(holder, expr.source)?;
                    }
                    self.check_deps_live(state, &ptr.deps, expr.source)?;
                    for v in &ptr.views {
                        state.footprint.record_read(v.clone());
                    }
                }
                Ok(ExprValue::default())
            }
            IntrinsicOp::MemPtrWrite
            | IntrinsicOp::MemRawWrite
            | IntrinsicOp::MemVolatileWrite
            | IntrinsicOp::MemWriteUnaligned
            | IntrinsicOp::MemCopy
            | IntrinsicOp::MemCopyNonOverlapping
            | IntrinsicOp::MemSetBytes => {
                if let Some(dst) = vals.first() {
                    if let Some(holder) = &dst.source_holder {
                        state.deps.check_holder_valid(holder, expr.source)?;
                    }
                    self.check_deps_live(state, &dst.deps, expr.source)?;
                    for v in &dst.views {
                        state.footprint.record_write(v.clone());
                    }
                }
                Ok(ExprValue::default())
            }
            IntrinsicOp::MemPtrAddr => {
                // Pointer-to-integer conversion yields an independent scalar `usize`.
                Ok(ExprValue::default())
            }
            IntrinsicOp::MemRawPtr
            | IntrinsicOp::MemUninit
            | IntrinsicOp::MemZeroed
            | IntrinsicOp::MemManuallyDropWrap
            | IntrinsicOp::MemManuallyDropUnwrap => {
                if let Some(inner) = vals.first() {
                    Ok(ExprValue {
                        views: inner.views.clone(),
                        deps: inner.deps.clone(),
                        ..Default::default()
                    })
                } else {
                    Ok(ExprValue::default())
                }
            }
            _ => {
                // Platform I/O, atomics, panic/abort, continuation primitives -> `system()`.
                state.footprint.record_system(expr.source);
                Ok(ExprValue::default())
            }
        }
    }

    /// Evaluate a function or method call using ONLY the callee's boundary-appropriate
    /// contract (never peeking into `Public`/`CaseDef`/`TraitMethod` bodies!).
    fn eval_call(
        &self,
        state: &mut TwoGraphState,
        call_expr: &Expr,
        callee: &Expr,
        arguments: &[nir::program::CallArgument],
        env_arguments: &[Expr],
        limits: &mut Limits,
        depth: usize,
    ) -> Result<ExprValue, Error> {
        let mut arg_vals = Vec::with_capacity(arguments.len());
        for arg in arguments {
            arg_vals.push(self.eval_expr(state, &arg.value, limits, depth + 1)?);
        }
        let mut env_vals = Vec::with_capacity(env_arguments.len());
        for env in env_arguments {
            env_vals.push(self.eval_expr(state, env, limits, depth + 1)?);
        }

        // Check if any pointer/view argument is already invalidated before passing to callee.
        for (arg, val) in arguments.iter().zip(&arg_vals) {
            if let Some(holder) = &val.source_holder {
                state.deps.check_holder_valid(holder, arg.value.source)?;
            }
            self.check_deps_live(state, &val.deps, arg.value.source)?;
        }

        let Some(contract) = self.oracle.resolve_call_contract(callee, limits)? else {
            // Indirect call through a closure/function value: first verify the
            // callable value itself (including its captured reachability) is live.
            let callee_val = self.eval_expr(state, callee, limits, depth + 1)?;
            if let Some(holder) = &callee_val.source_holder {
                state.deps.check_holder_valid(holder, callee.source)?;
            }
            self.check_deps_live(state, &callee_val.deps, callee.source)?;
            // A `pure fn` value guarantees zero external write/kill/system effects
            // (P4); non-pure indirect calls apply the conservative boundary upper
            // bound (`system()`, arg reads, `*T` writes + container owned-heap kills).
            if !callee.ty.is_pure_callable() {
                let arg_tys: Vec<Term> = arguments.iter().map(|a| a.value.ty.clone()).collect();
                self.apply_conservative_boundary_effects(
                    state,
                    &arg_vals,
                    &arg_tys,
                    "indirect call",
                    call_expr.source,
                );
            }
            let mut return_deps = Vec::new();
            if !self.is_pure_scalar_type(&call_expr.ty) {
                // Without `&param` on the callable type, arguments cannot escape
                // into the return value (checked at the closure/fn boundary), but
                // the closure's own captured reachability (`callee_val.deps`) can.
                return_deps.extend(callee_val.deps.iter().cloned());
            }
            return Ok(ExprValue {
                deps: dedup_edges(return_deps),
                ..Default::default()
            });
        };

        // Build caller-side snapshot state mapping callee parameter bindings to call arguments.
        let mut call_state = state.clone();
        for (idx, (arg, val)) in arguments.iter().zip(&arg_vals).enumerate() {
            if let Some(&param_local) = contract.parameter_locals.get(idx) {
                call_state.param_by_local.remove(&param_local);
                let mapped_views = if !val.views.is_empty() {
                    val.views.clone()
                } else if !val.deps.is_empty() {
                    val.deps
                        .iter()
                        .map(|d| {
                            ViewRecord::new(
                                d.target.clone(),
                                Cardinality::Summary,
                                d.provenance.clone(),
                            )
                        })
                        .collect()
                } else {
                    // Never leave an empty vec here, or `eval_pointer_target_view` would fall
                    // through and treat the callee's parameter LocalId as a caller stack slot!
                    vec![ViewRecord::empty(arg.value.source)]
                };
                call_state.local_views.insert(param_local, mapped_views);
                call_state
                    .deps
                    .set_strong(HolderKey::Local(param_local), val.deps.clone());
                if let Some(int_term) = &val.int_term {
                    call_state
                        .local_int_values
                        .insert(param_local, int_term.clone());
                } else {
                    call_state.local_int_values.insert(
                        param_local,
                        self.eval_index_term(state, &arg.value, depth + 1),
                    );
                }
                if let K::Literal(Literal::Bool(b)) = &arg.value.kind {
                    call_state.bool_facts.insert(param_local, *b);
                } else if let K::Local(src_id) = &arg.value.kind
                    && let Some(&b) = state.bool_facts.get(src_id)
                {
                    call_state.bool_facts.insert(param_local, b);
                }
            }
        }
        call_state.env_param_locals = contract.env_parameter_locals.clone();
        for (env_expr, env_val) in env_arguments.iter().zip(&env_vals) {
            // Map runtime-dependent `quote` environment arguments (e.g. `.allocator`) onto
            // callee `env_parameters` in `call_state` so `modify(self, alloc)` resolves cleanly.
            let idx = env_arguments
                .iter()
                .position(|e| std::ptr::eq(e, env_expr))
                .unwrap_or(0);
            if let Some(&env_local) = contract.env_parameter_locals.get(idx) {
                call_state.param_by_local.remove(&env_local);
                let mapped_views = if !env_val.views.is_empty() {
                    env_val.views.clone()
                } else {
                    vec![ViewRecord::empty(env_expr.source)]
                };
                call_state.local_views.insert(env_local, mapped_views);
                call_state
                    .deps
                    .set_strong(HolderKey::Local(env_local), env_val.deps.clone());
            }
        }

        // Bind call-site `K::TraitMethod` `Self -> subject` while evaluating callee
        // preconditions, outcomes, and return reachability, then restore previous binding.
        let prev_call_self_subst = self
            .call_self_subst
            .replace(contract.trait_self_binding.clone());
        let call_result = (|| -> Result<ExprValue, Error> {
            // 1. Check callee `requires` `separated(a, b)` obligations at call site!
            for pre in &contract.preconditions {
                if nir::program::is_spec_only_predicate_in_package(
                    pre,
                    self.package,
                    &mut 10_000,
                )
                .unwrap_or(false)
                {
                    let verdict = self.eval_bool_condition(&call_state, pre, limits, depth + 1)?;
                    if verdict != TriBool::True {
                        let label = self
                            .package
                            .safety_contracts
                            .predicate_labels
                            .get(&pre.source)
                            .map(|l| format!(" (:{l})"))
                            .unwrap_or_default();
                        return Err(Error::new(
                        ErrorKind::SeparatedUnproven,
                        call_expr.source,
                        format!(
                            "call to `{}` does not prove required separation precondition{label}",
                            contract.name
                        ),
                    )
                    .with_note(pre.source, "required by callee precondition here"));
                    }
                }
            }

            // 2. Evaluate callee effects (explicit outcomes / pure / inferred private / conservative default).
            let all_arg_vals: Vec<ExprValue> = arg_vals.iter().chain(&env_vals).cloned().collect();
            let (call_footprint, kill_label) = self.evaluate_call_footprint(
                &call_state,
                &contract,
                &all_arg_vals,
                call_expr.source,
                limits,
                depth + 1,
            )?;

            // 3. Apply instantiated effects onto caller's two graphs ($G_R$, $G_D$, $\mathcal{F}$).
            // Verify that any local view/pointer holder read through a pointer argument
            // (e.g. `old_slice.len()` passing `old_slice.ref` as `*self`) has not been invalidated.
            for r in &call_footprint.reads {
                let mut read_roots = BTreeSet::new();
                r.identity.root_instances(&mut read_roots);
                for root in read_roots {
                    if let ResourceInstanceId::LocalSlot(local_id) = root {
                        state
                            .deps
                            .check_holder_valid(&HolderKey::Local(local_id), call_expr.source)?;
                    }
                }
                state.footprint.record_read(r.clone());
            }
            if contract.pure {
                for (arg, val) in arguments.iter().zip(&arg_vals) {
                    for v in &val.views {
                        let mut roots = BTreeSet::new();
                        v.identity.root_instances(&mut roots);
                        for root in roots {
                            if let ResourceInstanceId::LocalSlot(local_id) = root {
                                state.deps.check_holder_valid(
                                    &HolderKey::Local(local_id),
                                    arg.value.source,
                                )?;
                            }
                        }
                    }
                }
            }
            for w in &call_footprint.writes {
                state.footprint.record_write(w.clone());
                let mut roots = BTreeSet::new();
                w.identity.root_instances(&mut roots);
                for root in roots {
                    state.resources.bump_content_version(&root);
                    if state.resources.nodes.get(&root).is_some_and(|n| n.is_enum)
                        && matches!(
                            &w.identity,
                            ViewIdentity::Grounded {
                                path: ViewPath::Whole,
                                ..
                            }
                        )
                    {
                        state.deps.invalidate_layout_stable(
                            &root,
                            call_expr.source,
                            format!("call to `{}`", contract.name),
                        );
                    }
                }
            }
            for k in &call_footprint.kills {
                let prov = KillProvenance::new(
                    call_expr.source,
                    format!("call to `{}`", contract.name),
                    kill_label.clone(),
                );
                self.apply_kill(state, k, &prov);
            }
            for m in &call_footprint.moves {
                state.footprint.record_move(m.clone());
            }
            for (h, t) in &call_footprint.connects {
                state.footprint.record_connect(h.clone(), t.clone());
                // Apply explicit/inferred `connect(h, t)` onto the dependency graph $G_D$.
                let edge = DepEdge {
                    target: t.identity.clone(),
                    kind: DepKind::Alive,
                    provenance: t.provenance.clone(),
                };
                let mut holder_roots = BTreeSet::new();
                h.identity.root_instances(&mut holder_roots);
                for inst in holder_roots {
                    let key = match inst {
                        ResourceInstanceId::LocalSlot(slot_id) => HolderKey::Local(slot_id),
                        _ => HolderKey::External,
                    };
                    state.deps.add_weak(key, vec![edge.clone()]);
                }
            }
            if call_footprint.has_system {
                state.footprint.record_system(call_expr.source);
            }
            // For unannotated non-`pure` interface boundaries (`pub fn`/`case def`/`trait`),
            // also conservatively invalidate owned sub-resources of `*T` container arguments
            // (`docs/resource-management/memory-effects.md:76`).
            if contract.outcomes.is_none()
                && !contract.pure
                && contract.boundary != ContractBoundary::Private
            {
                let arg_tys: Vec<Term> = arguments.iter().map(|a| a.value.ty.clone()).collect();
                let kill_prov = KillProvenance::new(
                    call_expr.source,
                    format!("call to unannotated `{}`", contract.name),
                    None,
                );
                for (idx, val) in arg_vals.iter().enumerate() {
                    let pointee_ty = contract
                        .parameter_types
                        .get(idx)
                        .or_else(|| arg_tys.get(idx))
                        .and_then(|t| match t {
                            Term::Pointer(inner) => Some(inner.as_ref()),
                            _ => None,
                        });
                    if let Some(inner_ty) = pointee_ty
                        && self.is_owning_container_type(inner_ty)
                    {
                        for v in &val.views {
                            let mut roots = BTreeSet::new();
                            v.identity.root_instances(&mut roots);
                            for root in roots {
                                state.deps.invalidate_owned_subresources(&root, &kill_prov);
                                state.resources.bump_content_version(&root);
                            }
                        }
                    }
                }
            }

            // 4. Propagate return reachability dependencies strictly from contract!
            //    For `Public`/`CaseDef`/`TraitMethod`, ONLY declared `result_reachability`
            //    is used (never inferred body deps). For `Private`, use inferred `return_deps`.
            let mut return_views = Vec::new();
            let mut return_deps = Vec::new();
            if !contract.result_reachability.is_empty() {
                for target in &contract.result_reachability {
                    let view = self.eval_view_expr(&call_state, &target.view, limits, depth + 1)?;
                    // Refresh generation on grounded instances (e.g., `vec.at(0)` after realloc gets g1!).
                    let refreshed = refresh_view_gen(view, &state.resources);
                    if refreshed.identity != ViewIdentity::Empty {
                        return_deps.push(DepEdge {
                            target: refreshed.identity.clone(),
                            kind: DepKind::Alive,
                            provenance: ViewProvenance::new(
                                call_expr.source,
                                format!(
                                    "result of `{}` ({})",
                                    contract.name, refreshed.provenance.description
                                ),
                            ),
                        });
                        return_views.push(refreshed);
                    }
                }
            } else if contract.boundary == ContractBoundary::Private {
                for dep in &contract.inferred_return_deps {
                    let mapped = map_dep_to_caller(dep, &all_arg_vals, call_expr.source);
                    for edge in mapped {
                        return_views.push(ViewRecord::new(
                            edge.target.clone(),
                            Cardinality::Summary,
                            edge.provenance.clone(),
                        ));
                        return_deps.push(edge);
                    }
                }
            } else {
                // Parametricity for polymorphic containers/constructors (e.g. `Box.new(local.ref)`,
                // `once(local.ref)`, `once_with(|| local.ref)`): when a generic parameter `T` or
                // closure `%c fn(...)` is instantiated with a pointer/view or capturing closure,
                // and the return type can hold it, preserve the element's reachability deps so
                // local addresses cannot escape through polymorphic wrappers.
                for (idx, (arg, arg_val)) in arguments.iter().zip(&arg_vals).enumerate() {
                    if arg_val.deps.is_empty() {
                        continue;
                    }
                    let param_is_polymorphic = contract
                        .parameter_types
                        .get(idx)
                        .is_some_and(|pty| term_is_polymorphic_value_param(pty, 0));
                    if param_is_polymorphic
                        && (self.type_can_store_value_type(&call_expr.ty, &arg.value.ty, 0)
                            || matches!(arg.value.ty, Term::Closure { .. }))
                    {
                        return_deps.extend(arg_val.deps.clone());
                    }
                }
            }
            // When calling a mutating method `recv.method(arg, ...)` (e.g. `Vec<*i32>.push(local.ref)`),
            // if the pointed-to container storage `*recv` can hold values of `arg`'s type (either
            // via its type arguments or struct/enum fields), propagate `arg`'s reachability deps onto
            // the pointed-to container slot (NEVER onto the pointer variable `recv` itself!).
            if arguments.len() >= 2
                && let Term::Pointer(recv_pointee_ty) = &arguments[0].value.ty
                && !contract.pure
            {
                for (arg, arg_val) in arguments.iter().zip(&arg_vals).skip(1) {
                    if arg_val.deps.is_empty() {
                        continue;
                    }
                    if !self.type_can_store_value_type(recv_pointee_ty, &arg.value.ty, 0) {
                        continue;
                    }
                    for recv_view in &arg_vals[0].views {
                        let mut roots = BTreeSet::new();
                        recv_view.identity.root_instances(&mut roots);
                        for inst in roots {
                            let key = match inst {
                                ResourceInstanceId::LocalSlot(slot_id) => HolderKey::Local(slot_id),
                                _ => HolderKey::External,
                            };
                            state.deps.add_weak(key, arg_val.deps.clone());
                        }
                    }
                }
            }

            Ok(ExprValue {
                views: return_views,
                deps: dedup_edges(return_deps),
                ..Default::default()
            })
        })();
        self.call_self_subst.replace(prev_call_self_subst);
        call_result
    }

    fn evaluate_call_footprint(
        &self,
        call_state: &TwoGraphState,
        contract: &EffectiveCallContract,
        arg_vals: &[ExprValue],
        call_source: SourceRange,
        limits: &mut Limits,
        depth: usize,
    ) -> Result<(EffectFootprint, Option<String>), Error> {
        // Explicit `outcomes` ALWAYS disables conservative default!
        if let Some(outcomes) = &contract.outcomes {
            return match outcomes {
                OutcomeContract::Unconditional { effect, .. } => {
                    let fp = self.eval_effect_expr(call_state, effect, limits, depth + 1)?;
                    Ok((fp, None))
                }
                OutcomeContract::Conditional { cases, .. } => {
                    let mut combined = EffectFootprint::default();
                    let mut kill_label: Option<String> = None;
                    for case in cases {
                        let verdict = match &case.condition {
                            Some(cond) => {
                                self.eval_bool_condition(call_state, cond, limits, depth + 1)?
                            }
                            None => TriBool::True,
                        };
                        match verdict {
                            TriBool::True => {
                                let fp = self.eval_effect_expr(
                                    call_state,
                                    &case.effect,
                                    limits,
                                    depth + 1,
                                )?;
                                if !fp.kills.is_empty() && kill_label.is_none() {
                                    kill_label = case.label.clone();
                                }
                                combined.union_with(&fp);
                                break;
                            }
                            TriBool::False => continue,
                            TriBool::Unknown => {
                                let fp = self.eval_effect_expr(
                                    call_state,
                                    &case.effect,
                                    limits,
                                    depth + 1,
                                )?;
                                if !fp.kills.is_empty() && kill_label.is_none() {
                                    kill_label = case.label.clone();
                                }
                                combined.union_with(&fp);
                            }
                        }
                    }
                    Ok((combined, kill_label))
                }
            };
        }
        // `pure fn` locks to P4 (zero external write/kill/system).
        if contract.pure {
            return Ok((EffectFootprint::default(), None));
        }
        // Private callee uses body-derived exact summary mapped to caller arguments.
        if contract.boundary == ContractBoundary::Private {
            let fp = map_footprint_to_caller(&contract.inferred_footprint, arg_vals, call_source);
            return Ok((fp, None));
        }
        // Unannotated non-`pure` interface boundary (`pub fn`/`case def`/`trait`):
        // fixed conservative signature upper bound (`docs/resource-management/memory-effects.md:76`)!
        let mut conservative = EffectFootprint::default();
        conservative.record_system(call_source);
        for (idx, val) in arg_vals.iter().enumerate() {
            let param_ty = contract.parameter_types.get(idx);
            let pointee_ty = param_ty.and_then(|t| match t {
                Term::Pointer(inner) => Some(inner.as_ref()),
                _ => None,
            });
            let is_ptr = pointee_ty.is_some();
            let is_owning_value = !is_ptr
                && param_ty.is_some_and(|t| self.is_owning_container_type(t));
            for v in &val.views {
                conservative.record_read(v.clone());
                if is_ptr {
                    conservative.record_write(v.clone());
                    if let Some(inner_ty) = pointee_ty
                        && self.is_owning_container_type(inner_ty)
                    {
                        self.record_conservative_container_kills(
                            call_state,
                            v,
                            call_source,
                            &mut conservative,
                        );
                    }
                } else if is_owning_value {
                    conservative.record_move(v.clone());
                }
            }
        }
        Ok((conservative, None))
    }

    fn is_owning_container_type(&self, ty: &Term) -> bool {
        match ty {
            Term::Nominal { declaration, .. } => {
                self.index.drop_impls_by_nominal.contains_key(declaration)
            }
            Term::NormalForm { .. } => true,
            _ => false,
        }
    }

    fn record_conservative_container_kills(
        &self,
        state: &TwoGraphState,
        view: &ViewRecord,
        call_source: SourceRange,
        footprint: &mut EffectFootprint,
    ) {
        let mut roots = BTreeSet::new();
        view.identity.root_instances(&mut roots);
        for root in roots {
            if let Some(node) = state.resources.nodes.get(&root) {
                for owned in &node.owns {
                    let generation = state.resources.current_gen(owned);
                    footprint.record_kill(ViewRecord::new(
                        ViewIdentity::Grounded {
                            instance: owned.clone(),
                            generation,
                            path: ViewPath::Whole,
                        },
                        Cardinality::Summary,
                        ViewProvenance::new(call_source, format!("{}.owned", view.provenance.description)),
                    ));
                }
            }
            if let ResourceInstanceId::ParamPointee { param, .. } = root {
                let heap_inst = ResourceInstanceId::ParamOwnedHeap { param, tag: 0 };
                let generation = state.resources.current_gen(&heap_inst);
                footprint.record_kill(ViewRecord::new(
                    ViewIdentity::Grounded {
                        instance: heap_inst,
                        generation,
                        path: ViewPath::Whole,
                    },
                    Cardinality::Summary,
                    ViewProvenance::new(call_source, format!("{}.owned_heap", view.provenance.description)),
                ));
            }
        }
    }

    fn apply_footprint(
        &self,
        state: &mut TwoGraphState,
        fp: &EffectFootprint,
        callee_name: &str,
        kill_label: Option<String>,
        call_source: SourceRange,
    ) {
        for r in &fp.reads {
            state.footprint.record_read(r.clone());
        }
        for w in &fp.writes {
            state.footprint.record_write(w.clone());
            let mut roots = BTreeSet::new();
            w.identity.root_instances(&mut roots);
            for root in roots {
                state.resources.bump_content_version(&root);
                if state.resources.nodes.get(&root).is_some_and(|n| n.is_enum)
                    && matches!(
                        &w.identity,
                        ViewIdentity::Grounded {
                            path: ViewPath::Whole,
                            ..
                        }
                    )
                {
                    state.deps.invalidate_layout_stable(
                        &root,
                        call_source,
                        format!("call to `{callee_name}`"),
                    );
                }
            }
        }
        for k in &fp.kills {
            let prov = KillProvenance::new(
                call_source,
                format!("call to `{callee_name}`"),
                kill_label.clone(),
            );
            self.apply_kill(state, k, &prov);
        }
        for m in &fp.moves {
            state.footprint.record_move(m.clone());
        }
        for (h, t) in &fp.connects {
            state.footprint.record_connect(h.clone(), t.clone());
            let edge = DepEdge {
                target: t.identity.clone(),
                kind: DepKind::Alive,
                provenance: t.provenance.clone(),
            };
            let mut holder_roots = BTreeSet::new();
            h.identity.root_instances(&mut holder_roots);
            for inst in holder_roots {
                let key = match inst {
                    ResourceInstanceId::LocalSlot(slot_id) => HolderKey::Local(slot_id),
                    _ => HolderKey::External,
                };
                state.deps.add_weak(key, vec![edge.clone()]);
            }
        }
        if fp.has_system {
            state.footprint.record_system(call_source);
        }
    }

    fn apply_conservative_boundary_effects(
        &self,
        state: &mut TwoGraphState,
        arg_vals: &[ExprValue],
        arg_tys: &[Term],
        boundary_name: &str,
        call_source: SourceRange,
    ) {
        let mut conservative = EffectFootprint::default();
        conservative.record_system(call_source);
        let kill_prov = KillProvenance::new(call_source, boundary_name.to_string(), None);
        for (idx, val) in arg_vals.iter().enumerate() {
            let param_ty = arg_tys.get(idx);
            let pointee_ty = param_ty.and_then(|t| match t {
                Term::Pointer(inner) => Some(inner.as_ref()),
                _ => None,
            });
            let is_ptr = pointee_ty.is_some();
            let is_owning_value = !is_ptr
                && param_ty.is_some_and(|t| self.is_owning_container_type(t));
            for v in &val.views {
                conservative.record_read(v.clone());
                if is_ptr {
                    conservative.record_write(v.clone());
                    if let Some(inner_ty) = pointee_ty
                        && self.is_owning_container_type(inner_ty)
                    {
                        self.record_conservative_container_kills(
                            state,
                            v,
                            call_source,
                            &mut conservative,
                        );
                        let mut roots = BTreeSet::new();
                        v.identity.root_instances(&mut roots);
                        for root in roots {
                            state.deps.invalidate_owned_subresources(&root, &kill_prov);
                            state.resources.bump_content_version(&root);
                        }
                    }
                } else if is_owning_value {
                    conservative.record_move(v.clone());
                }
            }
        }
        self.apply_footprint(state, &conservative, boundary_name, None, call_source);
    }

    fn apply_kill(&self, state: &mut TwoGraphState, view: &ViewRecord, prov: &KillProvenance) {
        state.footprint.record_kill(view.clone());
        match &view.identity {
            ViewIdentity::Empty | ViewIdentity::RootTop(_) => {}
            ViewIdentity::Union(items) => {
                for item in items {
                    let sub =
                        ViewRecord::new(item.clone(), view.cardinality, view.provenance.clone());
                    self.apply_kill(state, &sub, prov);
                }
            }
            ViewIdentity::Grounded {
                instance,
                path: ViewPath::Whole,
                ..
            } => {
                let killed = state.resources.kill_subtree(instance, prov.clone());
                for (k_inst, k_gen) in killed {
                    state.deps.invalidate_killed_view(
                        &view.identity,
                        Some((&k_inst, k_gen)),
                        prov,
                        &state.facts,
                    );
                }
                // Bump generation for heap/container reallocation so newly acquired views
                // after this call get `g1 != g0` and are NOT confused with dead `g0` views.
                if matches!(
                    instance,
                    ResourceInstanceId::ParamOwnedHeap { .. }
                        | ResourceInstanceId::ParamPointee { .. }
                        | ResourceInstanceId::AllocSite { .. }
                ) {
                    state.resources.allocate_next_gen(instance);
                }
            }
            ViewIdentity::Grounded { instance, .. } => {
                // Sub-region kill (field/index/range): invalidate dependent views
                // without killing the whole parent container/allocation.
                state
                    .deps
                    .invalidate_killed_view(&view.identity, None, prov, &state.facts);
                state.resources.bump_content_version(instance);
            }
            ViewIdentity::Symbolic { .. } => {
                // Encapsulated symbolic sub-resource kill (e.g. `self.buffer()` or
                // `self.sub_view(...)`): invalidate all views targeting this symbolic
                // resource (and contained sub-views) at or before this snapshot version,
                // and bump the receiver's content version so fresh post-kill views remain
                // valid while keeping the receiver container slot itself `Alive`.
                state
                    .deps
                    .invalidate_killed_view(&view.identity, None, prov, &state.facts);
                let mut roots = BTreeSet::new();
                view.identity.root_instances(&mut roots);
                for root in roots {
                    state.resources.bump_content_version(&root);
                }
            }
        }
    }

    /// Pop a lexical scope: expand implicit `Drop` of remaining live locals in
    /// reverse declaration order, `kill` local stack slots, and reject any
    /// surviving block-result dependencies pointing at those dead locals.
    fn pop_scope(
        &self,
        state: &mut TwoGraphState,
        scope_source: SourceRange,
        escaping_deps: &[DepEdge],
        limits: &mut Limits,
        depth: usize,
    ) -> Result<(), Error> {
        let Some(locals) = state.scope_stack.pop() else {
            return Ok(());
        };
        let kill_prov = KillProvenance::new(scope_source, "scope exit", None);
        for local in locals.into_iter().rev() {
            let slot = ResourceInstanceId::LocalSlot(local);
            let moved_out = state
                .resources
                .nodes
                .get(&slot)
                .is_some_and(|n| matches!(n.init, InitState::MovedOut(_)));
            if !moved_out && let Some(ty) = state.local_types.get(&local).cloned() {
                self.apply_implicit_drop(state, &ty, scope_source, limits, depth + 1)?;
            }
            let generation = state.resources.current_gen(&slot);
            let killed = state.resources.kill_subtree(&slot, kill_prov.clone());
            let view = ViewIdentity::Grounded {
                instance: slot.clone(),
                generation,
                path: ViewPath::Whole,
            };
            for (k_inst, k_gen) in killed {
                state.deps.invalidate_killed_view(
                    &view,
                    Some((&k_inst, k_gen)),
                    &kill_prov,
                    &state.facts,
                );
            }
            // Check whether block result escapes a pointer/view to this dying local!
            for dep in escaping_deps {
                let mut roots = BTreeSet::new();
                dep.target.root_instances(&mut roots);
                if roots.contains(&slot) {
                    return Err(Error::new(
                        ErrorKind::LocalAddressEscape,
                        scope_source,
                        format!(
                            "pointer or view `{}` to local storage escapes its defining block",
                            dep.provenance.description
                        ),
                    )
                    .with_note(
                        dep.provenance.source,
                        format!(
                            "local address `{}` was taken here",
                            dep.provenance.description
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Finish a return path: expand reverse-order `Drop` for all active scopes,
    /// verify returned value has no dangling or local-escaping dependencies, and
    /// record external return dependencies into `state.return_deps`.
    fn finish_return(
        &self,
        state: &mut TwoGraphState,
        result: &ExprValue,
        return_source: SourceRange,
        limits: &mut Limits,
        depth: usize,
    ) -> Result<(), Error> {
        if let Some(holder) = &result.source_holder {
            state.deps.check_holder_valid(holder, return_source)?;
        }
        self.check_deps_live(state, &result.deps, return_source)?;
        // Run implicit `Drop` on all live unmoved locals in reverse order across all scopes.
        let all_scopes: Vec<Vec<LocalId>> = state.scope_stack.iter().rev().cloned().collect();
        for scope in all_scopes {
            for local in scope.into_iter().rev() {
                if result.source_local == Some(local) {
                    continue;
                }
                let slot = ResourceInstanceId::LocalSlot(local);
                let moved_out = state
                    .resources
                    .nodes
                    .get(&slot)
                    .is_some_and(|n| matches!(n.init, InitState::MovedOut(_)));
                if !moved_out && let Some(ty) = state.local_types.get(&local).cloned() {
                    self.apply_implicit_drop(state, &ty, return_source, limits, depth + 1)?;
                }
            }
        }
        // Reject any returned dependency pointing at a callee-local stack slot (`LocalSlot`/`ParamSlot`).
        self.check_no_local_escape(&result.deps, return_source)?;
        // Record external return dependencies.
        for dep in &result.deps {
            if !is_constant_view(&dep.target) {
                state.return_deps.push(dep.clone());
            }
        }
        state.return_deps = dedup_edges(std::mem::take(&mut state.return_deps));
        Ok(())
    }

    /// Include implicit `Drop` cleanup footprint of a live local of type `ty`
    /// (`docs/resource-management/memory-effects.md:172-191`).
    fn apply_implicit_drop(
        &self,
        state: &mut TwoGraphState,
        ty: &Term,
        site: SourceRange,
        limits: &mut Limits,
        depth: usize,
    ) -> Result<(), Error> {
        if self.is_pure_scalar_type(ty) {
            return Ok(());
        }
        if depth >= MAX_EVAL_DEPTH {
            return Err(Error::new(
                ErrorKind::BudgetExceeded,
                site,
                "implicit Drop memory-effect analysis exceeded maximum evaluation depth",
            ));
        }
        let Term::Nominal { declaration, .. } = ty else {
            return Ok(());
        };
        let Some(&drop_fn_id) = self.index.drop_impls_by_nominal.get(declaration) else {
            return Ok(());
        };
        if let Some(contract) = self.oracle.resolve_decl_contract(drop_fn_id, limits)? {
            if let Some(outcomes) = &contract.outcomes {
                if let OutcomeContract::Unconditional { effect, .. } = outcomes {
                    let fp = self.eval_effect_expr(state, effect, limits, depth + 1)?;
                    state.footprint.union_with(&fp.external_only());
                } else {
                    state.footprint.record_system(site);
                }
            } else if !contract.pure {
                // Look at the concrete `Drop.drop` body/summary if available, else conservative.
                if contract.inferred_footprint.has_system {
                    state.footprint.record_system(site);
                }
                state
                    .footprint
                    .union_with(&contract.inferred_footprint.external_only());
            }
        }
        Ok(())
    }

    fn check_deps_live(
        &self,
        state: &TwoGraphState,
        deps: &[DepEdge],
        use_source: SourceRange,
    ) -> Result<(), Error> {
        for dep in deps {
            if let ViewIdentity::Grounded {
                instance,
                generation: edge_gen,
                ..
            } = &dep.target
                && let Some(node) = state.resources.nodes.get(instance)
            {
                if let Some(kill) = node.liveness.kill_provenance() {
                    return Err(Error::new(
                        ErrorKind::UseAfterKill,
                        use_source,
                        format!(
                            "memory view `{}` cannot be used because its target was killed by {}",
                            dep.provenance.description, kill.reason
                        ),
                    )
                    .with_note(
                        dep.provenance.source,
                        format!("view `{}` was acquired here", dep.provenance.description),
                    )
                    .with_note(
                        kill.source,
                        format!("target resource was killed here by {}", kill.reason),
                    ));
                }
                if *edge_gen != GenId(0) && node.generation != *edge_gen {
                    return Err(Error::new(
                        ErrorKind::UseAfterKill,
                        use_source,
                        format!(
                            "stale memory view `{}` references an earlier generation of a reallocated resource",
                            dep.provenance.description
                        ),
                    )
                    .with_note(
                        dep.provenance.source,
                        format!("stale view `{}` was acquired here", dep.provenance.description),
                    ));
                }
            }
        }
        Ok(())
    }

    fn check_no_local_escape(
        &self,
        deps: &[DepEdge],
        escape_source: SourceRange,
    ) -> Result<(), Error> {
        for dep in deps {
            if is_private_local_view(&dep.target) {
                return Err(Error::new(
                    ErrorKind::LocalAddressEscape,
                    escape_source,
                    format!(
                        "pointer or view `{}` to local storage cannot escape this function",
                        dep.provenance.description
                    ),
                )
                .with_note(
                    dep.provenance.source,
                    format!(
                        "local address `{}` was created here",
                        dep.provenance.description
                    ),
                ));
            }
        }
        Ok(())
    }

    fn bind_pattern(
        &self,
        state: &mut TwoGraphState,
        pattern: &Pattern,
        scrutinee: &ExprValue,
        scrutinee_ty: &Term,
        site: SourceRange,
        inside_variant: bool,
    ) -> Result<(), Error> {
        match pattern {
            Pattern::Binding { binding, inner } => {
                let slot = ResourceInstanceId::LocalSlot(*binding);
                state.resources.insert_alive(
                    slot,
                    MemoryRootKind::Local,
                    Cardinality::Singleton,
                    false,
                    site,
                    format!("pat#{}", binding.index),
                );
                if let Some(scope) = state.scope_stack.last_mut() {
                    scope.push(*binding);
                }
                // If binding came from matching an enum variant on a local/param enum,
                // record its storage origin so taking its address (`n.ref`) attaches a
                // `LayoutStable` edge to the enclosing enum's storage slot — while moving
                // or copying the binding by value carries only `scrutinee.deps`.
                if inside_variant && let Some(src_local) = scrutinee.source_local {
                    let enum_slot = self.slot_for_local(state, src_local);
                    let generation = state.resources.current_gen(&enum_slot);
                    state.variant_payload_origins.insert(
                        *binding,
                        DepEdge {
                            target: ViewIdentity::Grounded {
                                instance: enum_slot,
                                generation,
                                path: ViewPath::Fields(vec![FieldStep::VariantPayload {
                                    variant: 0,
                                    field: 0,
                                }]),
                            },
                            kind: DepKind::LayoutStable,
                            provenance: ViewProvenance::new(
                                site,
                                format!("variant payload of local#{}", src_local.index),
                            ),
                        },
                    );
                }
                state.local_views.insert(*binding, scrutinee.views.clone());
                state.deps.set_strong(
                    HolderKey::Local(*binding),
                    dedup_edges(scrutinee.deps.clone()),
                );
                self.bind_pattern(state, inner, scrutinee, scrutinee_ty, site, inside_variant)
            }
            Pattern::Variant { fields, .. } => {
                for f in fields {
                    self.bind_pattern(state, f, scrutinee, scrutinee_ty, site, true)?;
                }
                Ok(())
            }
            Pattern::OptionalPresent(inner) => {
                let payload_ty = match scrutinee_ty {
                    Term::Optional(inner_ty) => inner_ty.as_ref(),
                    _ => scrutinee_ty,
                };
                let may_alias = matches!(
                    payload_ty,
                    Term::Rigid { .. }
                        | Term::Bound { .. }
                        | Term::AssociatedType { .. }
                        | Term::NormalForm { .. }
                        | Term::Hole { .. }
                ) || self.is_pointer_or_view_type(payload_ty);
                if may_alias {
                    self.bind_pattern(state, inner, scrutinee, payload_ty, site, true)
                } else {
                    let cleared = ExprValue {
                        source_local: scrutinee.source_local,
                        ..Default::default()
                    };
                    self.bind_pattern(state, inner, &cleared, payload_ty, site, true)
                }
            }
            Pattern::ErrorResult { label, inner } => {
                let payload_ty = match (label, scrutinee_ty) {
                    (Some(err_ty), _) => err_ty,
                    (None, Term::ErrorResult { result, .. }) => result.as_ref(),
                    _ => scrutinee_ty,
                };
                let may_alias = matches!(
                    payload_ty,
                    Term::Rigid { .. }
                        | Term::Bound { .. }
                        | Term::AssociatedType { .. }
                        | Term::NormalForm { .. }
                        | Term::Hole { .. }
                ) || self.is_pointer_or_view_type(payload_ty);
                if !may_alias {
                    let cleared = ExprValue {
                        source_local: scrutinee.source_local,
                        ..Default::default()
                    };
                    self.bind_pattern(state, inner, &cleared, payload_ty, site, true)
                } else if label.is_some()
                    && let Some((err_views, err_deps)) = &scrutinee.error_channel
                {
                    let err_val = ExprValue {
                        views: err_views.clone(),
                        deps: err_deps.clone(),
                        source_local: scrutinee.source_local,
                        ..Default::default()
                    };
                    self.bind_pattern(state, inner, &err_val, payload_ty, site, true)
                } else {
                    self.bind_pattern(state, inner, scrutinee, payload_ty, site, true)
                }
            }
            Pattern::Tuple(fields)
            | Pattern::Record { fields, .. }
            | Pattern::AnonymousRecord { fields, .. }
            | Pattern::NominalType { fields, .. } => {
                for f in fields {
                    self.bind_pattern(state, f, scrutinee, scrutinee_ty, site, inside_variant)?;
                }
                Ok(())
            }
            Pattern::Observe { binding, inner } => {
                state.local_views.insert(*binding, scrutinee.views.clone());
                state
                    .deps
                    .set_strong(HolderKey::Local(*binding), scrutinee.deps.clone());
                self.bind_pattern(state, inner, scrutinee, scrutinee_ty, site, inside_variant)
            }
            Pattern::Guard { pattern, .. } | Pattern::Remap { pattern, .. } => self.bind_pattern(
                state,
                pattern,
                scrutinee,
                scrutinee_ty,
                site,
                inside_variant,
            ),
            Pattern::Or(arms) => {
                for a in arms {
                    self.bind_pattern(state, a, scrutinee, scrutinee_ty, site, inside_variant)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn slot_for_local(&self, state: &TwoGraphState, local: LocalId) -> ResourceInstanceId {
        if let Some(&p) = state.param_by_local.get(&local) {
            ResourceInstanceId::ParamSlot(p)
        } else {
            ResourceInstanceId::LocalSlot(local)
        }
    }

    fn expr_is_variant_payload_place(&self, state: &TwoGraphState, expr: &Expr) -> bool {
        match &expr.kind {
            K::EnumVariantFieldPtr { .. } => true,
            K::Local(id) => state.variant_payload_origins.contains_key(id),
            K::Field { value, .. } | K::AnonymousField { value, .. } => {
                self.expr_is_variant_payload_place(state, value)
            }
            _ => false,
        }
    }

    fn callee_decl_id(&self, callee: &Expr) -> Option<DeclarationId> {
        match &callee.kind {
            K::Function(id)
            | K::FunctionInstance {
                declaration: id, ..
            }
            | K::PlannedFunctionInstance {
                declaration: id, ..
            } => Some(*id),
            _ => None,
        }
    }

    fn is_named_builtin_spec(&self, callee: &Expr, name: &str) -> bool {
        let Some(decl) = self.callee_decl_id(callee) else {
            return false;
        };
        if !self.package.safety_contracts.is_spec(decl) {
            return false;
        }
        if let Some(f) = self.index.functions_by_id.get(&decl) {
            return f.name == name;
        }
        self.package
            .declaration_paths
            .get(&decl)
            .is_some_and(|p| p.name == name)
    }

    fn is_as_cell_call(&self, callee: &Expr) -> bool {
        match &callee.kind {
            K::TraitMethod { interface, .. } => self.index.as_cell_trait == Some(*interface),
            K::Function(id)
            | K::FunctionInstance {
                declaration: id, ..
            } => self
                .index
                .functions_by_id
                .get(id)
                .is_some_and(|f| f.name == "as_cell" && self.package.safety_contracts.is_spec(*id)),
            _ => false,
        }
    }
}

fn terms_same_concrete_head(a: &Term, b: &Term) -> bool {
    match (a, b) {
        (
            Term::Nominal {
                declaration: d1, ..
            },
            Term::Nominal {
                declaration: d2, ..
            },
        ) => d1 == d2,
        (Term::Primitive(p1), Term::Primitive(p2)) => p1 == p2,
        (Term::Pointer(_), Term::Pointer(_)) => true,
        (Term::Tuple(t1), Term::Tuple(t2)) => t1.len() == t2.len(),
        _ => a == b,
    }
}

fn deref_view_record(
    state: &TwoGraphState,
    base: &ViewRecord,
    site: SourceRange,
    depth: usize,
) -> ViewRecord {
    if depth >= 6 {
        return base.clone();
    }
    match &base.identity {
        ViewIdentity::Grounded {
            instance: ResourceInstanceId::ParamPointee { param, deref_depth },
            ..
        } => {
            let deeper = ResourceInstanceId::ParamPointee {
                param: *param,
                deref_depth: deref_depth.saturating_add(1),
            };
            let generation = state.resources.current_gen(&deeper);
            ViewRecord::new(
                ViewIdentity::Grounded {
                    instance: deeper,
                    generation,
                    path: ViewPath::Whole,
                },
                Cardinality::Summary,
                ViewProvenance::new(site, format!("{}.*", base.provenance.description)),
            )
        }
        ViewIdentity::Grounded {
            instance: ResourceInstanceId::LocalSlot(local_id),
            path,
            ..
        } => {
            if let ViewPath::Fields(steps) = path
                && !steps.is_empty()
            {
                let field_deps = state
                    .deps
                    .deps_of(&HolderKey::Field(*local_id, steps.clone()));
                if !field_deps.is_empty() {
                    let recs = field_deps
                        .into_iter()
                        .map(|d| ViewRecord::new(d.target, Cardinality::Summary, d.provenance))
                        .collect();
                    return ViewRecord::union(recs, site);
                }
            }
            if let Some(views) = state.local_views.get(local_id)
                && !views.is_empty()
            {
                return ViewRecord::union(views.clone(), site);
            }
            let local_deps = state.deps.deps_of(&HolderKey::Local(*local_id));
            if !local_deps.is_empty() {
                let recs = local_deps
                    .into_iter()
                    .map(|d| ViewRecord::new(d.target, Cardinality::Summary, d.provenance))
                    .collect();
                return ViewRecord::union(recs, site);
            }
            base.clone()
        }
        ViewIdentity::Grounded {
            instance: ResourceInstanceId::ParamSlot(param),
            ..
        } => {
            let inst = ResourceInstanceId::ParamPointee {
                param: *param,
                deref_depth: 1,
            };
            let generation = state.resources.current_gen(&inst);
            let label = state
                .param_labels
                .get(param)
                .cloned()
                .unwrap_or_else(|| format!("arg{param}"));
            ViewRecord::new(
                ViewIdentity::Grounded {
                    instance: inst,
                    generation,
                    path: ViewPath::Whole,
                },
                Cardinality::Summary,
                ViewProvenance::new(site, label),
            )
        }
        ViewIdentity::Union(parts) => {
            let derefed: Vec<ViewRecord> = parts
                .iter()
                .map(|part| {
                    let sub =
                        ViewRecord::new(part.clone(), base.cardinality, base.provenance.clone());
                    deref_view_record(state, &sub, site, depth + 1)
                })
                .collect();
            ViewRecord::union(derefed, site)
        }
        _ => base.clone(),
    }
}

fn append_view_field(identity: &ViewIdentity, step: FieldStep) -> ViewIdentity {
    match identity {
        ViewIdentity::Grounded {
            instance,
            generation,
            path,
        } => ViewIdentity::Grounded {
            instance: instance.clone(),
            generation: *generation,
            path: path.append_field(step),
        },
        ViewIdentity::Union(items) => {
            ViewIdentity::union(items.iter().map(|i| append_view_field(i, step.clone())))
        }
        other => other.clone(),
    }
}

fn refine_view_path(identity: &ViewIdentity, new_path: ViewPath) -> ViewIdentity {
    match identity {
        ViewIdentity::Grounded {
            instance,
            generation,
            ..
        } => ViewIdentity::Grounded {
            instance: instance.clone(),
            generation: *generation,
            path: new_path,
        },
        ViewIdentity::Union(items) => {
            ViewIdentity::union(items.iter().map(|i| refine_view_path(i, new_path.clone())))
        }
        other => other.clone(),
    }
}

fn refresh_view_gen(view: ViewRecord, resources: &ResourceGraph) -> ViewRecord {
    fn refresh_id(id: ViewIdentity, resources: &ResourceGraph) -> ViewIdentity {
        match id {
            ViewIdentity::Grounded {
                instance,
                generation: _,
                path,
            } => {
                let current = resources.current_gen(&instance);
                ViewIdentity::Grounded {
                    instance,
                    generation: current,
                    path,
                }
            }
            ViewIdentity::Union(items) => {
                ViewIdentity::union(items.into_iter().map(|i| refresh_id(i, resources)))
            }
            other => other,
        }
    }
    ViewRecord::new(
        refresh_id(view.identity, resources),
        view.cardinality,
        view.provenance,
    )
}

fn merge_expr_values(
    left: ExprValue,
    left_terminated: bool,
    right: ExprValue,
    right_terminated: bool,
) -> ExprValue {
    if left_terminated && !right_terminated {
        return right;
    }
    if right_terminated && !left_terminated {
        return left;
    }
    let error_channel = match (left.error_channel, right.error_channel) {
        (None, None) => None,
        (left_err, right_err) => {
            let (mut ev, ed) = left_err.unwrap_or_else(|| (left.views.clone(), left.deps.clone()));
            let (rv, rd) = right_err.unwrap_or_else(|| (right.views.clone(), right.deps.clone()));
            for v in rv {
                if !ev.contains(&v) {
                    ev.push(v);
                }
            }
            Some((ev, dedup_edges(ed.into_iter().chain(rd).collect())))
        }
    };
    let mut views = left.views;
    for v in right.views {
        if !views.contains(&v) {
            views.push(v);
        }
    }
    let deps = dedup_edges(left.deps.into_iter().chain(right.deps).collect());
    let int_term = if left.int_term == right.int_term {
        left.int_term
    } else {
        None
    };
    ExprValue {
        views,
        deps,
        error_channel,
        int_term,
        source_local: if left.source_local == right.source_local {
            left.source_local
        } else {
            None
        },
        source_holder: if left.source_holder == right.source_holder {
            left.source_holder
        } else {
            None
        },
    }
}

/// 1-step recency abstraction on loop backedge (Hard Boundary 3): demote
/// `AllocSite { site, Current }` to `AllocSite { site, History }` (`Summary`).
fn demote_loop_allocations(state: &mut TwoGraphState) {
    let current_allocs: Vec<(ResourceInstanceId, ResourceNode)> = state
        .resources
        .nodes
        .iter()
        .filter_map(|(id, node)| {
            if matches!(
                id,
                ResourceInstanceId::AllocSite {
                    recency: Recency::Current,
                    ..
                }
            ) {
                Some((id.clone(), node.clone()))
            } else {
                None
            }
        })
        .collect();
    for (curr_id, mut node) in current_allocs {
        let ResourceInstanceId::AllocSite { site, .. } = curr_id else {
            continue;
        };
        let hist_id = ResourceInstanceId::AllocSite {
            site,
            recency: Recency::History,
        };
        node.cardinality = Cardinality::Summary;
        state.resources.nodes.insert(hist_id, node);
    }
}

/// Exact semantic fixed-point comparison across loop iterations covering
/// resource liveness/init/cardinality/ownership, dependency edges &
/// invalidations, all 6 footprint channels, local view bindings, facts,
/// and return dependencies (ignoring monotonic `content_version` counters).
fn loop_state_converged(prev: &TwoGraphState, next: &TwoGraphState) -> Result<(), String> {
    if prev.resources.nodes.len() != next.resources.nodes.len() {
        return Err(format!(
            "resource nodes len {} -> {}",
            prev.resources.nodes.len(),
            next.resources.nodes.len()
        ));
    }
    for (id, pnode) in &prev.resources.nodes {
        let Some(nnode) = next.resources.nodes.get(id) else {
            return Err(format!("missing resource node {id}"));
        };
        if pnode.liveness != nnode.liveness
            || pnode.init != nnode.init
            || pnode.cardinality != nnode.cardinality
            || pnode.owns != nnode.owns
            || pnode.contains != nnode.contains
        {
            return Err(format!(
                "resource node {id} changed: liveness={}->{}, init={}->{}, card={:?}->{:?}",
                pnode.liveness,
                nnode.liveness,
                pnode.init,
                nnode.init,
                pnode.cardinality,
                nnode.cardinality
            ));
        }
    }
    if prev.deps.invalidated.len() != next.deps.invalidated.len()
        || !prev
            .deps
            .invalidated
            .keys()
            .all(|k| next.deps.invalidated.contains_key(k))
    {
        return Err(format!(
            "invalidated holders {} -> {}",
            prev.deps.invalidated.len(),
            next.deps.invalidated.len()
        ));
    }
    if prev.deps.holder_deps != next.deps.holder_deps {
        return Err(format!(
            "holder_deps changed ({} -> {})",
            prev.deps.holder_deps.len(),
            next.deps.holder_deps.len()
        ));
    }
    if prev.footprint.reads != next.footprint.reads
        || prev.footprint.writes != next.footprint.writes
        || prev.footprint.kills != next.footprint.kills
        || prev.footprint.moves != next.footprint.moves
        || prev.footprint.connects != next.footprint.connects
        || prev.footprint.has_system != next.footprint.has_system
    {
        let extra_write = next
            .footprint
            .writes
            .iter()
            .find(|w| !prev.footprint.writes.contains(w))
            .map(|w| format!("; extra_write={w}"))
            .unwrap_or_default();
        return Err(format!(
            "footprint changed (r {}->{}, w {}->{}, k {}->{}, m {}->{}, c {}->{}, sys {}->{}{extra_write})",
            prev.footprint.reads.len(),
            next.footprint.reads.len(),
            prev.footprint.writes.len(),
            next.footprint.writes.len(),
            prev.footprint.kills.len(),
            next.footprint.kills.len(),
            prev.footprint.moves.len(),
            next.footprint.moves.len(),
            prev.footprint.connects.len(),
            next.footprint.connects.len(),
            prev.footprint.has_system,
            next.footprint.has_system
        ));
    }
    if prev.local_views != next.local_views {
        return Err(format!(
            "local_views changed ({} -> {})",
            prev.local_views.len(),
            next.local_views.len()
        ));
    }
    if prev.facts != next.facts || prev.bool_facts != next.bool_facts {
        return Err("facts/bool_facts changed".into());
    }
    if prev.return_deps != next.return_deps {
        return Err("return_deps changed".into());
    }
    Ok(())
}

/// Sound widening operator applied when a loop does not converge within
/// `MAX_LOOP_ITERATIONS`:
/// 1. Demotes loop-modified resources to `Summary` and resets their monotonic
///    `GenId`/`content_version` stamps to pre-loop baselines.
/// 2. Resets loop-modified `local_versions` so loop induction variables (`i = i + 1`)
///    stabilize instead of spawning unbounded SSA versions (`i@v1, i@v2, ...`).
/// 3. Widens `ViewPath::Index(_)` / `ViewPath::Range(..)` to `ViewPath::Whole`
///    (a sound over-approximation: `base[i] ⊆ base`) and normalizes symbolic
///    snapshot versions / opaque index arguments, while preserving EVERY
///    liveness degradation, invalidation, kill, write, and dependency edge.
fn widen_loop_state(pre_loop: &TwoGraphState, state: &mut TwoGraphState) {
    let mut modified_base_gens: BTreeMap<ResourceInstanceId, GenId> = BTreeMap::new();
    for (id, node) in &mut state.resources.nodes {
        let changed = match pre_loop.resources.nodes.get(id) {
            None => true,
            Some(pre) => {
                pre.generation != node.generation
                    || pre.content_version != node.content_version
                    || pre.liveness != node.liveness
                    || pre.init != node.init
                    || pre.cardinality != node.cardinality
            }
        };
        if changed {
            node.cardinality = Cardinality::Summary;
            let base_gen = pre_loop
                .resources
                .nodes
                .get(id)
                .map_or(GenId(0), |n| n.generation);
            node.generation = base_gen;
            node.content_version = pre_loop
                .resources
                .nodes
                .get(id)
                .map_or(0, |n| n.content_version);
            modified_base_gens.insert(id.clone(), base_gen);
        }
    }
    let mut modified_locals = BTreeSet::new();
    for (&local, &ver) in &state.local_versions {
        if pre_loop.local_version(local) != ver {
            modified_locals.insert(local);
        }
    }
    for &local in &modified_locals {
        let base_ver = pre_loop.local_version(local);
        if base_ver == 0 {
            state.local_versions.remove(&local);
        } else {
            state.local_versions.insert(local, base_ver);
        }
    }

    fn widen_path(path: ViewPath) -> ViewPath {
        match path {
            ViewPath::Whole => ViewPath::Whole,
            ViewPath::Fields(steps) => ViewPath::Fields(steps),
            ViewPath::Element(_) | ViewPath::Interval { .. } => ViewPath::Whole,
        }
    }

    fn widened_gen_for(
        inst: &ResourceInstanceId,
        current_gen: GenId,
        pre_nodes: &BTreeMap<ResourceInstanceId, ResourceNode>,
        modified: &BTreeMap<ResourceInstanceId, GenId>,
    ) -> Option<GenId> {
        if let Some(&g) = modified.get(inst) {
            Some(g)
        } else if !pre_nodes.contains_key(inst) {
            // Loop-local resource (e.g. declared on a `break`-terminated path or
            // nested loop) not present before loop entry collapses to GenId(0).
            Some(GenId(0))
        } else {
            let _ = current_gen;
            None
        }
    }

    fn normalize_sym_arg(
        arg: SymbolicArg,
        pre_nodes: &BTreeMap<ResourceInstanceId, ResourceNode>,
        modified: &BTreeMap<ResourceInstanceId, GenId>,
        widen_indices: bool,
    ) -> SymbolicArg {
        match arg {
            SymbolicArg::Instance(inst, generation) => {
                let next_gen = widened_gen_for(&inst, generation, pre_nodes, modified)
                    .unwrap_or(generation);
                SymbolicArg::Instance(inst, next_gen)
            }
            SymbolicArg::InstancePath(inst, generation, steps) => {
                let next_gen = widened_gen_for(&inst, generation, pre_nodes, modified)
                    .unwrap_or(generation);
                SymbolicArg::InstancePath(inst, next_gen, steps)
            }
            SymbolicArg::Int(t) => {
                if widen_indices {
                    SymbolicArg::Opaque(0)
                } else {
                    SymbolicArg::Int(t)
                }
            }
            other => other,
        }
    }

    fn normalize_view_id(
        id: ViewIdentity,
        pre_nodes: &BTreeMap<ResourceInstanceId, ResourceNode>,
        modified: &BTreeMap<ResourceInstanceId, GenId>,
        widen_indices: bool,
    ) -> ViewIdentity {
        match id {
            ViewIdentity::Grounded {
                instance,
                generation,
                path,
            } => {
                let next_gen = widened_gen_for(&instance, generation, pre_nodes, modified)
                    .unwrap_or(generation);
                let next_path = if widen_indices {
                    widen_path(path)
                } else {
                    path
                };
                ViewIdentity::Grounded {
                    instance,
                    generation: next_gen,
                    path: next_path,
                }
            }
            ViewIdentity::Symbolic {
                spec_fn,
                receiver,
                args,
                snapshot_ver,
            } => {
                let is_modified = receiver
                    .as_ref()
                    .and_then(|r| r.instance())
                    .is_some_and(|inst| {
                        modified.contains_key(inst) || !pre_nodes.contains_key(inst)
                    });
                let ver = if is_modified || widen_indices {
                    0
                } else {
                    snapshot_ver
                };
                let next_receiver = receiver
                    .map(|r| normalize_sym_arg(r, pre_nodes, modified, widen_indices));
                let next_args = args
                    .into_iter()
                    .map(|a| normalize_sym_arg(a, pre_nodes, modified, widen_indices))
                    .collect();
                ViewIdentity::Symbolic {
                    spec_fn,
                    receiver: next_receiver,
                    args: next_args,
                    snapshot_ver: ver,
                }
            }
            ViewIdentity::Union(items) => ViewIdentity::union(
                items
                    .into_iter()
                    .map(|i| normalize_view_id(i, pre_nodes, modified, widen_indices)),
            ),
            other => other,
        }
    }
    fn normalize_view_record(
        mut v: ViewRecord,
        pre_nodes: &BTreeMap<ResourceInstanceId, ResourceNode>,
        modified: &BTreeMap<ResourceInstanceId, GenId>,
        widen_indices: bool,
    ) -> ViewRecord {
        let mut roots = BTreeSet::new();
        v.identity.root_instances(&mut roots);
        let touches_modified = roots
            .iter()
            .any(|r| modified.contains_key(r) || !pre_nodes.contains_key(r));
        let path_widened = matches!(
            &v.identity,
            ViewIdentity::Grounded {
                path: ViewPath::Element(_) | ViewPath::Interval { .. },
                ..
            }
        );
        v.identity = normalize_view_id(v.identity, pre_nodes, modified, widen_indices);
        if touches_modified || (widen_indices && path_widened) {
            v.cardinality = Cardinality::Summary;
        }
        v
    }
    fn normalize_views(
        views: &mut Vec<ViewRecord>,
        pre_nodes: &BTreeMap<ResourceInstanceId, ResourceNode>,
        modified: &BTreeMap<ResourceInstanceId, GenId>,
        widen_indices: bool,
    ) {
        let mut out: Vec<ViewRecord> = Vec::with_capacity(views.len());
        for v in std::mem::take(views) {
            let v = normalize_view_record(v, pre_nodes, modified, widen_indices);
            if let Some(existing) = out.iter_mut().find(|e| e.identity == v.identity) {
                if v.cardinality == Cardinality::Summary {
                    existing.cardinality = Cardinality::Summary;
                }
            } else {
                out.push(v);
            }
        }
        *views = out;
    }
    fn normalize_edges(
        edges: &mut Vec<DepEdge>,
        pre_nodes: &BTreeMap<ResourceInstanceId, ResourceNode>,
        modified: &BTreeMap<ResourceInstanceId, GenId>,
        widen_indices: bool,
    ) {
        let normalized: Vec<DepEdge> = std::mem::take(edges)
            .into_iter()
            .map(|mut e| {
                e.target = normalize_view_id(e.target, pre_nodes, modified, widen_indices);
                e
            })
            .collect();
        *edges = dedup_edges(normalized);
    }
    let pre_nodes = &pre_loop.resources.nodes;
    normalize_views(&mut state.footprint.reads, pre_nodes, &modified_base_gens, true);
    normalize_views(&mut state.footprint.writes, pre_nodes, &modified_base_gens, true);
    normalize_views(&mut state.footprint.kills, pre_nodes, &modified_base_gens, true);
    normalize_views(&mut state.footprint.moves, pre_nodes, &modified_base_gens, true);
    let mut norm_connects: Vec<(ViewRecord, ViewRecord)> =
        Vec::with_capacity(state.footprint.connects.len());
    for (h, t) in std::mem::take(&mut state.footprint.connects) {
        let h = normalize_view_record(h, pre_nodes, &modified_base_gens, true);
        let t = normalize_view_record(t, pre_nodes, &modified_base_gens, true);
        if !norm_connects.contains(&(h.clone(), t.clone())) {
            norm_connects.push((h, t));
        }
    }
    state.footprint.connects = norm_connects;
    for views in state.local_views.values_mut() {
        normalize_views(views, pre_nodes, &modified_base_gens, true);
    }
    normalize_edges(&mut state.return_deps, pre_nodes, &modified_base_gens, true);
    let mut new_deps = DepGraph::default();
    new_deps.invalidated = state.deps.invalidated.clone();
    for (holder, mut edges) in std::mem::take(&mut state.deps.holder_deps) {
        normalize_edges(&mut edges, pre_nodes, &modified_base_gens, true);
        new_deps.set_strong(holder, edges);
    }
    state.deps = new_deps;
    state.facts = pre_loop.facts.intersect(&state.facts);
    state
        .bool_facts
        .retain(|k, v| pre_loop.bool_facts.get(k) == Some(v));
    state
        .local_int_values
        .retain(|k, v| pre_loop.local_int_values.get(k) == Some(v));
}

fn map_view_to_caller(
    view: &ViewRecord,
    arg_vals: &[ExprValue],
    call_source: SourceRange,
) -> Vec<ViewRecord> {
    match &view.identity {
        ViewIdentity::Grounded {
            instance: ResourceInstanceId::ParamPointee { param, .. },
            path,
            ..
        } => {
            if let Some(arg) = arg_vals.get(*param as usize)
                && !arg.views.is_empty()
            {
                return arg
                    .views
                    .iter()
                    .map(|av| {
                        let id = match path {
                            ViewPath::Whole => av.identity.clone(),
                            ViewPath::Fields(steps) => {
                                steps.iter().fold(av.identity.clone(), |acc, s| {
                                    append_view_field(&acc, s.clone())
                                })
                            }
                            other => refine_view_path(&av.identity, other.clone()),
                        };
                        ViewRecord::new(
                            id,
                            av.cardinality,
                            ViewProvenance::new(call_source, av.provenance.description.clone()),
                        )
                    })
                    .collect();
            }
            vec![view.clone()]
        }
        ViewIdentity::Grounded {
            instance: ResourceInstanceId::ParamOwnedHeap { param, tag },
            generation,
            path,
        } => {
            if let Some(arg) = arg_vals.get(*param as usize)
                && !arg.views.is_empty()
            {
                let mut out = Vec::new();
                for av in &arg.views {
                    if let ViewIdentity::Grounded {
                        instance:
                            ResourceInstanceId::ParamPointee {
                                param: caller_param,
                                ..
                            }
                            | ResourceInstanceId::ParamSlot(caller_param),
                        ..
                    } = &av.identity
                    {
                        out.push(ViewRecord::new(
                            ViewIdentity::Grounded {
                                instance: ResourceInstanceId::ParamOwnedHeap {
                                    param: *caller_param,
                                    tag: *tag,
                                },
                                generation: *generation,
                                path: path.clone(),
                            },
                            view.cardinality,
                            ViewProvenance::new(call_source, view.provenance.description.clone()),
                        ));
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
            vec![view.clone()]
        }
        ViewIdentity::Symbolic {
            spec_fn,
            receiver,
            args,
            snapshot_ver,
        } => {
            let map_sym_arg = |sym: &SymbolicArg| -> SymbolicArg {
                match sym {
                    SymbolicArg::Instance(
                        ResourceInstanceId::ParamPointee { param, .. }
                        | ResourceInstanceId::ParamSlot(param),
                        _,
                    ) => arg_vals
                        .get(*param as usize)
                        .and_then(|av| av.views.first())
                        .and_then(|v| Analyzer::symbolic_arg_from_view(&v.identity))
                        .unwrap_or_else(|| sym.clone()),
                    SymbolicArg::InstancePath(
                        ResourceInstanceId::ParamPointee { param, .. }
                        | ResourceInstanceId::ParamSlot(param),
                        _,
                        steps,
                    ) => {
                        if let Some(av) = arg_vals
                            .get(*param as usize)
                            .and_then(|av| av.views.first())
                            && let ViewIdentity::Grounded {
                                instance,
                                generation,
                                path,
                            } = &av.identity
                        {
                            let mut combined = match path {
                                ViewPath::Fields(base) => base.clone(),
                                _ => Vec::new(),
                            };
                            combined.extend(steps.iter().cloned());
                            return SymbolicArg::InstancePath(
                                instance.clone(),
                                *generation,
                                combined,
                            );
                        }
                        sym.clone()
                    }
                    other => other.clone(),
                }
            };
            vec![ViewRecord::new(
                ViewIdentity::Symbolic {
                    spec_fn: *spec_fn,
                    receiver: receiver.as_ref().map(map_sym_arg),
                    args: args.iter().map(map_sym_arg).collect(),
                    snapshot_ver: *snapshot_ver,
                },
                view.cardinality,
                ViewProvenance::new(call_source, view.provenance.description.clone()),
            )]
        }
        ViewIdentity::Union(items) => {
            let mut out = Vec::new();
            for item in items {
                let sub = ViewRecord::new(item.clone(), view.cardinality, view.provenance.clone());
                out.extend(map_view_to_caller(&sub, arg_vals, call_source));
            }
            if out.is_empty() {
                vec![view.clone()]
            } else {
                out
            }
        }
        _ => vec![view.clone()],
    }
}

fn map_dep_to_caller(
    dep: &DepEdge,
    arg_vals: &[ExprValue],
    call_source: SourceRange,
) -> Vec<DepEdge> {
    let v = ViewRecord::new(
        dep.target.clone(),
        Cardinality::Summary,
        dep.provenance.clone(),
    );
    map_view_to_caller(&v, arg_vals, call_source)
        .into_iter()
        .map(|mv| DepEdge {
            target: mv.identity,
            kind: dep.kind,
            provenance: mv.provenance,
        })
        .collect()
}

fn map_footprint_to_caller(
    fp: &EffectFootprint,
    arg_vals: &[ExprValue],
    call_source: SourceRange,
) -> EffectFootprint {
    let mut out = EffectFootprint::default();
    for r in &fp.reads {
        for m in map_view_to_caller(r, arg_vals, call_source) {
            out.record_read(m);
        }
    }
    for w in &fp.writes {
        for m in map_view_to_caller(w, arg_vals, call_source) {
            out.record_write(m);
        }
    }
    for k in &fp.kills {
        for m in map_view_to_caller(k, arg_vals, call_source) {
            out.record_kill(m);
        }
    }
    for mv in &fp.moves {
        for m in map_view_to_caller(mv, arg_vals, call_source) {
            out.record_move(m);
        }
    }
    if fp.has_system {
        out.record_system(call_source);
    }
    out
}

/// Returns true if a `spec fn` body touches NO struct fields or raw memory
/// intrinsics, so unfolding it across a package boundary cannot leak internal
/// representation details (e.g., forwarding `self.*`, `self'refcell`,
/// `empty_view()`, `empty_effect()`, or calling an encapsulated `self.buffer()`).
fn spec_body_is_encapsulation_safe(expr: &Expr, depth: usize) -> bool {
    if depth >= 32 {
        return false;
    }
    match &expr.kind {
        K::Field { .. }
        | K::PointerField { .. }
        | K::AnonymousField { .. }
        | K::PointerAnonymousField { .. }
        | K::Intrinsic { .. } => false,
        K::Block { statements, result } | K::CallPreparation { statements, result } => {
            statements
                .iter()
                .all(|s| spec_body_is_encapsulation_safe(s, depth + 1))
                && result
                    .as_ref()
                    .is_none_or(|r| spec_body_is_encapsulation_safe(r, depth + 1))
        }
        K::Return(Some(inner))
        | K::UnsafeScope(inner)
        | K::ReadPointer(inner)
        | K::AddressOf(inner)
        | K::MemoryCellView(inner) => spec_body_is_encapsulation_safe(inner, depth + 1),
        K::MemoryRefCellView { target, range } => {
            spec_body_is_encapsulation_safe(target, depth + 1)
                && range
                    .as_ref()
                    .is_none_or(|r| spec_body_is_encapsulation_safe(r, depth + 1))
        }
        K::Call {
            callee, arguments, ..
        } => {
            spec_body_is_encapsulation_safe(callee, depth + 1)
                && arguments
                    .iter()
                    .all(|a| spec_body_is_encapsulation_safe(&a.value, depth + 1))
        }
        K::Local(_)
        | K::Literal(_)
        | K::Unit
        | K::MemoryViewRoot(_)
        | K::Function(_)
        | K::FunctionInstance { .. }
        | K::TraitMethod { .. }
        | K::StaticAddress(_)
        | K::Return(None) => true,
        _ => false,
    }
}

/// Parse an integer literal spelling (possibly with underscores, radix prefix,
/// or trailing integer type suffix such as `0usize`, `1u32`, `0x10_usize`).
fn parse_int_literal(raw: &str, negative: bool) -> Option<i128> {
    let trimmed = raw.trim();
    let (neg, rest) = if let Some(stripped) = trimmed.strip_prefix('-') {
        (!negative, stripped)
    } else if let Some(stripped) = trimmed.strip_prefix('+') {
        (negative, stripped)
    } else {
        (negative, trimmed)
    };
    let clean: String = rest.chars().filter(|&c| c != '_').collect();
    let (radix, body) = if let Some(hex) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        (16, hex)
    } else if let Some(bin) = clean
        .strip_prefix("0b")
        .or_else(|| clean.strip_prefix("0B"))
    {
        (2, bin)
    } else if let Some(oct) = clean
        .strip_prefix("0o")
        .or_else(|| clean.strip_prefix("0O"))
    {
        (8, oct)
    } else {
        (10, clean.as_str())
    };
    let digits = [
        "usize", "isize", "u128", "i128", "u64", "i64", "u32", "i32", "u16", "i16", "u8", "i8",
    ]
    .iter()
    .find_map(|suffix| body.strip_suffix(suffix))
    .unwrap_or(body);
    let val = i128::from_str_radix(digits, radix).ok()?;
    if neg { val.checked_neg() } else { Some(val) }
}

/// Returns true if `ty` is an unsigned primitive integer type (`u8`..`u128`, `usize`),
/// whose values are always non-negative (`0 <= x`).
fn is_unsigned_int_type(ty: &Term) -> bool {
    matches!(
        ty,
        Term::Primitive(P::U8 | P::U16 | P::U32 | P::U64 | P::U128 | P::Usize)
    )
}

fn is_int_primitive_type(ty: &Term) -> bool {
    matches!(
        ty,
        Term::Primitive(
            P::U8
                | P::U16
                | P::U32
                | P::U64
                | P::U128
                | P::Usize
                | P::I8
                | P::I16
                | P::I32
                | P::I64
                | P::I128
                | P::Isize
                | P::Integer
        )
    )
}

/// Returns true if a formal parameter type represents a polymorphic by-value
/// slot (`T`, `?T`, `!E T`, `(T, U)`) or closure parameter (`%c fn(...)`), as
/// opposed to a concrete pointer/view (`*T`, `str`, `Slice<T>`).
fn term_is_polymorphic_value_param(ty: &Term, depth: usize) -> bool {
    if depth >= 4 {
        return false;
    }
    match ty {
        Term::Rigid { .. } | Term::Closure { .. } => true,
        Term::Optional(inner) => term_is_polymorphic_value_param(inner, depth + 1),
        Term::ErrorResult { result, .. } => term_is_polymorphic_value_param(result, depth + 1),
        Term::Tuple(items) => items
            .iter()
            .any(|item| term_is_polymorphic_value_param(item, depth + 1)),
        Term::Record(fields) => fields
            .iter()
            .any(|(_, field_ty)| term_is_polymorphic_value_param(field_ty, depth + 1)),
        _ => false,
    }
}
