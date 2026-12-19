//! HO-DOSL: Higher-Order Decidable Outcome Separation Logic Projection on NIR
//! (`docs/proposal/0012-ho-dosl-nir-verification.md`).
//!
//! Unifies four orthogonal polynomial-time decidable verification cores on top of
//! the double-graph ($G_R / G_D$) resource verifier:
//! 1. **Unified `MemoryView` Lattice Algebra** (`ViewTerm`, `ViewRelationSolver`):
//!    single relation closure over `sub_view(a, b)` ($a \subseteq b$) and
//!    `separated(a, b)` ($a \perp b$) with downward monotonicity
//!    ($a \subseteq a' \land b \subseteq b' \land a' \perp b' \Rightarrow a \perp b$)
//!    and the `.immortal` origin root lattice (`.constant ⊆ .immortal`,
//!    `.global ⊆ .immortal`).
//! 2. **Discrete Capability Lattice** (`CapKind`, `CapStore`):
//!    unifies `ghost.mutability` (`Writable ⊑ ReadOnly`) and `ghost.alignment`
//!    (`Align(M) ⊑ Align(N)` for $M \ge N$) with downward inheritance along
//!    `sub_view` — intentionally without fractional arithmetic so Flurry's
//!    sequential mutable aliasing on `*T` is preserved.
//! 3. **Higher-Order `CallSpec` Polymorphism** (`CallMode`, `CallSpec`,
//!    `check_sub_contract`): unifies `repeatable`, `nonescaping_args`, refined
//!    callback parameters/fields, and `'call_outcomes` / `'call_view`
//!    instantiation with zero runtime ABI or PTC impact.
//! 4. **1-to-1 Embedding into IIR `verified` OSL + Fractional Permissions**:
//!    every `ViewTerm`, `CapFact`, and `CallSpec` maps cleanly to OSL heap
//!    assertions and multi-outcome triples.

use body_ir::MemoryRootKind;
use fcu::DeclId;
use rustc_hash::FxHashSet;
use smallvec::SmallVec;

/// Bit flags stored in `Fcu::field_call_contracts` for refined callback fields.
pub const FIELD_CALL_REPEATABLE: u8 = 1 << 0;

pub const FIELD_CALL_NONESCAPING: u8 = 1 << 1;

pub const FIELD_CALL_IMMORTAL_REACH: u8 = 1 << 2;

pub const FIELD_CALL_RETURNS_ONLY: u8 = 1 << 3;

/// Normalized storage identity referenced by a [`ViewTerm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ViewSlot {
    Param(u32),
    EnvParam(u32),
    Local(u32),
    Temporary(u32),
    GlobalStatic(u32),
    HeapAlloc(u32),
}

/// Unified `MemoryView` lattice term (Core 1 of HO-DOSL).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ViewTerm {
    /// Bottom view `∅` (`empty_view()`).
    #[default]
    Empty,
    /// Coarse origin root upper bound (`.constant`, `.global`, `.immortal`, `.tls`, `.heap`, `.local`, `.external`).
    Root(MemoryRootKind),
    /// Concrete storage cell (`place'cell`) with optional structural field path.
    Cell {
        slot: ViewSlot,
        path: SmallVec<[u32; 4]>,
    },
    /// Pointed allocation / element range (`ptr'refcell`) with optional structural path.
    RefCell {
        slot: ViewSlot,
        path: SmallVec<[u32; 4]>,
    },
    /// External dependency set carried by a value (`x'reach`), excluding `x`'s own storage slot.
    Reach(ViewSlot),
    /// Symbolic view across an encapsulation or trait boundary (`spec_fn(recv, args...)`).
    Abstract {
        spec_fn: DeclId,
        recv: ViewSlot,
        args: SmallVec<[ViewSlot; 2]>,
    },
    /// Higher-order return view projection (`f(args...)'call_view`).
    CallView {
        callee: ViewSlot,
        args: Vec<ViewTerm>,
    },
    /// Canonical finite union `v1 ∪ v2 ∪ ...` (flattened, deduplicated, sorted, no `Empty`).
    Union(Vec<ViewTerm>),
}

impl ViewTerm {
    #[inline]
    pub fn param(slot: u32) -> Self {
        Self::Reach(ViewSlot::Param(slot))
    }

    #[inline]
    pub fn env_param(slot: u32) -> Self {
        Self::Reach(ViewSlot::EnvParam(slot))
    }

    #[inline]
    pub fn cell(slot: ViewSlot, path: SmallVec<[u32; 4]>) -> Self {
        Self::Cell { slot, path }
    }

    #[inline]
    pub fn refcell(slot: ViewSlot, path: SmallVec<[u32; 4]>) -> Self {
        Self::RefCell { slot, path }
    }

    /// Construct a canonicalized union of `ViewTerm`s.
    pub fn union(terms: impl IntoIterator<Item = ViewTerm>) -> Self {
        let mut flat = Vec::new();
        for term in terms {
            match term {
                ViewTerm::Empty => {}
                ViewTerm::Union(inner) => flat.extend(inner),
                other => flat.push(other),
            }
        }
        flat.sort();
        flat.dedup();
        match flat.len() {
            0 => ViewTerm::Empty,
            1 => flat.pop().unwrap(),
            _ => ViewTerm::Union(flat),
        }
    }

    /// Extract the underlying `ViewSlot` if this term is rooted at a single slot.
    pub fn base_slot(&self) -> Option<ViewSlot> {
        match self {
            Self::Cell { slot, .. }
            | Self::RefCell { slot, .. }
            | Self::Reach(slot)
            | Self::Abstract { recv: slot, .. } => Some(*slot),
            _ => None,
        }
    }

    /// Extract the structural field path for `Cell` / `RefCell` terms.
    pub fn field_path(&self) -> Option<&[u32]> {
        match self {
            Self::Cell { path, .. } | Self::RefCell { path, .. } => Some(path.as_slice()),
            _ => None,
        }
    }

    /// Substitute `ViewSlot::Param(i)` references with caller argument views.
    pub fn substitute_params(&self, arg_views: &[ViewTerm]) -> ViewTerm {
        match self {
            Self::Empty | Self::Root(_) => self.clone(),
            Self::Reach(ViewSlot::Param(i)) => arg_views
                .get(*i as usize)
                .cloned()
                .unwrap_or(ViewTerm::Empty),
            Self::Cell {
                slot: ViewSlot::Param(i),
                path,
            }
            | Self::RefCell {
                slot: ViewSlot::Param(i),
                path,
            } => {
                if let Some(arg) = arg_views.get(*i as usize) {
                    if path.is_empty() {
                        arg.clone()
                    } else {
                        match arg {
                            ViewTerm::Cell {
                                slot,
                                path: base_path,
                            } => {
                                let mut full = base_path.clone();
                                full.extend_from_slice(path);
                                ViewTerm::Cell {
                                    slot: *slot,
                                    path: full,
                                }
                            }
                            ViewTerm::RefCell {
                                slot,
                                path: base_path,
                            } => {
                                let mut full = base_path.clone();
                                full.extend_from_slice(path);
                                ViewTerm::RefCell {
                                    slot: *slot,
                                    path: full,
                                }
                            }
                            other => other.clone(),
                        }
                    }
                } else {
                    ViewTerm::Empty
                }
            }
            Self::Union(items) => {
                ViewTerm::union(items.iter().map(|v| v.substitute_params(arg_views)))
            }
            Self::CallView { callee, args } => ViewTerm::CallView {
                callee: *callee,
                args: args
                    .iter()
                    .map(|a| a.substitute_params(arg_views))
                    .collect(),
            },
            _ => self.clone(),
        }
    }
}

/// Canonical unordered pair key for symmetric `separated(a, b)`.
fn canonical_pair(a: ViewTerm, b: ViewTerm) -> (ViewTerm, ViewTerm) {
    if a <= b { (a, b) } else { (b, a) }
}

/// Unified polynomial-time relation closure solver over `sub_view` (`⊆`) and
/// `separated` (`⊥`), including the `.immortal` origin root lattice and
/// downward monotonicity.
#[derive(Clone, Debug, Default)]
pub struct ViewRelationSolver {
    sub_edges: FxHashSet<(ViewTerm, ViewTerm)>,
    sep_pairs: FxHashSet<(ViewTerm, ViewTerm)>,
}

impl ViewRelationSolver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an assumed containment relation `sub ⊆ sup`.
    pub fn add_sub_view(&mut self, sub: ViewTerm, sup: ViewTerm) {
        if sub == sup || matches!(sub, ViewTerm::Empty) {
            return;
        }
        self.sub_edges.insert((sub, sup));
    }

    /// Record an assumed separation relation `a ⊥ b` (symmetric).
    pub fn add_separated(&mut self, a: ViewTerm, b: ViewTerm) {
        if a == b || matches!(a, ViewTerm::Empty) || matches!(b, ViewTerm::Empty) {
            return;
        }
        self.sep_pairs.insert(canonical_pair(a, b));
    }

    /// Built-in root lattice containment (`a ⊆ b`).
    #[inline]
    pub fn root_sub_view(sub: MemoryRootKind, sup: MemoryRootKind) -> bool {
        if sub == sup {
            return true;
        }
        matches!(
            (sub, sup),
            (
                MemoryRootKind::Constant | MemoryRootKind::Global,
                MemoryRootKind::Immortal
            )
        )
    }

    /// Compute the upward closure `U(v) = { w | v ⊆ w }` in polynomial time
    /// over the finite `sub_edges` graph, built-in root lattice, and path prefixes.
    pub fn upward_closure(&self, start: &ViewTerm) -> Vec<ViewTerm> {
        let mut work = vec![start.clone()];
        let mut seen: FxHashSet<ViewTerm> = FxHashSet::default();
        let mut out = Vec::new();
        while let Some(cur) = work.pop() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            out.push(cur.clone());

            // 1. Structural prefix / root upward steps.
            match &cur {
                ViewTerm::Root(MemoryRootKind::Constant | MemoryRootKind::Global) => {
                    work.push(ViewTerm::Root(MemoryRootKind::Immortal));
                }
                ViewTerm::Cell { slot, path } => {
                    if !path.is_empty() {
                        let mut parent = path.clone();
                        parent.pop();
                        work.push(ViewTerm::Cell {
                            slot: *slot,
                            path: parent,
                        });
                    } else {
                        // A bare slot cell is contained in its reach / root class.
                        work.push(ViewTerm::Reach(*slot));
                    }
                    if matches!(slot, ViewSlot::GlobalStatic(_)) {
                        work.push(ViewTerm::Root(MemoryRootKind::Global));
                    }
                }
                ViewTerm::RefCell { slot, path } => {
                    if !path.is_empty() {
                        let mut parent = path.clone();
                        parent.pop();
                        work.push(ViewTerm::RefCell {
                            slot: *slot,
                            path: parent,
                        });
                    } else {
                        work.push(ViewTerm::Reach(*slot));
                    }
                    if matches!(slot, ViewSlot::GlobalStatic(_)) {
                        work.push(ViewTerm::Root(MemoryRootKind::Global));
                    }
                }
                ViewTerm::Reach(slot) => {
                    if matches!(slot, ViewSlot::GlobalStatic(_)) {
                        work.push(ViewTerm::Root(MemoryRootKind::Global));
                    }
                    // Parameter reach and refcell views share the same root identity
                    // when an assumption was written on either form.
                    work.push(ViewTerm::RefCell {
                        slot: *slot,
                        path: SmallVec::new(),
                    });
                }
                _ => {}
            }

            // 2. Explicit assumed `sub_view` edges.
            for (lhs, rhs) in &self.sub_edges {
                if lhs == &cur {
                    work.push(rhs.clone());
                }
            }
        }
        out
    }

    /// Decide whether `sub ⊆ sup` is provable from the lattice laws and
    /// assumed `sub_view` facts.
    pub fn entails_sub_view(&self, sub: &ViewTerm, sup: &ViewTerm) -> bool {
        if matches!(sub, ViewTerm::Empty) || sub == sup {
            return true;
        }
        if let ViewTerm::Union(items) = sub {
            return items.iter().all(|item| self.entails_sub_view(item, sup));
        }
        if let ViewTerm::Union(items) = sup {
            if items.iter().any(|item| self.entails_sub_view(sub, item)) {
                return true;
            }
        }
        if let (ViewTerm::Root(a), ViewTerm::Root(b)) = (sub, sup) {
            return Self::root_sub_view(*a, *b);
        }
        let up = self.upward_closure(sub);
        if up.contains(sup) {
            return true;
        }
        // If `sup` is `Reach(slot)`, also accept hitting `RefCell { slot, path: [] }` in `up`
        // (and vice versa for root-level parameter equivalence).
        if let ViewTerm::Reach(slot) = sup {
            if up.contains(&ViewTerm::RefCell {
                slot: *slot,
                path: SmallVec::new(),
            }) {
                return true;
            }
        }
        false
    }

    /// Shorthand for `sub_view(v, .immortal)` (`reach_static`).
    #[inline]
    pub fn entails_immortal(&self, view: &ViewTerm) -> bool {
        self.entails_sub_view(view, &ViewTerm::Root(MemoryRootKind::Immortal))
    }

    /// Structural disjointness between two grounded terms without needing
    /// explicit `separated` assumptions.
    fn structurally_disjoint(a: &ViewTerm, b: &ViewTerm) -> bool {
        // Diverging field paths under the same base slot.
        if let (Some(sa), Some(pa), Some(sb), Some(pb)) =
            (a.base_slot(), a.field_path(), b.base_slot(), b.field_path())
            && sa == sb
            && pa.iter().zip(pb.iter()).any(|(fa, fb)| fa != fb)
        {
            return true;
        }
        match (a.base_slot(), b.base_slot()) {
            (Some(ViewSlot::Local(x)), Some(ViewSlot::Local(y))) if x != y => true,
            (Some(ViewSlot::Temporary(x)), Some(ViewSlot::Temporary(y))) if x != y => true,
            (Some(ViewSlot::Local(_)), Some(ViewSlot::Temporary(_)))
            | (Some(ViewSlot::Temporary(_)), Some(ViewSlot::Local(_))) => true,
            (Some(ViewSlot::GlobalStatic(x)), Some(ViewSlot::GlobalStatic(y))) if x != y => true,
            (
                Some(ViewSlot::Local(_) | ViewSlot::Temporary(_)),
                Some(ViewSlot::Param(_) | ViewSlot::EnvParam(_) | ViewSlot::GlobalStatic(_)),
            )
            | (
                Some(ViewSlot::Param(_) | ViewSlot::EnvParam(_) | ViewSlot::GlobalStatic(_)),
                Some(ViewSlot::Local(_) | ViewSlot::Temporary(_)),
            ) => true,
            (Some(ViewSlot::Local(_) | ViewSlot::Temporary(_)), None)
                if matches!(
                    b,
                    ViewTerm::Root(
                        MemoryRootKind::Constant
                            | MemoryRootKind::Global
                            | MemoryRootKind::Immortal
                    )
                ) =>
            {
                true
            }
            (None, Some(ViewSlot::Local(_) | ViewSlot::Temporary(_)))
                if matches!(
                    a,
                    ViewTerm::Root(
                        MemoryRootKind::Constant
                            | MemoryRootKind::Global
                            | MemoryRootKind::Immortal
                    )
                ) =>
            {
                true
            }
            _ => false,
        }
    }

    /// Decide whether `a ⊥ b` (`separated(a, b)`) is provable via symmetry,
    /// empty-view laws, structural disjointness, and downward monotonicity
    /// (`a ⊆ a' ∧ b ⊆ b' ∧ a' ⊥ b' ⇒ a ⊥ b`).
    pub fn entails_separated(&self, a: &ViewTerm, b: &ViewTerm) -> bool {
        if matches!(a, ViewTerm::Empty) || matches!(b, ViewTerm::Empty) {
            return true;
        }
        if let ViewTerm::Union(items) = a {
            return items.iter().all(|item| self.entails_separated(item, b));
        }
        if let ViewTerm::Union(items) = b {
            return items.iter().all(|item| self.entails_separated(a, item));
        }
        if Self::structurally_disjoint(a, b) {
            return true;
        }
        let up_a = self.upward_closure(a);
        let up_b = self.upward_closure(b);
        for aa in &up_a {
            for bb in &up_b {
                if aa == bb {
                    continue;
                }
                if self
                    .sep_pairs
                    .contains(&canonical_pair(aa.clone(), bb.clone()))
                    || Self::structurally_disjoint(aa, bb)
                {
                    return true;
                }
            }
        }
        false
    }
}

/// Core 2: Discrete Capability Lattice (`CapFact(ViewTerm, CapKind)`).
///
/// No fractional rational arithmetic `π ∈ (0, 1]` is introduced in NIR `safe`,
/// preserving Flurry's sequential mutable aliasing on `*T`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CapKind {
    ReadOnly,
    Writable,
    Align(u32),
}

impl CapKind {
    /// Capability lattice entailment (`self ⊑ required`).
    #[inline]
    pub const fn entails(self, required: Self) -> bool {
        match (self, required) {
            (Self::Writable, Self::Writable | Self::ReadOnly) => true,
            (Self::ReadOnly, Self::ReadOnly) => true,
            (Self::Align(actual), Self::Align(req)) => {
                actual >= req && actual.is_power_of_two() && req.is_power_of_two()
            }
            _ => false,
        }
    }
}

/// Store of capability facts `CapFact(view, cap)` with downward inheritance
/// along `sub_view`.
#[derive(Clone, Debug, Default)]
pub struct CapStore {
    facts: Vec<(ViewTerm, CapKind)>,
}

impl CapStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, view: ViewTerm, cap: CapKind) {
        let entry = (view, cap);
        if !self.facts.contains(&entry) {
            self.facts.push(entry);
        }
    }

    /// Check whether `view` holds capability `required` directly or by
    /// downward inheritance from any `sup_view` with `sub_view(view, sup_view)`.
    pub fn entails(&self, rel: &ViewRelationSolver, view: &ViewTerm, required: CapKind) -> bool {
        self.facts.iter().any(
            |(sup, cap)| // Containment alone says nothing about the start address of a
            // subrange. A shifted pointer needs independent alignment evidence.
            cap.entails(required) && match required {
                CapKind::Align(_) => view == sup,
                _ => rel.entails_sub_view(view, sup),
            },
        )
    }

    /// Returns `true` iff `view` is explicitly restricted to `ReadOnly` (directly
    /// or via an enclosing `sub_view`) and does NOT have a `Writable` capability.
    pub fn is_read_only(&self, rel: &ViewRelationSolver, view: &ViewTerm) -> bool {
        let has_ro = self
            .facts
            .iter()
            .any(|(sup, cap)| *cap == CapKind::ReadOnly && rel.entails_sub_view(view, sup));
        has_ro && !self.entails(rel, view, CapKind::Writable)
    }
}

/// Core 3: Callable invocation mode (`CallSpec.mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum CallMode {
    #[default]
    Once,
    Repeatable,
}

/// Normalized memory effect item carried inside a [`CallSpec`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CallEffectItem {
    Read(ViewTerm),
    Write(ViewTerm),
    Kill(ViewTerm),
    Connect { src: ViewTerm, dst: ViewTerm },
    System,
}

impl CallEffectItem {
    pub fn substitute_params(&self, arg_views: &[ViewTerm]) -> Self {
        match self {
            Self::Read(v) => Self::Read(v.substitute_params(arg_views)),
            Self::Write(v) => Self::Write(v.substitute_params(arg_views)),
            Self::Kill(v) => Self::Kill(v.substitute_params(arg_views)),
            Self::Connect { src, dst } => Self::Connect {
                src: src.substitute_params(arg_views),
                dst: dst.substitute_params(arg_views),
            },
            Self::System => Self::System,
        }
    }
}

/// Unified higher-order callable verification summary (zero runtime ABI / PTC impact).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallSpec {
    pub mode: CallMode,
    pub nonescaping_args: bool,
    pub returns_only: bool,
    pub immortal_reach: bool,
    pub required_caps: SmallVec<[(u32, CapKind); 4]>,
    pub outcomes: Vec<CallEffectItem>,
    pub ret_view: ViewTerm,
    /// `true` when derived from a known closure/function body or explicit spec;
    /// `false` when representing an opaque unknown callback.
    pub is_known: bool,
}

impl CallSpec {
    pub fn pure_repeatable() -> Self {
        Self {
            mode: CallMode::Repeatable,
            nonescaping_args: true,
            returns_only: true,
            immortal_reach: true,
            required_caps: SmallVec::new(),
            outcomes: Vec::new(),
            ret_view: ViewTerm::Empty,
            is_known: true,
        }
    }

    pub fn opaque_default() -> Self {
        Self {
            mode: CallMode::Once,
            nonescaping_args: false,
            returns_only: false,
            immortal_reach: false,
            required_caps: SmallVec::new(),
            outcomes: vec![
                CallEffectItem::Read(ViewTerm::Root(MemoryRootKind::External)),
                CallEffectItem::Write(ViewTerm::Root(MemoryRootKind::External)),
                CallEffectItem::Kill(ViewTerm::Root(MemoryRootKind::External)),
                CallEffectItem::System,
            ],
            ret_view: ViewTerm::Root(MemoryRootKind::External),
            is_known: false,
        }
    }

    /// Instantiate `f(args...)'call_outcomes` and `f(args...)'call_view` at a
    /// concrete HOF call site by substituting parameter slots with argument views.
    pub fn instantiate(&self, arg_views: &[ViewTerm]) -> (Vec<CallEffectItem>, ViewTerm) {
        let outcomes = self
            .outcomes
            .iter()
            .map(|e| e.substitute_params(arg_views))
            .filter(|e| {
                !matches!(
                    e,
                    CallEffectItem::Read(ViewTerm::Empty)
                        | CallEffectItem::Write(ViewTerm::Empty)
                        | CallEffectItem::Kill(ViewTerm::Empty)
                        | CallEffectItem::Connect {
                            src: ViewTerm::Empty,
                            ..
                        }
                )
            })
            .collect();
        let ret_view = self.ret_view.substitute_params(arg_views);
        (outcomes, ret_view)
    }
}

/// Specific reason why `actual_spec ⊑ required_spec` failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubContractViolation {
    NotRepeatable,
    ArgMayEscape,
    NotImmortalReach,
    ReturnViewTooWide,
    EffectExceedsBound,
}

/// Unified sub-contract check `actual ⊑ required`.
///
/// Unifies `repeatable(f)`, `nonescaping_args(f)`, `reach_static(f)`, and
/// refined callback parameters/fields under one rule.
pub fn check_sub_contract(
    actual: &CallSpec,
    required: &CallSpec,
    rel: &ViewRelationSolver,
) -> Result<(), SubContractViolation> {
    if required.mode == CallMode::Repeatable && actual.mode != CallMode::Repeatable {
        return Err(SubContractViolation::NotRepeatable);
    }
    if (required.nonescaping_args && !actual.nonescaping_args)
        || (required.returns_only && !(actual.returns_only || actual.nonescaping_args))
    {
        return Err(SubContractViolation::ArgMayEscape);
    }
    if required.immortal_reach && !actual.immortal_reach {
        return Err(SubContractViolation::NotImmortalReach);
    }
    if required.is_known && !rel.entails_sub_view(&actual.ret_view, &required.ret_view) {
        return Err(SubContractViolation::ReturnViewTooWide);
    }
    if required.is_known {
        for eff in &actual.outcomes {
            let covered = required
                .outcomes
                .iter()
                .any(|req_eff| match (eff, req_eff) {
                    (CallEffectItem::System, CallEffectItem::System) => true,
                    (CallEffectItem::Read(a), CallEffectItem::Read(b))
                    | (CallEffectItem::Write(a), CallEffectItem::Write(b))
                    | (CallEffectItem::Kill(a), CallEffectItem::Kill(b)) => {
                        rel.entails_sub_view(a, b)
                    }
                    (
                        CallEffectItem::Connect { src: s1, dst: d1 },
                        CallEffectItem::Connect { src: s2, dst: d2 },
                    ) => rel.entails_sub_view(s1, s2) && rel.entails_sub_view(d1, d2),
                    _ => false,
                });
            if !covered {
                return Err(SubContractViolation::EffectExceedsBound);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_view_transitivity_and_immortal_root_lattice() {
        let mut solver = ViewRelationSolver::new();
        let a = ViewTerm::param(0);
        let b = ViewTerm::param(1);
        let c = ViewTerm::param(2);
        solver.add_sub_view(a.clone(), b.clone());
        solver.add_sub_view(b.clone(), c.clone());
        solver.add_sub_view(c.clone(), ViewTerm::Root(MemoryRootKind::Global));

        assert!(solver.entails_sub_view(&a, &c));
        assert!(solver.entails_immortal(&a));
        assert!(solver.entails_immortal(&ViewTerm::Root(MemoryRootKind::Constant)));
        assert!(solver.entails_immortal(&ViewTerm::Root(MemoryRootKind::Global)));
        assert!(!solver.entails_immortal(&ViewTerm::Root(MemoryRootKind::Local)));
        assert!(!solver.entails_immortal(&ViewTerm::Root(MemoryRootKind::Heap)));
        assert!(!solver.entails_immortal(&ViewTerm::Root(MemoryRootKind::External)));
    }

    #[test]
    fn sub_view_cycle_never_fabricates_immortal_or_unrelated_containment() {
        let mut solver = ViewRelationSolver::new();
        let a = ViewTerm::param(0);
        let b = ViewTerm::param(1);
        let c = ViewTerm::param(2);
        solver.add_sub_view(a.clone(), b.clone());
        solver.add_sub_view(b.clone(), a.clone());

        assert!(solver.entails_sub_view(&a, &b));
        assert!(solver.entails_sub_view(&b, &a));
        assert!(!solver.entails_immortal(&a));
        assert!(!solver.entails_sub_view(&a, &c));
    }

    #[test]
    fn separated_downward_monotonicity_along_sub_view() {
        let mut solver = ViewRelationSolver::new();
        let a = ViewTerm::param(0);
        let b = ViewTerm::param(1);
        let c = ViewTerm::param(2);
        let d = ViewTerm::param(3);
        solver.add_sub_view(a.clone(), b.clone());
        solver.add_sub_view(c.clone(), d.clone());
        solver.add_separated(b.clone(), d.clone());

        assert!(solver.entails_separated(&a, &c));
        assert!(solver.entails_separated(&c, &a));
        assert!(solver.entails_separated(&a, &d));
        assert!(!solver.entails_separated(&a, &b));
        assert!(solver.entails_separated(&ViewTerm::Empty, &b));
    }

    #[test]
    fn capability_lattice_and_downward_inheritance_along_sub_view() {
        let mut solver = ViewRelationSolver::new();
        let mut caps = CapStore::new();
        let sub = ViewTerm::param(0);
        let sup = ViewTerm::param(1);
        let other = ViewTerm::param(2);

        solver.add_sub_view(sub.clone(), sup.clone());
        caps.add(sup.clone(), CapKind::Writable);
        caps.add(sup.clone(), CapKind::Align(16));
        caps.add(other.clone(), CapKind::ReadOnly);

        // Writable ⊑ ReadOnly and inherited downward along sub_view.
        assert!(caps.entails(&solver, &sub, CapKind::Writable));
        assert!(caps.entails(&solver, &sub, CapKind::ReadOnly));
        assert!(!caps.entails(&solver, &sub, CapKind::Align(8)));
        assert!(caps.entails(&solver, &sup, CapKind::Align(8)));
        assert!(!caps.entails(&solver, &sub, CapKind::Align(16)));
        assert!(!caps.entails(&solver, &sub, CapKind::Align(32)));
        assert!(!caps.is_read_only(&solver, &sub));

        assert!(caps.entails(&solver, &other, CapKind::ReadOnly));
        assert!(!caps.entails(&solver, &other, CapKind::Writable));
        assert!(caps.is_read_only(&solver, &other));
    }

    #[test]
    fn call_spec_instantiation_and_sub_contract_checking() {
        let solver = ViewRelationSolver::new();
        let pure_cb = CallSpec::pure_repeatable();
        let read_cb = CallSpec {
            mode: CallMode::Repeatable,
            nonescaping_args: true,
            returns_only: true,
            immortal_reach: true,
            required_caps: SmallVec::new(),
            outcomes: vec![CallEffectItem::Read(ViewTerm::param(0))],
            ret_view: ViewTerm::Empty,
            is_known: true,
        };
        let escaping_cb = CallSpec {
            mode: CallMode::Once,
            nonescaping_args: false,
            returns_only: false,
            immortal_reach: false,
            required_caps: SmallVec::new(),
            outcomes: vec![CallEffectItem::Connect {
                src: ViewTerm::param(0),
                dst: ViewTerm::Root(MemoryRootKind::External),
            }],
            ret_view: ViewTerm::param(0),
            is_known: true,
        };

        let req_repeat_nonescape = CallSpec {
            mode: CallMode::Repeatable,
            nonescaping_args: true,
            returns_only: true,
            ..CallSpec::default()
        };
        assert_eq!(
            check_sub_contract(&pure_cb, &req_repeat_nonescape, &solver),
            Ok(())
        );
        assert_eq!(
            check_sub_contract(&read_cb, &req_repeat_nonescape, &solver),
            Ok(())
        );
        assert_eq!(
            check_sub_contract(&escaping_cb, &req_repeat_nonescape, &solver),
            Err(SubContractViolation::NotRepeatable)
        );

        let local_arg = ViewTerm::cell(ViewSlot::Local(7), SmallVec::new());
        let (effs, ret) = read_cb.instantiate(&[local_arg.clone()]);
        assert_eq!(effs, vec![CallEffectItem::Read(local_arg)]);
        assert_eq!(ret, ViewTerm::Empty);
    }
}
