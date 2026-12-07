//! Two-tier memory view representation and extensional set algebra.
//!
//! Implements `docs/resource-management/memory-views.md`:
//! - Tier 1: `Grounded { instance, generation, path }` — extensional equality over
//!   concrete `(instance_id, gen_id, path_or_interval)`.
//! - Tier 2: `Symbolic { spec_fn, receiver, args, snapshot_ver }` — abstract
//!   view across private-field encapsulation or generic trait boundaries, plus
//!   coarse `RootTop(MemoryRootKind)` upper bounds.
//! - Cardinality (`Singleton | Summary`) separates strong updates from weak
//!   merged updates.
//! - `ViewProvenance` is retained solely for diagnostics and excluded from
//!   extensional identity equality.
use nir::DeclarationId;
use nir::program::{LocalId, MemoryRootKind, SourceRange};
use std::collections::BTreeSet;
use std::fmt;

/// Strict three-valued logic (Hard Boundary 5): `Unknown` is never silently
/// treated as `True`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TriBool {
    True,
    False,
    Unknown,
}

impl TriBool {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::True => "true",
            Self::False => "false",
            Self::Unknown => "unknown",
        }
    }

    pub const fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::False, _) | (_, Self::False) => Self::False,
            (Self::True, Self::True) => Self::True,
            _ => Self::Unknown,
        }
    }

    pub const fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::True, _) | (_, Self::True) => Self::True,
            (Self::False, Self::False) => Self::False,
            _ => Self::Unknown,
        }
    }

    pub const fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::Unknown => Self::Unknown,
        }
    }
}

impl fmt::Display for TriBool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 1-step recency tag for allocation sites inside loops (Hard Boundary 3):
/// the current iteration's allocation is `Singleton`, while prior iterations
/// merge into `History` (`Summary`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Recency {
    Current,
    History,
}

impl fmt::Display for Recency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Current => "current",
            Self::History => "history",
        })
    }
}

/// Monotonic lifecycle generation identifier separating distinct lifetimes of
/// the same storage/allocation site (e.g., before vs after `kill`/`realloc`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GenId(pub u64);

impl fmt::Display for GenId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(generation {})", self.0)
    }
}

/// Cardinality of a memory view or resource node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cardinality {
    /// Guaranteed to denote at most one concrete runtime instance; permits
    /// strong updates and exact ownership transfer.
    Singleton,
    /// May summarize multiple runtime instances (e.g., loop history allocations
    /// or multi-element intervals); permits only weak updates.
    Summary,
}

impl Cardinality {
    pub const fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Singleton, Self::Singleton) => Self::Singleton,
            _ => Self::Summary,
        }
    }
}

impl fmt::Display for Cardinality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Singleton => "singleton",
            Self::Summary => "summary",
        })
    }
}

/// Diagnostic-only source origin for a memory view. Deliberately excluded from
/// extensional `Eq`/`Ord`/`Hash` comparisons on `ViewRecord`.
#[derive(Clone, Debug)]
pub struct ViewProvenance {
    pub source: SourceRange,
    pub description: String,
}

impl ViewProvenance {
    pub fn new(source: SourceRange, description: impl Into<String>) -> Self {
        let mut description = description.into();
        if description.len() > 160 {
            let cut = description.floor_char_boundary(157);
            description.truncate(cut);
            description.push_str("...");
        }
        Self {
            source,
            description,
        }
    }

    pub fn synthetic(description: impl Into<String>) -> Self {
        Self {
            source: SourceRange { start: 0, end: 0 },
            description: description.into(),
        }
    }
}

impl fmt::Display for ViewProvenance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(provenance (source {}) (desc {:?}))",
            self.source, self.description
        )
    }
}

/// Concrete storage or allocation instance identity in the resource graph $G_R$.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResourceInstanceId {
    /// Stack parameter slot (`param'cell`).
    ParamSlot(u32),
    /// Pointee region reached by dereferencing a pointer/view parameter
    /// (`deref_depth = 1` for `p: *T` / `s: str`, `2` for `p.*` on `p: **T`).
    ParamPointee { param: u32, deref_depth: u8 },
    /// Heap allocation owned by an input container parameter (e.g., `vec.buffer()`).
    ParamOwnedHeap { param: u32, tag: u32 },
    /// Local stack binding slot (`x'cell`).
    LocalSlot(LocalId),
    /// Dynamic allocation site with 1-step recency abstraction.
    AllocSite { site: SourceRange, recency: Recency },
    /// Global mutable `static` storage slot.
    StaticSlot(DeclarationId),
    /// Immutable global constant storage slot.
    ConstSlot(DeclarationId),
    /// Coarse-grained abstract root category.
    Root(MemoryRootKind),
}

impl ResourceInstanceId {
    /// Coarse root classification for inclusion into `.local`/`.heap`/`.global`/etc.
    pub fn root_kind(&self) -> MemoryRootKind {
        match self {
            Self::ParamSlot(_) | Self::LocalSlot(_) => MemoryRootKind::Local,
            Self::ParamOwnedHeap { .. } | Self::AllocSite { .. } => MemoryRootKind::Heap,
            Self::StaticSlot(_) => MemoryRootKind::Global,
            Self::ConstSlot(_) => MemoryRootKind::Constant,
            Self::ParamPointee { .. } => MemoryRootKind::External,
            Self::Root(kind) => *kind,
        }
    }

    /// Returns `true` if this instance is a callee-private stack slot that does
    /// not exist in the caller's entry state.
    pub fn is_callee_local(&self) -> bool {
        matches!(self, Self::LocalSlot(_) | Self::ParamSlot(_))
    }

    /// Returns `true` if this instance denotes an input parameter's storage or
    /// externally owned memory.
    pub fn param_index(&self) -> Option<u32> {
        match self {
            Self::ParamSlot(p)
            | Self::ParamPointee { param: p, .. }
            | Self::ParamOwnedHeap { param: p, .. } => Some(*p),
            _ => None,
        }
    }
}

impl fmt::Display for ResourceInstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ParamSlot(idx) => write!(f, "(param-slot {idx})"),
            Self::ParamPointee { param, deref_depth } => {
                write!(f, "(param-pointee {param} (depth {deref_depth}))")
            }
            Self::ParamOwnedHeap { param, tag } => {
                write!(f, "(param-owned-heap {param} (tag {tag}))")
            }
            Self::LocalSlot(local) => write!(f, "(local-slot {local})"),
            Self::AllocSite { site, recency } => {
                write!(f, "(alloc-site (source {site}) (recency {recency}))")
            }
            Self::StaticSlot(decl) => write!(f, "(static-slot {decl})"),
            Self::ConstSlot(decl) => write!(f, "(const-slot {decl})"),
            Self::Root(kind) => write!(f, "(root {kind})"),
        }
    }
}

/// One structural projection step inside a grounded resource instance.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FieldStep {
    /// Struct or tuple field at fixed non-overlapping layout index.
    StructField(u32),
    /// Enum variant payload field (`variant`, `field`). Requires `LayoutStable`.
    VariantPayload { variant: u32, field: u32 },
    /// Overlapping union field; distinct indices are NEVER assumed disjoint.
    UnionField(u32),
}

impl fmt::Display for FieldStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StructField(i) => write!(f, "(field {i})"),
            Self::VariantPayload { variant, field } => {
                write!(f, "(variant-field {variant} {field})")
            }
            Self::UnionField(i) => write!(f, "(union-field {i})"),
        }
    }
}

/// Snapshot argument used inside symbolic views (`ViewIdentity::Symbolic`) and
/// symbolic index terms (`IndexTerm::SpecCall`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SymbolicArg {
    Instance(ResourceInstanceId, GenId),
    InstancePath(ResourceInstanceId, GenId, Vec<FieldStep>),
    Int(IndexTerm),
    Bool(bool),
    Opaque(u64),
}

impl SymbolicArg {
    pub fn instance(&self) -> Option<&ResourceInstanceId> {
        match self {
            Self::Instance(inst, _) | Self::InstancePath(inst, _, _) => Some(inst),
            _ => None,
        }
    }
}

impl fmt::Display for SymbolicArg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Instance(inst, generation) => write!(f, "(sym-instance {inst} {generation})"),
            Self::InstancePath(inst, generation, path) => {
                write!(f, "(sym-instance-path {inst} {generation}")?;
                for step in path {
                    write!(f, " {step}")?;
                }
                f.write_str(")")
            }
            Self::Int(term) => write!(f, "(sym-int {term})"),
            Self::Bool(b) => write!(f, "(sym-bool {b})"),
            Self::Opaque(id) => write!(f, "(sym-opaque {id})"),
        }
    }
}

/// Symbolic integer/SSA snapshot expression for element indices and interval
/// endpoints (Hard Boundary 2: bounded linear integer/SSA terms only; floats,
/// FFI, and unexpanded calls abstract to `Opaque`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IndexTerm {
    Const(i128),
    Param(u32),
    LocalSnap {
        local: LocalId,
        version: u64,
    },
    SpecCall {
        decl: DeclarationId,
        receiver: Option<Box<SymbolicArg>>,
        args: Vec<SymbolicArg>,
        snapshot_ver: u64,
    },
    /// Snapshot scalar field read (`self.raw_len.*` at `content_ver`).
    FieldRead {
        target: Box<SymbolicArg>,
        content_ver: u64,
    },
    Add(Box<IndexTerm>, Box<IndexTerm>),
    Sub(Box<IndexTerm>, Box<IndexTerm>),
    Opaque(u64),
}

impl IndexTerm {
    /// Normalize constant folding on linear `Add`/`Sub`.
    pub fn simplify(&self) -> Self {
        match self {
            Self::Add(a, b) => {
                let a = a.simplify();
                let b = b.simplify();
                match (&a, &b) {
                    (Self::Const(x), Self::Const(y)) => x
                        .checked_add(*y)
                        .map_or(Self::Add(Box::new(a), Box::new(b)), Self::Const),
                    (Self::Const(0), _) => b,
                    (_, Self::Const(0)) => a,
                    _ => Self::Add(Box::new(a), Box::new(b)),
                }
            }
            Self::Sub(a, b) => {
                let a = a.simplify();
                let b = b.simplify();
                match (&a, &b) {
                    (Self::Const(x), Self::Const(y)) => x
                        .checked_sub(*y)
                        .map_or(Self::Sub(Box::new(a), Box::new(b)), Self::Const),
                    (_, Self::Const(0)) => a,
                    _ if a == b => Self::Const(0),
                    _ => Self::Sub(Box::new(a), Box::new(b)),
                }
            }
            other => other.clone(),
        }
    }
}

impl fmt::Display for IndexTerm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Const(n) => write!(f, "{n}"),
            Self::Param(i) => write!(f, "(idx-param {i})"),
            Self::LocalSnap { local, version } => {
                write!(f, "(idx-local {local} (v {version}))")
            }
            Self::SpecCall {
                decl,
                receiver,
                args,
                snapshot_ver,
            } => {
                write!(f, "(idx-spec {decl} (v {snapshot_ver})")?;
                if let Some(r) = receiver {
                    write!(f, " (recv {r})")?;
                }
                for a in args {
                    write!(f, " {a}")?;
                }
                f.write_str(")")
            }
            Self::FieldRead {
                target,
                content_ver,
            } => write!(f, "(idx-field {target} (v {content_ver}))"),
            Self::Add(a, b) => write!(f, "(+ {a} {b})"),
            Self::Sub(a, b) => write!(f, "(- {a} {b})"),
            Self::Opaque(id) => write!(f, "(idx-opaque {id})"),
        }
    }
}

/// Sub-region layout path or element interval within a grounded instance.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ViewPath {
    /// Whole resource instance.
    Whole,
    /// Structural field / variant payload projection path.
    Fields(Vec<FieldStep>),
    /// Single element `ptr'refcell(index)`.
    Element(IndexTerm),
    /// Contiguous element interval `ptr'refcell(start..end)` or `start..=end`.
    Interval {
        start: IndexTerm,
        end: IndexTerm,
        inclusive: bool,
    },
}

impl ViewPath {
    pub fn append_field(&self, step: FieldStep) -> Self {
        match self {
            Self::Whole => Self::Fields(vec![step]),
            Self::Fields(steps) => {
                // Hard Boundary 5: bound field path depth so loop fixpoints widen cleanly.
                if steps.len() >= 8 {
                    return Self::Whole;
                }
                let mut next = steps.clone();
                next.push(step);
                Self::Fields(next)
            }
            // Field inside an element/interval conservatively stays at element/interval.
            other => other.clone(),
        }
    }

    pub fn has_variant_payload(&self) -> bool {
        matches!(self, Self::Fields(steps) if steps.iter().any(|s| matches!(s, FieldStep::VariantPayload { .. })))
    }
}

impl fmt::Display for ViewPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Whole => f.write_str("(path whole)"),
            Self::Fields(steps) => {
                f.write_str("(path")?;
                for s in steps {
                    write!(f, " {s}")?;
                }
                f.write_str(")")
            }
            Self::Element(idx) => write!(f, "(path-elem {idx})"),
            Self::Interval {
                start,
                end,
                inclusive,
            } => write!(f, "(path-interval {start} {end} (inclusive {inclusive}))"),
        }
    }
}

/// Canonical two-tier extensional identity of a `MemoryView`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ViewIdentity {
    Grounded {
        instance: ResourceInstanceId,
        generation: GenId,
        path: ViewPath,
    },
    Symbolic {
        spec_fn: DeclarationId,
        receiver: Option<SymbolicArg>,
        args: Vec<SymbolicArg>,
        snapshot_ver: u64,
    },
    Union(Vec<ViewIdentity>),
    Empty,
    RootTop(MemoryRootKind),
}

impl ViewIdentity {
    /// Construct a flattened, sorted, deduplicated union.
    pub fn union(items: impl IntoIterator<Item = ViewIdentity>) -> Self {
        let mut set = BTreeSet::new();
        for item in items {
            match item {
                Self::Empty => {}
                Self::Union(inner) => {
                    for sub in inner {
                        if sub != Self::Empty {
                            set.insert(sub);
                        }
                    }
                }
                other => {
                    set.insert(other);
                }
            }
        }
        match set.len() {
            0 => Self::Empty,
            1 => set.into_iter().next().unwrap(),
            _ => Self::Union(set.into_iter().collect()),
        }
    }

    /// Top-level resource instances referenced by this view (for reverse indexing).
    pub fn root_instances(&self, out: &mut BTreeSet<ResourceInstanceId>) {
        match self {
            Self::Grounded { instance, .. } => {
                out.insert(instance.clone());
            }
            Self::Symbolic { receiver, args, .. } => {
                if let Some(inst) = receiver.as_ref().and_then(SymbolicArg::instance) {
                    out.insert(inst.clone());
                }
                for arg in args {
                    if let Some(inst) = arg.instance() {
                        out.insert(inst.clone());
                    }
                }
            }
            Self::Union(items) => {
                for item in items {
                    item.root_instances(out);
                }
            }
            Self::RootTop(kind) => {
                out.insert(ResourceInstanceId::Root(*kind));
            }
            Self::Empty => {}
        }
    }
}

impl fmt::Display for ViewIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Grounded {
                instance,
                generation,
                path,
            } => write!(f, "(grounded {instance} {generation} {path})"),
            Self::Symbolic {
                spec_fn,
                receiver,
                args,
                snapshot_ver,
            } => {
                write!(f, "(symbolic {spec_fn} (v {snapshot_ver})")?;
                if let Some(r) = receiver {
                    write!(f, " (recv {r})")?;
                }
                if !args.is_empty() {
                    f.write_str(" (args")?;
                    for a in args {
                        write!(f, " {a}")?;
                    }
                    f.write_str(")")?;
                }
                f.write_str(")")
            }
            Self::Union(items) => {
                f.write_str("(view-union")?;
                for item in items {
                    write!(f, " {item}")?;
                }
                f.write_str(")")
            }
            Self::Empty => f.write_str("(view-empty)"),
            Self::RootTop(kind) => write!(f, "(view-root {kind})"),
        }
    }
}

/// Complete analyzed memory view carrying extensional identity, cardinality,
/// and diagnostic provenance.
#[derive(Clone, Debug)]
pub struct ViewRecord {
    pub identity: ViewIdentity,
    pub cardinality: Cardinality,
    pub provenance: ViewProvenance,
}

impl ViewRecord {
    pub fn new(
        identity: ViewIdentity,
        cardinality: Cardinality,
        provenance: ViewProvenance,
    ) -> Self {
        Self {
            identity,
            cardinality,
            provenance,
        }
    }

    pub fn empty(source: SourceRange) -> Self {
        Self {
            identity: ViewIdentity::Empty,
            cardinality: Cardinality::Singleton,
            provenance: ViewProvenance::new(source, "empty_view()"),
        }
    }

    pub fn union(records: Vec<ViewRecord>, source: SourceRange) -> Self {
        let cardinality = if records.len() <= 1 {
            records
                .first()
                .map_or(Cardinality::Singleton, |r| r.cardinality)
        } else {
            Cardinality::Summary
        };
        let desc = if records.is_empty() {
            "empty_view()".to_string()
        } else {
            records
                .iter()
                .map(|r| r.provenance.description.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let identity = ViewIdentity::union(records.into_iter().map(|r| r.identity));
        Self {
            identity,
            cardinality,
            provenance: ViewProvenance::new(source, desc),
        }
    }
}

impl PartialEq for ViewRecord {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity && self.cardinality == other.cardinality
    }
}

impl Eq for ViewRecord {}

impl fmt::Display for ViewRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(view-record {} (card {}) {})",
            self.identity, self.cardinality, self.provenance
        )
    }
}

/// Scalar integer relation stored in the path fact base $\mathcal{F}$.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IntRelation {
    Eq(IndexTerm, IndexTerm),
    Ne(IndexTerm, IndexTerm),
    Lt(IndexTerm, IndexTerm),
    Le(IndexTerm, IndexTerm),
}

impl fmt::Display for IntRelation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Eq(a, b) => write!(f, "(= {a} {b})"),
            Self::Ne(a, b) => write!(f, "(!= {a} {b})"),
            Self::Lt(a, b) => write!(f, "(< {a} {b})"),
            Self::Le(a, b) => write!(f, "(<= {a} {b})"),
        }
    }
}

/// Exported view-containment summary for an opaque `spec fn` across
/// encapsulation boundaries (e.g. `Vec.at_view(i) ⊆ Vec.buffer()`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExportedViewContainment {
    pub sub_spec: DeclarationId,
    pub sup_spec: DeclarationId,
}

/// Queryable view of facts in $\mathcal{F}$ needed by the memory-view algebra.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlgebraFacts {
    pub separated_pairs: Vec<(ViewIdentity, ViewIdentity)>,
    pub int_relations: Vec<IntRelation>,
    pub view_containments: std::sync::Arc<BTreeSet<ExportedViewContainment>>,
}

impl AlgebraFacts {
    pub fn add_separated(&mut self, a: ViewIdentity, b: ViewIdentity) {
        if a == ViewIdentity::Empty || b == ViewIdentity::Empty {
            return;
        }
        let pair = if a <= b { (a, b) } else { (b, a) };
        if !self.separated_pairs.contains(&pair) {
            self.separated_pairs.push(pair);
        }
    }

    pub fn add_relation(&mut self, rel: IntRelation) {
        let rel = match rel {
            IntRelation::Eq(a, b) => IntRelation::Eq(a.simplify(), b.simplify()),
            IntRelation::Ne(a, b) => IntRelation::Ne(a.simplify(), b.simplify()),
            IntRelation::Lt(a, b) => IntRelation::Lt(a.simplify(), b.simplify()),
            IntRelation::Le(a, b) => IntRelation::Le(a.simplify(), b.simplify()),
        };
        if !self.int_relations.contains(&rel) {
            self.int_relations.push(rel);
        }
    }

    /// Must-intersection of two path fact bases at a CFG join.
    pub fn intersect(&self, other: &Self) -> Self {
        let separated_pairs = self
            .separated_pairs
            .iter()
            .filter(|pair| other.separated_pairs.contains(*pair))
            .cloned()
            .collect();
        let int_relations = self
            .int_relations
            .iter()
            .filter(|rel| other.int_relations.contains(*rel))
            .cloned()
            .collect();
        let view_containments = if std::sync::Arc::ptr_eq(
            &self.view_containments,
            &other.view_containments,
        ) {
            std::sync::Arc::clone(&self.view_containments)
        } else {
            std::sync::Arc::new(
                self.view_containments
                    .intersection(&other.view_containments)
                    .cloned()
                    .collect(),
            )
        };
        Self {
            separated_pairs,
            int_relations,
            view_containments,
        }
    }

    /// Bounded check whether `a == b`.
    pub fn prove_eq(&self, a: &IndexTerm, b: &IndexTerm) -> TriBool {
        let a = a.simplify();
        let b = b.simplify();
        if a == b {
            return TriBool::True;
        }
        if let (IndexTerm::Const(x), IndexTerm::Const(y)) = (&a, &b) {
            return if x == y {
                TriBool::True
            } else {
                TriBool::False
            };
        }
        for rel in &self.int_relations {
            match rel {
                IntRelation::Eq(x, y) if (x == &a && y == &b) || (x == &b && y == &a) => {
                    return TriBool::True;
                }
                IntRelation::Ne(x, y) if (x == &a && y == &b) || (x == &b && y == &a) => {
                    return TriBool::False;
                }
                IntRelation::Lt(x, y) if (x == &a && y == &b) || (x == &b && y == &a) => {
                    return TriBool::False;
                }
                _ => {}
            }
        }
        TriBool::Unknown
    }

    /// Bounded check whether `a != b`.
    pub fn prove_ne(&self, a: &IndexTerm, b: &IndexTerm) -> TriBool {
        self.prove_eq(a, b).not()
    }

    /// Bounded check whether `a < b`.
    pub fn prove_lt(&self, a: &IndexTerm, b: &IndexTerm) -> TriBool {
        let a = a.simplify();
        let b = b.simplify();
        if a == b {
            return TriBool::False;
        }
        if let (IndexTerm::Const(x), IndexTerm::Const(y)) = (&a, &b) {
            return if x < y { TriBool::True } else { TriBool::False };
        }
        for rel in &self.int_relations {
            match rel {
                IntRelation::Lt(x, y) if x == &a && y == &b => return TriBool::True,
                IntRelation::Lt(x, y) if x == &b && y == &a => return TriBool::False,
                IntRelation::Le(x, y) if x == &b && y == &a => return TriBool::False,
                IntRelation::Eq(x, y) if (x == &a && y == &b) || (x == &b && y == &a) => {
                    return TriBool::False;
                }
                _ => {}
            }
        }
        // Single-step transitivity: a < m && m <= b, or a <= m && m < b.
        for r1 in &self.int_relations {
            let (mid, strict1) = match r1 {
                IntRelation::Lt(x, m) if x == &a => (m, true),
                IntRelation::Le(x, m) if x == &a => (m, false),
                _ => continue,
            };
            for r2 in &self.int_relations {
                match r2 {
                    IntRelation::Lt(m, y) if m == mid && y == &b => return TriBool::True,
                    IntRelation::Le(m, y) if strict1 && m == mid && y == &b => {
                        return TriBool::True;
                    }
                    _ => {}
                }
            }
        }
        TriBool::Unknown
    }

    /// Bounded check whether `a <= b`.
    pub fn prove_le(&self, a: &IndexTerm, b: &IndexTerm) -> TriBool {
        let a = a.simplify();
        let b = b.simplify();
        if a == b {
            return TriBool::True;
        }
        if let (IndexTerm::Const(x), IndexTerm::Const(y)) = (&a, &b) {
            return if x <= y {
                TriBool::True
            } else {
                TriBool::False
            };
        }
        if self.prove_lt(&a, &b) == TriBool::True {
            return TriBool::True;
        }
        if self.prove_lt(&b, &a) == TriBool::True {
            return TriBool::False;
        }
        // Discrete integer step: `x + 1 <= y` follows from `x < y`.
        if let IndexTerm::Add(lhs, rhs) = &a {
            if **rhs == IndexTerm::Const(1) && self.prove_lt(lhs, &b) == TriBool::True {
                return TriBool::True;
            }
            if **lhs == IndexTerm::Const(1) && self.prove_lt(rhs, &b) == TriBool::True {
                return TriBool::True;
            }
        }
        // Linear rearrangement: `a <= cap - x` follows from `x + a <= cap` or `a + x <= cap`.
        if let IndexTerm::Sub(cap, x) = &b {
            let sum1 = IndexTerm::Add(x.clone(), Box::new(a.clone())).simplify();
            if self.int_relations.iter().any(|rel| {
                matches!(rel, IntRelation::Le(l, r) | IntRelation::Lt(l, r) if l == &sum1 && r == cap.as_ref())
            }) {
                return TriBool::True;
            }
            let sum2 = IndexTerm::Add(Box::new(a.clone()), x.clone()).simplify();
            if self.int_relations.iter().any(|rel| {
                matches!(rel, IntRelation::Le(l, r) | IntRelation::Lt(l, r) if l == &sum2 && r == cap.as_ref())
            }) {
                return TriBool::True;
            }
            if **x == IndexTerm::Const(1) && self.prove_lt(&a, cap) == TriBool::True {
                return TriBool::True;
            }
            if a == IndexTerm::Const(1) && self.prove_lt(x, cap) == TriBool::True {
                return TriBool::True;
            }
        }
        // Monotonicity of addition with a non-negative summand:
        // if `x + y <= b` (or `< b`) and `0 <= y`, then `x <= b` (and symmetrically for `0 <= x`).
        let is_non_negative = |t: &IndexTerm| -> bool {
            matches!(t, IndexTerm::Const(c) if *c >= 0)
                || self.int_relations.iter().any(|rel| match rel {
                    IntRelation::Le(IndexTerm::Const(c), rhs) if *c >= 0 && rhs == t => true,
                    IntRelation::Lt(IndexTerm::Const(c), rhs) if *c >= -1 && rhs == t => true,
                    _ => false,
                })
        };
        for rel in &self.int_relations {
            if let IntRelation::Le(IndexTerm::Add(x, y), rhs)
            | IntRelation::Lt(IndexTerm::Add(x, y), rhs) = rel
                && rhs == &b
            {
                if (x.as_ref() == &a && is_non_negative(y))
                    || (y.as_ref() == &a && is_non_negative(x))
                {
                    return TriBool::True;
                }
            }
        }
        for rel in &self.int_relations {
            match rel {
                IntRelation::Le(x, y) if x == &a && y == &b => return TriBool::True,
                IntRelation::Eq(x, y) if (x == &a && y == &b) || (x == &b && y == &a) => {
                    return TriBool::True;
                }
                _ => {}
            }
        }
        // Single-step transitivity: a <= m && m <= b.
        for r1 in &self.int_relations {
            let mid = match r1 {
                IntRelation::Le(x, m) | IntRelation::Lt(x, m) if x == &a => m,
                _ => continue,
            };
            for r2 in &self.int_relations {
                if let IntRelation::Le(m, y) | IntRelation::Lt(m, y) = r2
                    && m == mid
                    && y == &b
                {
                    return TriBool::True;
                }
            }
        }
        TriBool::Unknown
    }
}

/// Compute `sub ⊆ sup` under the two-tier extensional memory-view algebra.
pub fn view_subset(sub: &ViewIdentity, sup: &ViewIdentity, facts: &AlgebraFacts) -> TriBool {
    view_subset_bounded(sub, sup, facts, 0)
}

fn view_subset_bounded(
    sub: &ViewIdentity,
    sup: &ViewIdentity,
    facts: &AlgebraFacts,
    depth: usize,
) -> TriBool {
    if depth >= 16 {
        return TriBool::Unknown;
    }
    if matches!(sub, ViewIdentity::Empty) || sub == sup {
        return TriBool::True;
    }
    if matches!(sup, ViewIdentity::Empty) {
        // Empty interval is also empty; otherwise definitely not subset of Empty.
        if let ViewIdentity::Grounded {
            path:
                ViewPath::Interval {
                    start,
                    end,
                    inclusive: false,
                },
            ..
        } = sub
            && facts.prove_le(end, start) == TriBool::True
        {
            return TriBool::True;
        }
        return TriBool::False;
    }
    // Union on the left: every member must be covered by `sup`.
    if let ViewIdentity::Union(items) = sub {
        let mut all = TriBool::True;
        for item in items {
            let res = view_subset_bounded(item, sup, facts, depth + 1);
            all = all.and(res);
            if all == TriBool::False {
                return TriBool::False;
            }
        }
        return all;
    }
    // Union on the right: sufficient if any member covers `sub`.
    if let ViewIdentity::Union(items) = sup {
        let mut any = TriBool::False;
        for item in items {
            let res = view_subset_bounded(sub, item, facts, depth + 1);
            if res == TriBool::True {
                return TriBool::True;
            }
            any = any.or(res);
        }
        return any;
    }
    // Coarse root upper bound.
    if let ViewIdentity::RootTop(sup_root) = sup {
        return match sub {
            ViewIdentity::RootTop(sub_root) => {
                if sub_root == sup_root {
                    TriBool::True
                } else {
                    TriBool::False
                }
            }
            ViewIdentity::Grounded { instance, .. } => {
                let sub_root = instance.root_kind();
                if sub_root == *sup_root {
                    TriBool::True
                } else if *sup_root == MemoryRootKind::External
                    && matches!(
                        instance,
                        ResourceInstanceId::ParamPointee { .. }
                            | ResourceInstanceId::ParamOwnedHeap { .. }
                    )
                {
                    TriBool::True
                } else {
                    TriBool::False
                }
            }
            ViewIdentity::Symbolic { receiver, .. } => {
                if *sup_root == MemoryRootKind::Heap
                    && matches!(
                        receiver.as_ref().and_then(SymbolicArg::instance),
                        Some(
                            ResourceInstanceId::ParamOwnedHeap { .. }
                                | ResourceInstanceId::AllocSite { .. }
                        )
                    )
                {
                    TriBool::True
                } else if *sup_root == MemoryRootKind::External {
                    TriBool::True
                } else {
                    TriBool::Unknown
                }
            }
            ViewIdentity::Empty | ViewIdentity::Union(_) => unreachable!(),
        };
    }

    match (sub, sup) {
        (
            ViewIdentity::Grounded {
                instance: inst1,
                generation: g1,
                path: p1,
            },
            ViewIdentity::Grounded {
                instance: inst2,
                generation: g2,
                path: p2,
            },
        ) => {
            if inst1 != inst2 || g1 != g2 {
                // Distinct concrete generations or provably distinct instances cannot be subset.
                if inst1 == inst2 && g1 != g2 {
                    return TriBool::False;
                }
                if instances_provably_disjoint(inst1, inst2) {
                    return TriBool::False;
                }
                return TriBool::Unknown;
            }
            path_subset(p1, p2, facts)
        }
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
            if f1 == f2 && r1 == r2 && a1 == a2 && v1 == v2 {
                return TriBool::True;
            }
            if r1 == r2
                && v1 == v2
                && facts.view_containments.contains(&ExportedViewContainment {
                    sub_spec: *f1,
                    sup_spec: *f2,
                })
            {
                return TriBool::True;
            }
            TriBool::Unknown
        }
        _ => TriBool::Unknown,
    }
}

fn path_subset(sub: &ViewPath, sup: &ViewPath, facts: &AlgebraFacts) -> TriBool {
    if sub == sup || matches!(sup, ViewPath::Whole) {
        return TriBool::True;
    }
    match (sub, sup) {
        (ViewPath::Whole, _) => TriBool::False,
        (ViewPath::Fields(s1), ViewPath::Fields(s2)) => {
            if s1.len() >= s2.len() && s1[..s2.len()] == s2[..] {
                return TriBool::True;
            }
            // Diverging struct fields are disjoint, hence not subset.
            for (a, b) in s1.iter().zip(s2.iter()) {
                if a != b {
                    return match (a, b) {
                        (FieldStep::StructField(_), FieldStep::StructField(_)) => TriBool::False,
                        _ => TriBool::Unknown,
                    };
                }
            }
            TriBool::False
        }
        (ViewPath::Element(i), ViewPath::Element(j)) => facts.prove_eq(i, j),
        (
            ViewPath::Element(i),
            ViewPath::Interval {
                start,
                end,
                inclusive,
            },
        ) => {
            let lower = facts.prove_le(start, i);
            let upper = if *inclusive {
                facts.prove_le(i, end)
            } else {
                facts.prove_lt(i, end)
            };
            lower.and(upper)
        }
        (
            ViewPath::Interval {
                start: s1,
                end: e1,
                inclusive: inc1,
            },
            ViewPath::Interval {
                start: s2,
                end: e2,
                inclusive: inc2,
            },
        ) => {
            // Empty half-open interval is subset of any interval.
            if !inc1 && facts.prove_le(e1, s1) == TriBool::True {
                return TriBool::True;
            }
            let lower = facts.prove_le(s2, s1);
            let upper = match (*inc1, *inc2) {
                (false, false) | (true, true) | (false, true) => facts.prove_le(e1, e2),
                (true, false) => facts.prove_lt(e1, e2),
            };
            lower.and(upper)
        }
        _ => TriBool::Unknown,
    }
}

/// Extensional equality `a = b` iff `a ⊆ b ∧ b ⊆ a`.
pub fn view_eq(a: &ViewIdentity, b: &ViewIdentity, facts: &AlgebraFacts) -> TriBool {
    if a == b {
        return TriBool::True;
    }
    view_subset(a, b, facts).and(view_subset(b, a, facts))
}

/// Pairwise disjointness `a ⊥ b` (`separated(a, b)`).
///
/// Follows `docs/resource-management/memory-views.md` & Hard Boundary 4:
/// - Disjoint struct fields: `True`.
/// - Union fields: `Unknown` (never assumed disjoint).
/// - Two distinct `*T` parameters (`ParamPointee(p1)` vs `ParamPointee(p2)`):
///   `Unknown` unless explicitly proven via `separated` in `facts`.
/// - Callee-local stack slots vs external pointers/statics/other locals: `True`.
/// - Monotonicity: if `A' ⊆ A`, `B' ⊆ B`, and `A ⊥ B` is in `facts`, then `A' ⊥ B'`.
pub fn view_separated(a: &ViewIdentity, b: &ViewIdentity, facts: &AlgebraFacts) -> TriBool {
    view_separated_bounded(a, b, facts, 0)
}

fn view_separated_bounded(
    a: &ViewIdentity,
    b: &ViewIdentity,
    facts: &AlgebraFacts,
    depth: usize,
) -> TriBool {
    if depth >= 16 {
        return TriBool::Unknown;
    }
    if matches!(a, ViewIdentity::Empty) || matches!(b, ViewIdentity::Empty) {
        return TriBool::True;
    }
    if let ViewIdentity::Union(items) = a {
        let mut all = TriBool::True;
        for item in items {
            all = all.and(view_separated_bounded(item, b, facts, depth + 1));
            if all == TriBool::False {
                return TriBool::False;
            }
        }
        return all;
    }
    if let ViewIdentity::Union(items) = b {
        let mut all = TriBool::True;
        for item in items {
            all = all.and(view_separated_bounded(a, item, facts, depth + 1));
            if all == TriBool::False {
                return TriBool::False;
            }
        }
        return all;
    }

    // Check explicit separated facts with subset monotonicity.
    for (x, y) in &facts.separated_pairs {
        let direct = view_subset_bounded(a, x, facts, depth + 1).and(view_subset_bounded(
            b,
            y,
            facts,
            depth + 1,
        ));
        if direct == TriBool::True {
            return TriBool::True;
        }
        let swapped = view_subset_bounded(a, y, facts, depth + 1).and(view_subset_bounded(
            b,
            x,
            facts,
            depth + 1,
        ));
        if swapped == TriBool::True {
            return TriBool::True;
        }
    }

    match (a, b) {
        (
            ViewIdentity::Grounded {
                instance: inst1,
                generation: g1,
                path: p1,
            },
            ViewIdentity::Grounded {
                instance: inst2,
                generation: g2,
                path: p2,
            },
        ) => {
            if inst1 != inst2 {
                if instances_provably_disjoint(inst1, inst2) {
                    return TriBool::True;
                }
                return TriBool::Unknown;
            }
            if g1 != g2 {
                // Distinct lifetime generations of the same allocation cannot overlap in time.
                return TriBool::True;
            }
            path_separated(p1, p2, facts)
        }
        (ViewIdentity::RootTop(r1), ViewIdentity::RootTop(r2)) => {
            if roots_provably_disjoint(*r1, *r2) {
                TriBool::True
            } else if r1 == r2 {
                TriBool::False
            } else {
                TriBool::Unknown
            }
        }
        (ViewIdentity::Grounded { instance, .. }, ViewIdentity::RootTop(r))
        | (ViewIdentity::RootTop(r), ViewIdentity::Grounded { instance, .. }) => {
            if roots_provably_disjoint(instance.root_kind(), *r) {
                TriBool::True
            } else {
                TriBool::Unknown
            }
        }
        _ => {
            if a == b {
                TriBool::False
            } else {
                TriBool::Unknown
            }
        }
    }
}

fn roots_provably_disjoint(a: MemoryRootKind, b: MemoryRootKind) -> bool {
    use MemoryRootKind::*;
    if a == b || a == External || b == External {
        return false;
    }
    // Constant, Heap, Local, Global, and Tls are disjoint storage classes.
    matches!(
        (a, b),
        (Constant, Heap | Local | Global | Tls)
            | (Heap, Constant | Local | Global | Tls)
            | (Local, Constant | Heap | Global | Tls)
            | (Global, Constant | Heap | Local | Tls)
            | (Tls, Constant | Heap | Local | Global)
    )
}

/// Returns `true` ONLY when two `ResourceInstanceId`s are guaranteed by storage
/// semantics never to alias (never returns `true` for two `*T` parameters!).
pub fn instances_provably_disjoint(a: &ResourceInstanceId, b: &ResourceInstanceId) -> bool {
    use ResourceInstanceId::*;
    if a == b {
        return false;
    }
    match (a, b) {
        // Distinct stack slots in the current frame never alias.
        (LocalSlot(x), LocalSlot(y)) => x != y,
        (ParamSlot(x), ParamSlot(y)) => x != y,
        (LocalSlot(_), ParamSlot(_)) | (ParamSlot(_), LocalSlot(_)) => true,
        // A fresh local stack slot or parameter slot in this frame cannot alias
        // any caller-supplied pointer pointee, static, constant, or heap allocation.
        (
            LocalSlot(_) | ParamSlot(_),
            ParamPointee { .. }
            | ParamOwnedHeap { .. }
            | AllocSite { .. }
            | StaticSlot(_)
            | ConstSlot(_),
        )
        | (
            ParamPointee { .. }
            | ParamOwnedHeap { .. }
            | AllocSite { .. }
            | StaticSlot(_)
            | ConstSlot(_),
            LocalSlot(_) | ParamSlot(_),
        ) => true,
        // Distinct static or constant declarations never alias each other.
        (StaticSlot(x), StaticSlot(y)) => x != y,
        (ConstSlot(x), ConstSlot(y)) => x != y,
        (StaticSlot(_), ConstSlot(_)) | (ConstSlot(_), StaticSlot(_)) => true,
        // Fresh `Current` heap allocation cannot alias prior allocations, statics,
        // constants, or caller parameters.
        (
            AllocSite {
                recency: Recency::Current,
                ..
            },
            other,
        )
        | (
            other,
            AllocSite {
                recency: Recency::Current,
                ..
            },
        ) => !matches!(other, Root(MemoryRootKind::Heap | MemoryRootKind::External)),
        // Distinct heap alloc sites (even history) do not alias statics/constants.
        (AllocSite { .. } | ParamOwnedHeap { .. }, StaticSlot(_) | ConstSlot(_))
        | (StaticSlot(_) | ConstSlot(_), AllocSite { .. } | ParamOwnedHeap { .. }) => true,
        // Hard Boundary 4: NEVER assume two `*T` parameter pointees are disjoint!
        (ParamPointee { .. }, ParamPointee { .. }) => false,
        _ => false,
    }
}

fn path_separated(a: &ViewPath, b: &ViewPath, facts: &AlgebraFacts) -> TriBool {
    match (a, b) {
        (ViewPath::Whole, _) | (_, ViewPath::Whole) => TriBool::False,
        (ViewPath::Fields(f1), ViewPath::Fields(f2)) => {
            for (s1, s2) in f1.iter().zip(f2.iter()) {
                if s1 != s2 {
                    return match (s1, s2) {
                        // Distinct non-overlapping struct/tuple fields are separated.
                        (FieldStep::StructField(_), FieldStep::StructField(_)) => TriBool::True,
                        // Distinct enum variants cannot simultaneously occupy the same slot.
                        (
                            FieldStep::VariantPayload {
                                variant: v1,
                                field: fi1,
                            },
                            FieldStep::VariantPayload {
                                variant: v2,
                                field: fi2,
                            },
                        ) => {
                            if v1 != v2 || fi1 != fi2 {
                                TriBool::True
                            } else {
                                TriBool::False
                            }
                        }
                        // Union fields may overlap!
                        (FieldStep::UnionField(_), _) | (_, FieldStep::UnionField(_)) => {
                            TriBool::Unknown
                        }
                        _ => TriBool::Unknown,
                    };
                }
            }
            // One is a prefix of the other -> overlapping!
            TriBool::False
        }
        (ViewPath::Element(i), ViewPath::Element(j)) => facts.prove_ne(i, j),
        (
            ViewPath::Element(i),
            ViewPath::Interval {
                start,
                end,
                inclusive,
            },
        )
        | (
            ViewPath::Interval {
                start,
                end,
                inclusive,
            },
            ViewPath::Element(i),
        ) => {
            if !inclusive && facts.prove_le(end, start) == TriBool::True {
                return TriBool::True;
            }
            let before = facts.prove_lt(i, start);
            let after = if *inclusive {
                facts.prove_lt(end, i)
            } else {
                facts.prove_le(end, i)
            };
            if before == TriBool::True || after == TriBool::True {
                return TriBool::True;
            }
            let in_lower = facts.prove_le(start, i);
            let in_upper = if *inclusive {
                facts.prove_le(i, end)
            } else {
                facts.prove_lt(i, end)
            };
            if in_lower == TriBool::True && in_upper == TriBool::True {
                return TriBool::False;
            }
            TriBool::Unknown
        }
        (
            ViewPath::Interval {
                start: s1,
                end: e1,
                inclusive: inc1,
            },
            ViewPath::Interval {
                start: s2,
                end: e2,
                inclusive: inc2,
            },
        ) => {
            if (!inc1 && facts.prove_le(e1, s1) == TriBool::True)
                || (!inc2 && facts.prove_le(e2, s2) == TriBool::True)
            {
                return TriBool::True;
            }
            let left_of = if *inc1 {
                facts.prove_lt(e1, s2)
            } else {
                facts.prove_le(e1, s2)
            };
            let right_of = if *inc2 {
                facts.prove_lt(e2, s1)
            } else {
                facts.prove_le(e2, s1)
            };
            if left_of == TriBool::True || right_of == TriBool::True {
                return TriBool::True;
            }
            TriBool::Unknown
        }
        _ => TriBool::Unknown,
    }
}
