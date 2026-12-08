//! Structural implementation indexing, type-only applicability and selection.
//! Type matching and requires produce replayable candidate-local evidence.
//! Phase, coherence, associated members and runtime environment delivery remain
//! separate obligations: type selection alone is not trait satisfaction.
use crate::ptc::Budget;

mod applicability;

pub(crate) use applicability::equivalent_domains;

mod coherence;
mod evidence;

pub use evidence::EvidenceError;

mod inherent;

pub use coherence::{CoherenceReport, PairAssessment};
pub use inherent::{InherentHead, InherentIndex};

mod ownership;
mod phases;
mod source;

pub use applicability::{
    HeadMatch, SubjectCompatibility, TypeAssessment, TypeEvidence, TypeResolution,
};
use nir::{DeclarationId, Sort, Term};
pub use ownership::{
    Ownership, OwnershipError, default_strategy as default_strategy_ownership,
    inherent as inherent_ownership, local_subject_identity,
};
pub use phases::PhaseSelection;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Head {
    Nominal(DeclarationId),
    TraitObject(DeclarationId),
    Tuple,
    Record(Vec<String>),
    Optional,
    Pointer,
    Lift,
    ComptimeFunction,
    NormalFormFunction(Option<usize>),
    UnsafeFunction,
    PureFunction,
    Function(Vec<Sort>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Wildcard,
    Leaf(Term),
    Node(Head, Vec<Key>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    BudgetExhausted,
    DuplicateDeclaration(DeclarationId),
    Ownership(OwnershipError),
    InvalidPhaseHead(String),
    AmbiguousPhaseRelationship,
    UndeterminedPhaseRelationship(String),
}

fn spend(fuel: &mut usize) -> Result<(), Error> {
    *fuel = fuel.checked_sub(1).ok_or(Error::BudgetExhausted)?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum KeyDiscriminant {
    Primitive(nir::Primitive),
    Nominal(DeclarationId),
    TraitObject(DeclarationId),
    Tuple,
    Optional,
    Pointer,
    Lift,
    ComptimeFunction,
    NormalFormFunction(Option<usize>),
    UnsafeFunction,
    PureFunction,
}

impl Key {
    fn discriminant(&self) -> Option<KeyDiscriminant> {
        match self {
            Self::Leaf(Term::Primitive(primitive)) => Some(KeyDiscriminant::Primitive(*primitive)),
            Self::Node(Head::Nominal(id), _) => Some(KeyDiscriminant::Nominal(*id)),
            Self::Node(Head::TraitObject(id), _) => Some(KeyDiscriminant::TraitObject(*id)),
            Self::Node(Head::Tuple, _) => Some(KeyDiscriminant::Tuple),
            Self::Node(Head::Optional, _) => Some(KeyDiscriminant::Optional),
            Self::Node(Head::Pointer, _) => Some(KeyDiscriminant::Pointer),
            Self::Node(Head::Lift, _) => Some(KeyDiscriminant::Lift),
            Self::Node(Head::ComptimeFunction, _) => Some(KeyDiscriminant::ComptimeFunction),
            Self::Node(Head::NormalFormFunction(collector), _) => {
                Some(KeyDiscriminant::NormalFormFunction(*collector))
            }
            Self::Node(Head::UnsafeFunction, _) => Some(KeyDiscriminant::UnsafeFunction),
            Self::Node(Head::PureFunction, _) => Some(KeyDiscriminant::PureFunction),
            _ => None,
        }
    }

    /// Rigid parameters and unresolved environments remain wildcard positions.
    /// Opaque normal forms are identity leaves only after all their inputs are
    /// stable. They are never decomposed into invertible constructor arguments.
    pub fn from_type(ty: &Term, budget: Budget) -> Result<Self, Error> {
        let mut fuel = budget.steps;
        Self::with_fuel(ty, &mut fuel, budget.max_depth)
    }

    /// Build an index key using and returning the caller's remaining work.
    pub fn from_type_metered(ty: &Term, budget: &mut Budget) -> Result<Self, Error> {
        Self::with_fuel(ty, &mut budget.steps, budget.max_depth)
    }

    fn with_fuel(ty: &Term, fuel: &mut usize, max_depth: usize) -> Result<Self, Error> {
        fn build(ty: &Term, fuel: &mut usize, depth: usize, limit: usize) -> Result<Key, Error> {
            spend(fuel)?;
            if depth >= limit {
                return Err(Error::BudgetExhausted);
            }
            let (head, children): (Head, Vec<&Term>) = match ty {
                Term::Primitive(_)
                | Term::Unit
                | Term::Bool(_)
                | Term::Integer(_)
                | Term::Float(_)
                | Term::BitVec(_)
                | Term::Float16(_)
                | Term::BFloat16(_)
                | Term::Float32(_)
                | Term::Float64(_)
                | Term::Char(_)
                | Term::String(_)
                | Term::Symbol(_)
                | Term::Runtime(_)
                | Term::Value { .. } => {
                    return Ok(Key::Leaf(ty.clone()));
                }
                Term::Nominal {
                    declaration,
                    arguments,
                } => {
                    if arguments.len() > *fuel {
                        return Err(Error::BudgetExhausted);
                    }
                    (Head::Nominal(*declaration), arguments.iter().collect())
                }
                Term::TraitObject {
                    interface,
                    arguments,
                } => {
                    if arguments.len() > *fuel {
                        return Err(Error::BudgetExhausted);
                    }
                    (Head::TraitObject(*interface), arguments.iter().collect())
                }
                Term::Tuple(items) => {
                    if items.len() > *fuel {
                        return Err(Error::BudgetExhausted);
                    }
                    (Head::Tuple, items.iter().collect())
                }
                Term::Optional(inner) => (Head::Optional, vec![inner]),
                Term::Pointer(inner) => (Head::Pointer, vec![inner]),
                Term::Lift(inner) => (Head::Lift, vec![inner]),
                Term::Record(fields) => {
                    let work = fields
                        .iter()
                        .try_fold(fields.len(), |total, (name, _)| {
                            total.checked_add(name.len())
                        })
                        .ok_or(Error::BudgetExhausted)?;
                    *fuel = fuel.checked_sub(work).ok_or(Error::BudgetExhausted)?;
                    (
                        Head::Record(fields.iter().map(|(name, _)| name.clone()).collect()),
                        fields.iter().map(|(_, ty)| ty).collect(),
                    )
                }
                Term::ComptimeFunction(inner) => (Head::ComptimeFunction, vec![inner]),
                Term::NormalFormFunction(inner, collector) => {
                    (Head::NormalFormFunction(*collector), vec![inner])
                }
                Term::UnsafeFunction(inner) => (Head::UnsafeFunction, vec![inner]),
                Term::PureFunction(inner) => (Head::PureFunction, vec![inner]),
                Term::Function { parameters, result } => (
                    Head::Function(parameters.iter().map(|p| p.sort).collect()),
                    parameters
                        .iter()
                        .map(|p| &p.ty)
                        .chain(std::iter::once(result.as_ref()))
                        .collect(),
                ),
                Term::RuntimeField { .. }
                | Term::OptionalValue { .. }
                | Term::ErrorValue { .. }
                | Term::NominalValue { .. }
                | Term::NormalForm { .. }
                | Term::ClosureContextValue(_)
                | Term::ListConcat { .. }
                | Term::TupleValue(_)
                | Term::RecordValue(_)
                | Term::ClosureValue { .. } => {
                    // Validate and bound the complete opaque value before cloning.
                    let mut work = vec![(ty, depth)];
                    let mut open = false;
                    while let Some((term, d)) = work.pop() {
                        spend(fuel)?;
                        if d >= limit {
                            return Err(Error::BudgetExhausted);
                        }
                        match term {
                            Term::AssociatedType {
                                arguments, subject, ..
                            } => {
                                // Even a closed query can resolve to a different
                                // structural head; it cannot prune candidates.
                                open = true;
                                if arguments.len().saturating_add(1) > *fuel {
                                    return Err(Error::BudgetExhausted);
                                }
                                work.push((subject, d + 1));
                                work.extend(arguments.iter().map(|t| (t, d + 1)));
                            }
                            Term::Rigid { .. } | Term::Bound { .. } | Term::Hole { .. } => {
                                open = true
                            }
                            Term::NormalForm { arguments, .. }
                            | Term::Nominal { arguments, .. }
                            | Term::Tuple(arguments)
                            | Term::ClosureContextValue(arguments)
                            | Term::TupleValue(arguments) => {
                                if arguments.len() > *fuel {
                                    return Err(Error::BudgetExhausted);
                                }
                                work.extend(arguments.iter().map(|t| (t, d + 1)))
                            }
                            Term::OptionalValue { ty, value } => {
                                work.push((ty, d + 1));
                                if let Some(value) = value {
                                    work.push((value, d + 1));
                                }
                            }
                            Term::ErrorValue { ty, label, value } => {
                                work.push((ty, d + 1));
                                if let Some(label) = label {
                                    work.push((label, d + 1));
                                }
                                work.push((value, d + 1));
                            }
                            Term::ListConcat { ty, parts: fields }
                            | Term::NominalValue { ty, fields, .. }
                            | Term::ClosureValue {
                                ty,
                                captures: fields,
                                ..
                            } => {
                                if fields.len().saturating_add(1) > *fuel {
                                    return Err(Error::BudgetExhausted);
                                }
                                work.push((ty, d + 1));
                                work.extend(fields.iter().map(|field| (field, d + 1)));
                            }
                            Term::Record(fields) | Term::RecordValue(fields) => {
                                if fields.len() > *fuel {
                                    return Err(Error::BudgetExhausted);
                                }
                                for (name, ty) in fields {
                                    *fuel = fuel
                                        .checked_sub(name.len())
                                        .ok_or(Error::BudgetExhausted)?;
                                    work.push((ty, d + 1));
                                }
                            }
                            Term::ErrorResult { errors, result } => {
                                if errors.len().saturating_add(1) > *fuel {
                                    return Err(Error::BudgetExhausted);
                                }
                                work.push((result, d + 1));
                                work.extend(errors.iter().map(|ty| (ty, d + 1)));
                            }
                            Term::RuntimeField { base: t, .. }
                            | Term::Optional(t)
                            | Term::Pointer(t)
                            | Term::Lift(t)
                            | Term::ComptimeFunction(t)
                            | Term::NormalFormFunction(t, _)
                            | Term::UnsafeFunction(t)
                            | Term::PureFunction(t) => work.push((t, d + 1)),
                            // Dependent function/closure structure is not an
                            // implementation index contract yet. Do not prune it.
                            Term::Function { .. }
                            | Term::Closure { .. }
                            | Term::ContextualClosure { .. }
                            | Term::Computation { .. } => {
                                return Ok(Key::Wildcard);
                            }
                            _ => {}
                        }
                    }
                    return Ok(if open {
                        Key::Wildcard
                    } else {
                        Key::Leaf(ty.clone())
                    });
                }
                _ => return Ok(Key::Wildcard),
            };
            if children.len() > *fuel {
                return Err(Error::BudgetExhausted);
            }
            Ok(Key::Node(
                head,
                children
                    .into_iter()
                    .map(|t| build(t, fuel, depth + 1, limit))
                    .collect::<Result<_, _>>()?,
            ))
        }
        // Charge the complete payload before any key clones it, including
        // scalar values nested under an opaque normal-form head. Structural
        // search work below has a separate cost in this same budget.
        nir::type_computations::charge_term_with_depth(ty, fuel, max_depth)
            .map_err(|_| Error::BudgetExhausted)?;
        build(ty, fuel, 0, max_depth.min(128))
    }

    pub fn precision(&self) -> (usize, usize) {
        let mut pending = vec![(self, 0)];
        let mut minimum = None;
        let mut maximum = 0;
        while let Some((key, depth)) = pending.pop() {
            match key {
                Key::Wildcard => minimum = Some(minimum.map_or(depth, |old: usize| old.min(depth))),
                Key::Leaf(_) => maximum = maximum.max(depth + 1),
                Key::Node(_, children) if children.is_empty() => maximum = maximum.max(depth + 1),
                Key::Node(_, children) => {
                    pending.extend(children.iter().map(|child| (child, depth + 1)))
                }
            }
        }
        let depth = minimum.unwrap_or(maximum);
        let concrete_assigned = if depth == 0 {
            0
        } else {
            let target_layer = depth - 1;
            let mut count = 0usize;
            let mut layer = vec![(self, 0usize)];
            while let Some((key, d)) = layer.pop() {
                if let Key::Node(_, children) = key {
                    if d == target_layer {
                        count += children.iter().filter(|child| !child.is_open()).count();
                    } else if d < target_layer {
                        layer.extend(children.iter().map(|child| (child, d + 1)));
                    }
                }
            }
            count
        };
        (depth, concrete_assigned)
    }

    pub fn cut(&self, depth: usize) -> Self {
        if depth == 0 {
            return Self::Wildcard;
        }
        match self {
            Self::Node(head, children) => Self::Node(
                head.clone(),
                children.iter().map(|child| child.cut(depth - 1)).collect(),
            ),
            other => other.clone(),
        }
    }

    /// May overlap, deliberately over-approximating logical equality for opaque
    /// leaves. Unknown queries visit compatible descendants, not just ancestors.
    fn compatible(&self, other: &Self, fuel: &mut usize) -> Result<bool, Error> {
        let mut pending = vec![(self, other)];
        while let Some((a, b)) = pending.pop() {
            spend(fuel)?;
            match (a, b) {
                (Self::Wildcard, _) | (_, Self::Wildcard) => {}
                (
                    Self::Leaf(
                        Term::NormalForm { .. }
                        | Term::ListConcat { .. }
                        | Term::TupleValue(_)
                        | Term::Value { .. },
                    ),
                    _,
                )
                | (
                    _,
                    Self::Leaf(
                        Term::NormalForm { .. }
                        | Term::ListConcat { .. }
                        | Term::TupleValue(_)
                        | Term::Value { .. },
                    ),
                ) => {}
                (Self::Leaf(a), Self::Leaf(b)) => {
                    // Frozen aggregates can contain Type-valued leaves and
                    // domains. Syntactic inequality is not evidence that these
                    // types differ; only definite value differences may prune.
                    // The common comparison charges both complete payloads.
                    // Exhaustion cannot produce a completed candidate search.
                    if a.sort() == Sort::ComptimeValue && b.sort() == Sort::ComptimeValue {
                        if a.index_values_definitely_differ_budgeted(b, fuel)
                            .map_err(|_| Error::BudgetExhausted)?
                        {
                            return Ok(false);
                        }
                    } else {
                        nir::type_computations::charge_term(a, fuel)
                            .map_err(|_| Error::BudgetExhausted)?;
                        nir::type_computations::charge_term(b, fuel)
                            .map_err(|_| Error::BudgetExhausted)?;
                        if a != b {
                            return Ok(false);
                        }
                    }
                }
                (Self::Node(a, aa), Self::Node(b, ba)) => {
                    for head in [a, b] {
                        let work = match head {
                            Head::Record(names) => names
                                .iter()
                                .try_fold(names.len(), |size, name| size.checked_add(name.len()))
                                .ok_or(Error::BudgetExhausted)?,
                            Head::Function(sorts) => sorts.len(),
                            _ => 0,
                        };
                        *fuel = fuel.checked_sub(work).ok_or(Error::BudgetExhausted)?;
                    }
                    if a != b || aa.len() != ba.len() {
                        return Ok(false);
                    }
                    if aa.len() > *fuel {
                        return Err(Error::BudgetExhausted);
                    }
                    pending.extend(aa.iter().zip(ba));
                }
                _ => return Ok(false),
            }
        }
        Ok(true)
    }

    pub(crate) fn is_open(&self) -> bool {
        let mut pending = vec![self];
        while let Some(key) = pending.pop() {
            match key {
                Self::Wildcard => return true,
                Self::Node(_, children) => pending.extend(children),
                _ => {}
            }
        }
        false
    }
}

#[derive(Clone, Debug)]
pub struct ImplementationHead {
    /// Ordered declaration domains; empty denotes all Type parameters.
    pub parameter_types: Vec<Term>,
    pub type_parameters: Vec<DeclarationId>,
    pub requirements: Vec<nir::program::TypePredicate>,
    pub declaration: DeclarationId,
    /// None is an open trait head; it belongs to a supplemental candidate bucket.
    pub interface: Option<DeclarationId>,
    pub interface_arguments: Vec<Term>,
    pub subject: Term,
}

impl ImplementationHead {
    pub fn parameter_binders(&self) -> Result<Vec<nir::DeclarationParameter>, nir::TypeError> {
        nir::declaration_parameters(&self.type_parameters, &self.parameter_types)
    }
}

#[derive(Clone, Debug)]
struct Entry {
    head: ImplementationHead,
    key: Key,
    arguments: Vec<Key>,
    precision: (usize, usize),
    phases: [Option<DeclarationId>; 2],
}

#[derive(Clone, Debug)]
struct NamedEntry {
    name: String,
    head: ImplementationHead,
    phases: [Option<DeclarationId>; 2],
}

#[derive(Clone, Copy)]
enum ArgFilter<'a> {
    Any,
    Empty,
    First(Option<&'a KeyDiscriminant>),
}

#[derive(Clone, Default)]
struct SubjectBucket {
    no_args: BTreeSet<DeclarationId>,
    open_arg0: BTreeSet<DeclarationId>,
    by_arg0: BTreeMap<KeyDiscriminant, BTreeSet<DeclarationId>>,
}

impl SubjectBucket {
    fn insert(&mut self, id: DeclarationId, arguments: &[Key]) {
        if let Some(first) = arguments.first() {
            match first.discriminant() {
                Some(disc) => {
                    self.by_arg0.entry(disc).or_default().insert(id);
                }
                None => {
                    self.open_arg0.insert(id);
                }
            }
        } else {
            self.no_args.insert(id);
        }
    }

    fn visit(
        &self,
        filter: ArgFilter<'_>,
        visit_id: &mut impl FnMut(&DeclarationId) -> Result<(), Error>,
    ) -> Result<(), Error> {
        match filter {
            ArgFilter::Any => {
                for id in &self.no_args {
                    visit_id(id)?;
                }
                for id in &self.open_arg0 {
                    visit_id(id)?;
                }
                for ids in self.by_arg0.values() {
                    for id in ids {
                        visit_id(id)?;
                    }
                }
            }
            ArgFilter::Empty => {
                for id in &self.no_args {
                    visit_id(id)?;
                }
            }
            ArgFilter::First(Some(disc)) => {
                for id in &self.open_arg0 {
                    visit_id(id)?;
                }
                if let Some(ids) = self.by_arg0.get(disc) {
                    for id in ids {
                        visit_id(id)?;
                    }
                }
            }
            ArgFilter::First(None) => {
                for id in &self.open_arg0 {
                    visit_id(id)?;
                }
                for ids in self.by_arg0.values() {
                    for id in ids {
                        visit_id(id)?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
struct InterfaceBucket {
    open_subject: SubjectBucket,
    by_subject: BTreeMap<KeyDiscriminant, SubjectBucket>,
}

impl InterfaceBucket {
    fn insert(&mut self, id: DeclarationId, key: &Key, arguments: &[Key]) {
        match key.discriminant() {
            Some(disc) => self
                .by_subject
                .entry(disc)
                .or_default()
                .insert(id, arguments),
            None => self.open_subject.insert(id, arguments),
        }
    }

    fn visit(
        &self,
        subject: Option<&KeyDiscriminant>,
        filter: ArgFilter<'_>,
        visit_id: &mut impl FnMut(&DeclarationId) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.open_subject.visit(filter, visit_id)?;
        match subject {
            Some(disc) => {
                if let Some(bucket) = self.by_subject.get(disc) {
                    bucket.visit(filter, visit_id)?;
                }
            }
            None => {
                for bucket in self.by_subject.values() {
                    bucket.visit(filter, visit_id)?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
struct SlotArgBucket {
    no_args: Vec<usize>,
    open_arg0: Vec<usize>,
    by_arg0: BTreeMap<KeyDiscriminant, Vec<usize>>,
}

impl SlotArgBucket {
    fn insert(&mut self, slot_idx: usize, arguments: &[Key]) {
        if let Some(first) = arguments.first() {
            match first.discriminant() {
                Some(disc) => self.by_arg0.entry(disc).or_default().push(slot_idx),
                None => self.open_arg0.push(slot_idx),
            }
        } else {
            self.no_args.push(slot_idx);
        }
    }

    fn visit(
        &self,
        filter: ArgFilter<'_>,
        visit_idx: &mut impl FnMut(usize) -> Result<(), Error>,
    ) -> Result<(), Error> {
        match filter {
            ArgFilter::Any => {
                for &idx in &self.no_args {
                    visit_idx(idx)?;
                }
                for &idx in &self.open_arg0 {
                    visit_idx(idx)?;
                }
                for indices in self.by_arg0.values() {
                    for &idx in indices {
                        visit_idx(idx)?;
                    }
                }
            }
            ArgFilter::Empty => {
                for &idx in &self.no_args {
                    visit_idx(idx)?;
                }
            }
            ArgFilter::First(Some(disc)) => {
                for &idx in &self.open_arg0 {
                    visit_idx(idx)?;
                }
                if let Some(indices) = self.by_arg0.get(disc) {
                    for &idx in indices {
                        visit_idx(idx)?;
                    }
                }
            }
            ArgFilter::First(None) => {
                for &idx in &self.open_arg0 {
                    visit_idx(idx)?;
                }
                for indices in self.by_arg0.values() {
                    for &idx in indices {
                        visit_idx(idx)?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct CowArc<T>(std::sync::Arc<T>);

impl<T: Default> Default for CowArc<T> {
    fn default() -> Self {
        Self(std::sync::Arc::new(T::default()))
    }
}

impl<T> Clone for CowArc<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self(std::sync::Arc::clone(&self.0))
    }
}

impl<T> CowArc<T> {
    #[inline]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T> std::ops::Deref for CowArc<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> std::ops::DerefMut for CowArc<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        std::sync::Arc::make_mut(&mut self.0)
    }
}

impl<'a, T> IntoIterator for &'a CowArc<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        (&*self.0).into_iter()
    }
}

impl<T, Idx> std::ops::Index<Idx> for CowArc<T>
where
    T: std::ops::Index<Idx>,
{
    type Output = T::Output;

    #[inline]
    fn index(&self, index: Idx) -> &Self::Output {
        &self.0[index]
    }
}

impl<T, Idx> std::ops::IndexMut<Idx> for CowArc<T>
where
    T: Clone + std::ops::IndexMut<Idx>,
{
    #[inline]
    fn index_mut(&mut self, index: Idx) -> &mut Self::Output {
        &mut std::sync::Arc::make_mut(&mut self.0)[index]
    }
}

pub struct Index {
    pub(crate) builtin_packages: CowArc<BTreeSet<u64>>,
    pub(crate) parameter_domains: CowArc<BTreeMap<DeclarationId, Term>>,
    pub(crate) runtime_domains: BTreeMap<nir::RuntimeId, Term>,
    pub(crate) nominal_layouts: nir::program::Package,
    identity: u64,
    entries: CowArc<BTreeMap<DeclarationId, Entry>>,
    contributions: CowArc<BTreeSet<DeclarationId>>,
    buckets: CowArc<BTreeMap<Option<DeclarationId>, InterfaceBucket>>,
    /// Dense table mapping slot entry indices to anonymous implementation IDs.
    slot_declarations: CowArc<Vec<DeclarationId>>,
    /// Double-keyed sharded `ImplSlot(TraitId, TypeHeadId)` lookup table for
    /// concrete anonymous trait implementations.
    slots: CowArc<BTreeMap<nir::ImplSlotKey, Vec<usize>>>,
    /// Per-slot `arg0` sub-index for fast lookup within a concrete `ImplSlot`.
    slot_arg_buckets: CowArc<BTreeMap<nir::ImplSlotKey, SlotArgBucket>>,
    /// Sharded `BlanketList(TraitId)` lookup table for blanket / unnarrowed
    /// anonymous trait implementations.
    blankets: CowArc<BTreeMap<DeclarationId, Vec<usize>>>,
    /// Per-trait `arg0` sub-index for fast lookup within `BlanketList(TraitId)`.
    blanket_arg_buckets: CowArc<BTreeMap<DeclarationId, SlotArgBucket>>,
    /// Supplemental indices of anonymous trait implementations whose subject is
    /// a `Term::NormalForm { sort: Sort::Type, .. }`, preserved for sound lookup
    /// against opaque normal-form heads without scanning unrelated concrete slots.
    normal_form_slots: CowArc<BTreeMap<DeclarationId, Vec<usize>>>,
    /// Named implementations (`impl:name` / `derive:name`) excluded from global
    /// implicit `ImplSlot` / `BlanketList` lookup and global coherence overlap checks.
    named_entries: CowArc<BTreeMap<DeclarationId, NamedEntry>>,
    named_contributions: CowArc<BTreeSet<DeclarationId>>,
    /// Per-interface index of entries currently populated in only one phase
    /// (`[0]` = runtime-only entries lacking comptime, `[1]` = comptime-only
    /// entries lacking runtime) for O(1) phase-complement lookup in `insert_phase`.
    single_phase_by_interface: CowArc<[BTreeMap<DeclarationId, Vec<DeclarationId>>; 2]>,
    revision: u64,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            builtin_packages: CowArc::default(),
            parameter_domains: CowArc::default(),
            runtime_domains: BTreeMap::new(),
            nominal_layouts: Default::default(),
            identity: crate::fresh_identity(),
            entries: CowArc::default(),
            contributions: CowArc::default(),
            buckets: CowArc::default(),
            slot_declarations: CowArc::default(),
            slots: CowArc::default(),
            slot_arg_buckets: CowArc::default(),
            blankets: CowArc::default(),
            blanket_arg_buckets: CowArc::default(),
            normal_form_slots: CowArc::default(),
            named_entries: CowArc::default(),
            named_contributions: CowArc::default(),
            single_phase_by_interface: CowArc::default(),
            revision: 0,
        }
    }
}

impl Index {
    /// Fork an O(1) copy-on-write worker clone sharing all declaration tables
    /// via `Arc` while assigning a fresh index identity for thread-local caches.
    pub fn fork_shared(&self) -> Self {
        Self {
            builtin_packages: self.builtin_packages.clone(),
            parameter_domains: self.parameter_domains.clone(),
            runtime_domains: self.runtime_domains.clone(),
            nominal_layouts: self.nominal_layouts.clone(),
            identity: crate::fresh_identity(),
            entries: self.entries.clone(),
            contributions: self.contributions.clone(),
            buckets: self.buckets.clone(),
            slot_declarations: self.slot_declarations.clone(),
            slots: self.slots.clone(),
            slot_arg_buckets: self.slot_arg_buckets.clone(),
            blankets: self.blankets.clone(),
            blanket_arg_buckets: self.blanket_arg_buckets.clone(),
            normal_form_slots: self.normal_form_slots.clone(),
            named_entries: self.named_entries.clone(),
            named_contributions: self.named_contributions.clone(),
            single_phase_by_interface: self.single_phase_by_interface.clone(),
            revision: self.revision,
        }
    }

    /// Returns `true` iff none of the shared implementation entry tables were
    /// mutated relative to `base`.
    pub fn entries_unchanged_from(&self, base: &Self) -> bool {
        self.entries.ptr_eq(&base.entries) && self.named_entries.ptr_eq(&base.named_entries)
    }

    /// Returns `true` iff `parameter_domains` still points to the same shared
    /// allocation as `base`.
    pub fn parameter_domains_ptr_eq(&self, base: &Self) -> bool {
        self.parameter_domains.ptr_eq(&base.parameter_domains)
    }

    /// Returns `true` iff none of the shared declaration tables were mutated
    /// relative to `base`.
    pub fn tables_unchanged_from(&self, base: &Self) -> bool {
        self.entries_unchanged_from(base) && self.parameter_domains_ptr_eq(base)
    }

    /// Remove worker-local runtime domains with `local >= min_local`, bumping
    /// `revision` when any entry is removed so cached queries never observe stale domains.
    pub fn truncate_runtime_domains_from(&mut self, min_local: u32) {
        let before = self.runtime_domains.len();
        self.runtime_domains.retain(|id, _| id.local < min_local);
        if self.runtime_domains.len() != before {
            self.revision += 1;
        }
    }
    /// Construct a declaration world with explicitly authorized builtin package
    /// identities. The grant is immutable for the lifetime of this index.
    pub fn for_builtin_packages(
        target: Option<nir::target::TargetData>,
        packages: impl IntoIterator<Item = u64>,
    ) -> Self {
        let mut index = Self::for_target(target);
        index.builtin_packages.extend(packages);
        index
    }

    /// Returns `true` iff `subject` is a compiler built-in type constructor
    /// eligible for the Wave 0 built-in package exemption.
    pub fn is_builtin_subject_term(&self, subject: &Term) -> bool {
        self.is_builtin_subject(subject)
    }

    pub(super) fn is_builtin_subject(&self, subject: &Term) -> bool {
        ownership::builtin_subject(subject)
            || matches!(
                subject,
                Term::NormalForm {
                    head,
                    sort: Sort::Type,
                    ..
                } if self.nominal_layouts.normal_forms.iter().any(|meta| {
                    meta.declaration == *head
                        && matches!(
                            meta.role,
                            nir::normal_forms::Role::Tuple
                                | nir::normal_forms::Role::TypeList
                                | nir::normal_forms::Role::Array
                                | nir::normal_forms::Role::MaybeUninitStorage
                                | nir::normal_forms::Role::ManuallyDropStorage
                        )
                })
            )
    }

    fn check_ownership(
        &self,
        head: &ImplementationHead,
        fuel: &mut usize,
        depth: usize,
    ) -> Result<Ownership, Error> {
        if self.builtin_packages.contains(&head.declaration.package)
            && self.is_builtin_subject(&head.subject)
        {
            spend(fuel)?;
            Ok(Ownership::BuiltinPackage(head.declaration.package))
        } else {
            head.ownership_with_fuel(fuel, depth)
        }
    }

    fn fmt_builtin_packages(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(" (builtin-packages")?;
        for package in &self.builtin_packages {
            write!(f, " {package}")?;
        }
        f.write_str(")")
    }

    pub fn parameter_domains(&self) -> &BTreeMap<DeclarationId, Term> {
        &self.parameter_domains
    }

    pub fn nominal_layouts(&self) -> &nir::program::Package {
        &self.nominal_layouts
    }

    pub fn for_target(target: Option<nir::target::TargetData>) -> Self {
        let mut index = Self::default();
        index.nominal_layouts.target = target;
        index
    }

    /// Replace the immutable declaration layout world. Any change invalidates
    /// selection evidence, including changes to phantom or payload domains.
    pub fn set_nominal_layouts(
        &mut self,
        structs: impl Into<nir::SharedVec<nir::program::Struct>>,
        enums: impl Into<nir::SharedVec<nir::program::Enum>>,
        newtypes: impl Into<nir::SharedVec<nir::newtypes::Newtype>>,
    ) {
        let mut structs = structs.into();
        let mut enums = enums.into();
        let mut newtypes = newtypes.into();
        if !structs.is_sorted_by_key(|d| d.declaration) {
            structs.sort_by_key(|d| d.declaration);
        }
        if !enums.is_sorted_by_key(|d| d.declaration) {
            enums.sort_by_key(|d| d.declaration);
        }
        if !newtypes.is_sorted_by_key(|d| d.declaration) {
            newtypes.sort_by_key(|d| d.declaration);
        }
        if nir::SharedVec::ptr_eq(&self.nominal_layouts.structs, &structs)
            && nir::SharedVec::ptr_eq(&self.nominal_layouts.enums, &enums)
            && nir::SharedVec::ptr_eq(&self.nominal_layouts.newtypes, &newtypes)
        {
            return;
        }
        if self.nominal_layouts.structs == structs
            && self.nominal_layouts.enums == enums
            && self.nominal_layouts.newtypes == newtypes
        {
            return;
        }
        self.nominal_layouts = nir::program::Package {
            target: self.nominal_layouts.target,
            normal_forms: std::mem::take(&mut self.nominal_layouts.normal_forms),
            normal_form_results: std::mem::take(&mut self.nominal_layouts.normal_form_results),
            structs,
            enums,
            newtypes,
            ..Default::default()
        };
        self.revision += 1;
    }

    /// Incrementally insert or update one struct layout in canonical sorted order.
    pub fn insert_nominal_struct(&mut self, def: nir::program::Struct) {
        let structs = &mut self.nominal_layouts.structs;
        match structs.binary_search_by_key(&def.declaration, |d| d.declaration) {
            Ok(pos) => {
                if structs[pos] == def {
                    return;
                }
                structs[pos] = def;
            }
            Err(pos) => structs.insert(pos, def),
        }
        self.revision += 1;
    }

    /// Incrementally insert or update one enum layout in canonical sorted order.
    pub fn insert_nominal_enum(&mut self, def: nir::program::Enum) {
        let enums = &mut self.nominal_layouts.enums;
        match enums.binary_search_by_key(&def.declaration, |d| d.declaration) {
            Ok(pos) => {
                if enums[pos] == def {
                    return;
                }
                enums[pos] = def;
            }
            Err(pos) => enums.insert(pos, def),
        }
        self.revision += 1;
    }

    /// Incrementally insert or update one newtype layout in canonical sorted order.
    pub fn insert_nominal_newtype(&mut self, def: nir::newtypes::Newtype) {
        let newtypes = &mut self.nominal_layouts.newtypes;
        match newtypes.binary_search_by_key(&def.declaration, |d| d.declaration) {
            Ok(pos) => {
                if newtypes[pos] == def {
                    return;
                }
                newtypes[pos] = def;
            }
            Err(pos) => newtypes.insert(pos, def),
        }
        self.revision += 1;
    }

    /// Representation contracts are part of argument admission and therefore
    /// selection identity. Changing or removing a role invalidates old evidence.
    pub fn set_normal_form_metadata(
        &mut self,
        heads: impl Into<nir::SharedVec<nir::normal_forms::Head>>,
    ) {
        let mut heads = heads.into();
        if !heads.is_sorted_by_key(|head| head.declaration) {
            heads.sort_by_key(|head| head.declaration);
        }
        if self.nominal_layouts.normal_forms != heads {
            self.nominal_layouts.normal_forms = heads;
            self.revision += 1;
        }
    }

    /// Result types for value-sorted normal-form applications.
    pub fn set_normal_form_results(&mut self, results: BTreeMap<DeclarationId, Term>) {
        if self.nominal_layouts.normal_form_results != results {
            self.nominal_layouts.normal_form_results = results;
            self.revision += 1;
        }
    }

    /// Avoid copying complete layouts on repeated method lookup in an unchanged
    /// declaration world. Metadata order is canonical before comparison.
    pub fn sync_nominal_layouts<'a>(
        &mut self,
        structs: impl IntoIterator<Item = &'a nir::program::Struct>,
        enums: impl IntoIterator<Item = &'a nir::program::Enum>,
        newtypes: impl IntoIterator<Item = &'a nir::newtypes::Newtype>,
    ) {
        let mut structs = structs.into_iter().collect::<Vec<_>>();
        let mut enums = enums.into_iter().collect::<Vec<_>>();
        let mut newtypes = newtypes.into_iter().collect::<Vec<_>>();
        structs.sort_by_key(|d| d.declaration);
        enums.sort_by_key(|d| d.declaration);
        newtypes.sort_by_key(|d| d.declaration);
        if self.nominal_layouts.structs.len() == structs.len()
            && self.nominal_layouts.enums.len() == enums.len()
            && self.nominal_layouts.newtypes.len() == newtypes.len()
            && self
                .nominal_layouts
                .structs
                .iter()
                .eq(structs.iter().copied())
            && self.nominal_layouts.enums.iter().eq(enums.iter().copied())
            && self
                .nominal_layouts
                .newtypes
                .iter()
                .eq(newtypes.iter().copied())
        {
            return;
        }
        self.set_nominal_layouts(
            structs.into_iter().cloned().collect::<nir::SharedVec<_>>(),
            enums.into_iter().cloned().collect::<nir::SharedVec<_>>(),
            newtypes.into_iter().cloned().collect::<nir::SharedVec<_>>(),
        );
    }

    pub fn register_parameter_domain(
        &mut self,
        declaration: DeclarationId,
        domain: Term,
    ) -> Result<(), String> {
        self.register_parameter_domain_metered(declaration, domain, &mut 100_000)
            .map_err(String::from)
    }

    pub fn register_parameter_domain_metered(
        &mut self,
        declaration: DeclarationId,
        domain: Term,
        fuel: &mut usize,
    ) -> Result<(), nir::NominalAdmissionError> {
        nir::type_computations::charge_term(&domain, fuel)?;
        if domain.sort() != nir::Sort::Type {
            return Err("declaration parameter domain must be a Type".into());
        }
        domain.check_scope(&[]).map_err(|error| error.to_string())?;
        if let Some(previous) = self.parameter_domains.get(&declaration) {
            nir::type_computations::charge_term(previous, fuel)?;
            return if previous == &domain {
                Ok(())
            } else {
                Err("conflicting declaration parameter domains".into())
            };
        }
        self.parameter_domains.insert(declaration, domain);
        self.revision += 1;
        Ok(())
    }

    pub fn runtime_domains(&self) -> &BTreeMap<nir::RuntimeId, Term> {
        &self.runtime_domains
    }

    pub fn register_runtime_domain(
        &mut self,
        runtime: nir::RuntimeId,
        domain: Term,
    ) -> Result<(), String> {
        self.register_runtime_domain_metered(runtime, domain, &mut 100_000)
            .map_err(String::from)
    }

    pub fn register_runtime_domain_metered(
        &mut self,
        runtime: nir::RuntimeId,
        domain: Term,
        fuel: &mut usize,
    ) -> Result<(), nir::NominalAdmissionError> {
        Self::validate_runtime_domain(&domain, fuel)?;
        if let Some(previous) = self.runtime_domains.get(&runtime) {
            nir::type_computations::charge_term(previous, fuel)?;
            return if previous == &domain {
                Ok(())
            } else {
                Err("conflicting runtime dependency domains".into())
            };
        }
        self.runtime_domains.insert(runtime, domain);
        self.revision += 1;
        Ok(())
    }

    pub fn replace_runtime_domain(
        &mut self,
        runtime: nir::RuntimeId,
        domain: Term,
    ) -> Result<(), String> {
        let mut fuel = 100_000;
        Self::validate_runtime_domain(&domain, &mut fuel).map_err(String::from)?;
        self.runtime_domains.insert(runtime, domain);
        self.revision += 1;
        Ok(())
    }

    fn validate_runtime_domain(
        domain: &Term,
        fuel: &mut usize,
    ) -> Result<(), nir::NominalAdmissionError> {
        nir::type_computations::charge_term(domain, fuel)?;
        if !matches!(domain, Term::Lift(_)) || domain.sort() != nir::Sort::Type {
            return Err("runtime dependency domain must be a lift Type".into());
        }
        domain.check_scope(&[]).map_err(|error| error.to_string())?;
        Ok(())
    }

    pub(crate) fn fmt_nominal_layouts(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(" (nominal-layouts")?;
        for head in &self.nominal_layouts.normal_forms {
            write!(f, " {head}")?;
        }
        if let Some(target) = self.nominal_layouts.target {
            write!(f, " {target}")?;
        }
        for definition in &self.nominal_layouts.structs {
            write!(f, " {definition}")?;
        }
        for definition in &self.nominal_layouts.enums {
            write!(f, " {definition}")?;
        }
        for definition in &self.nominal_layouts.newtypes {
            write!(f, " {definition}")?;
        }
        f.write_str(")")
    }

    /// Borrow a registered head from this immutable query snapshot. Reading it
    /// is not evidence of applicability or permission to dispatch.
    pub fn head(&self, declaration: DeclarationId) -> Option<&ImplementationHead> {
        self.entries.get(&declaration).map(|entry| &entry.head)
    }

    /// Borrow a registered named implementation head (`impl:name` / `derive:name`)
    /// by its explicit declaration identity. Named implementations are excluded
    /// from global implicit `ImplSlot` / `BlanketList` lookup and coherence.
    pub fn named_head(&self, declaration: DeclarationId) -> Option<&ImplementationHead> {
        self.named_entries
            .get(&declaration)
            .map(|entry| &entry.head)
    }

    /// Return the explicit name attached to a named implementation, if registered.
    pub fn named_name(&self, declaration: DeclarationId) -> Option<&str> {
        self.named_entries
            .get(&declaration)
            .map(|entry| entry.name.as_str())
    }

    /// Returns `true` iff `declaration` is registered as a named implementation
    /// (excluded from global `ImplSlot` / `BlanketList`).
    pub fn is_named_implementation(&self, declaration: DeclarationId) -> bool {
        self.named_entries.contains_key(&declaration)
            || self.named_contributions.contains(&declaration)
    }

    /// Match a concrete `subject` directly against a registered named
    /// implementation (`impl:name` / `derive:name`) by its explicit declaration ID.
    ///
    /// Returns `Ok(None)` if `declaration` is not registered as a named
    /// implementation. Never consults global `ImplSlot` or `BlanketList` indices.
    pub fn match_named_subject(
        &self,
        declaration: DeclarationId,
        subject: &Term,
        context: &crate::ptc::Context,
        budget: Budget,
    ) -> Result<Option<TypeAssessment>, Error> {
        let Some(entry) = self.named_entries.get(&declaration) else {
            return Ok(None);
        };
        let matching_head = ImplementationHead {
            interface: None,
            interface_arguments: vec![],
            ..entry.head.clone()
        };
        let mut allowance = budget;
        let matched = matching_head.match_subject_types_with_domains_metered(
            subject,
            &[],
            context,
            &mut allowance,
            &self.parameter_domains,
            &self.runtime_domains,
            Some(&self.nominal_layouts),
        );
        let assessment = match matched {
            Ok(matched) => matched.discharge_with(|goal, budget| context.prove(goal, budget)),
            Err(assessment) => assessment,
        };
        Ok(Some(assessment))
    }

    /// Iterate all registered named implementations in deterministic declaration order.
    pub fn named_implementations(
        &self,
    ) -> impl Iterator<Item = (DeclarationId, &str, &ImplementationHead)> {
        self.named_entries
            .iter()
            .map(|(&id, entry)| (id, entry.name.as_str(), &entry.head))
    }

    /// Read-only view of the double-keyed `ImplSlot(TraitId, TypeHeadId)` table.
    pub fn slots(&self) -> &BTreeMap<nir::ImplSlotKey, Vec<usize>> {
        &self.slots
    }

    /// Read-only view of the `BlanketList(TraitId)` table.
    pub fn blankets(&self) -> &BTreeMap<DeclarationId, Vec<usize>> {
        &self.blankets
    }

    /// Resolve a dense slot entry index back to its implementation [`DeclarationId`].
    pub fn slot_entry_declaration(&self, index: usize) -> Option<DeclarationId> {
        self.slot_declarations.get(index).copied()
    }

    /// Return all anonymous implementation declarations stored in `slot`.
    pub fn slot_declarations(&self, slot: nir::ImplSlotKey) -> Vec<DeclarationId> {
        if slot.is_blanket() {
            return self.blanket_declarations(slot.trait_id);
        }
        let mut ids: Vec<DeclarationId> = self
            .slots
            .get(&slot)
            .into_iter()
            .flatten()
            .filter_map(|&idx| self.slot_declarations.get(idx).copied())
            .collect();
        ids.sort();
        ids
    }

    /// Return all blanket anonymous implementation declarations for `trait_id`.
    pub fn blanket_declarations(&self, trait_id: DeclarationId) -> Vec<DeclarationId> {
        let mut ids: Vec<DeclarationId> = self
            .blankets
            .get(&trait_id)
            .into_iter()
            .flatten()
            .filter_map(|&idx| self.slot_declarations.get(idx).copied())
            .collect();
        ids.sort();
        ids
    }

    /// Compute a deterministic SHA-256 header-only fingerprint for `slot`.
    ///
    /// Only implementation headers (interface, subject, arguments, type parameters,
    /// parameter domains, requirements, and phase links) enter this digest; editing
    /// an implementation's method body leaves `slot_fingerprint` unchanged.
    pub fn slot_fingerprint(&self, slot: nir::ImplSlotKey) -> [u8; 32] {
        if slot.is_blanket() {
            return self.blanket_fingerprint(slot.trait_id);
        }
        let mut sha = nir::Sha256::new();
        sha.update(b"flurry:type-resolution:impl-slot:v1\0");
        sha.update(&slot.trait_id.package.to_le_bytes());
        sha.update(&slot.trait_id.local.to_le_bytes());
        sha.update(&slot.type_head.stable_id().to_le_bytes());
        let ids = self.slot_declarations(slot);
        sha.update(&(ids.len() as u64).to_le_bytes());
        for id in ids {
            if let Some(entry) = self.entries.get(&id) {
                hash_entry_header(&mut sha, entry);
            }
        }
        sha.finish()
    }

    /// Compute a deterministic SHA-256 header-only fingerprint for `BlanketList(trait_id)`.
    ///
    /// Editing a blanket implementation's method body does not change this digest.
    pub fn blanket_fingerprint(&self, trait_id: DeclarationId) -> [u8; 32] {
        let mut sha = nir::Sha256::new();
        sha.update(b"flurry:type-resolution:blanket-list:v1\0");
        sha.update(&trait_id.package.to_le_bytes());
        sha.update(&trait_id.local.to_le_bytes());
        let ids = self.blanket_declarations(trait_id);
        sha.update(&(ids.len() as u64).to_le_bytes());
        for id in ids {
            if let Some(entry) = self.entries.get(&id) {
                hash_entry_header(&mut sha, entry);
            }
        }
        sha.finish()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn insert(&mut self, head: ImplementationHead, budget: Budget) -> Result<(), Error> {
        self.insert_metered(head, &mut { budget })
    }

    /// Register a named implementation (`impl:name` / `derive:name`) checked under
    /// package-level ownership rules, excluded from global implicit `ImplSlot` /
    /// `BlanketList` lookup and global coherence overlap checks.
    pub fn insert_named(
        &mut self,
        name: impl Into<String>,
        head: ImplementationHead,
        budget: Budget,
    ) -> Result<(), Error> {
        self.insert_named_metered(name, head, &mut { budget })
    }

    /// Metered registration of a named implementation excluded from global
    /// `ImplSlot` / `BlanketList` indices.
    pub fn insert_named_metered(
        &mut self,
        name: impl Into<String>,
        head: ImplementationHead,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        if self.contributions.contains(&head.declaration)
            || self.named_contributions.contains(&head.declaration)
        {
            return Err(Error::DuplicateDeclaration(head.declaration));
        }
        let fuel = &mut budget.steps;
        self.check_ownership(&head, fuel, budget.max_depth)?;
        let _ = Key::with_fuel(&head.subject, fuel, budget.max_depth)?;
        for ty in &head.interface_arguments {
            let _ = Key::with_fuel(ty, fuel, budget.max_depth)?;
        }
        let decl = head.declaration;
        self.named_contributions.insert(decl);
        self.named_entries.insert(
            decl,
            NamedEntry {
                name: name.into(),
                head,
                phases: [Some(decl), None],
            },
        );
        self.revision += 1;
        Ok(())
    }

    /// Publish one contribution only after ownership and every key validate;
    /// failures retain the work consumed from the shared construction budget.
    pub fn insert_metered(
        &mut self,
        head: ImplementationHead,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        if self.contributions.contains(&head.declaration)
            || self.named_contributions.contains(&head.declaration)
        {
            return Err(Error::DuplicateDeclaration(head.declaration));
        }
        let fuel = &mut budget.steps;
        // Open interfaces remain provisional in the supplemental bucket. Once
        // fixed, declarations must pass ownership before becoming observable.
        self.check_ownership(&head, fuel, budget.max_depth)?;
        let key = Key::with_fuel(&head.subject, fuel, budget.max_depth)?;
        let precision = key.precision();
        let arguments: Vec<Key> = head
            .interface_arguments
            .iter()
            .map(|ty| Key::with_fuel(ty, fuel, budget.max_depth))
            .collect::<Result<_, _>>()?;
        // Publish only after all keys have validated successfully.
        let cut_key = key.cut(precision.0);
        let decl = head.declaration;
        let interface = head.interface;
        let is_normal_form_subject = matches!(
            head.subject,
            Term::NormalForm {
                sort: Sort::Type,
                ..
            }
        );
        self.contributions.insert(decl);
        self.buckets
            .entry(interface)
            .or_default()
            .insert(decl, &cut_key, &arguments);
        if let Some(trait_id) = interface {
            let slot_idx = self.slot_declarations.len();
            self.slot_declarations.push(decl);
            let slot_key = nir::ImplSlotKey::from_subject(trait_id, &head.subject);
            if slot_key.is_blanket() {
                self.blankets.entry(trait_id).or_default().push(slot_idx);
                self.blanket_arg_buckets
                    .entry(trait_id)
                    .or_default()
                    .insert(slot_idx, &arguments);
            } else {
                self.slots.entry(slot_key).or_default().push(slot_idx);
                self.slot_arg_buckets
                    .entry(slot_key)
                    .or_default()
                    .insert(slot_idx, &arguments);
            }
            if is_normal_form_subject {
                self.normal_form_slots
                    .entry(trait_id)
                    .or_default()
                    .push(slot_idx);
            }
        }
        let phases = [Some(decl), None];
        if let Some(trait_id) = interface {
            self.single_phase_by_interface[0]
                .entry(trait_id)
                .or_default()
                .push(decl);
        }
        self.entries.insert(
            decl,
            Entry {
                head,
                key: cut_key,
                arguments,
                precision,
                phases,
            },
        );
        self.revision += 1;
        Ok(())
    }

    fn is_tuple_nf_head(&self, head: DeclarationId) -> bool {
        self.nominal_layouts.normal_forms.iter().any(|meta| {
            meta.declaration == head && matches!(meta.role, nir::normal_forms::Role::Tuple)
        })
    }

    fn is_known_non_opaque_nf_head(&self, head: DeclarationId) -> bool {
        self.nominal_layouts.normal_forms.iter().any(|meta| {
            meta.declaration == head
                && matches!(
                    meta.role,
                    nir::normal_forms::Role::Tuple
                        | nir::normal_forms::Role::TypeList
                        | nir::normal_forms::Role::Array
                        | nir::normal_forms::Role::MaybeUninitStorage
                        | nir::normal_forms::Role::ManuallyDropStorage
                )
        })
    }

    pub fn candidates(
        &self,
        interface: Option<DeclarationId>,
        arguments: &[Term],
        subject: &Term,
        budget: Budget,
    ) -> Result<Candidates, Error> {
        self.candidates_metered(interface, arguments, subject, &mut { budget })
    }

    /// Return candidate search work even when key construction or scanning fails.
    pub fn candidates_metered(
        &self,
        interface: Option<DeclarationId>,
        arguments: &[Term],
        subject: &Term,
        budget: &mut Budget,
    ) -> Result<Candidates, Error> {
        let max_depth = budget.max_depth;
        let remaining = &mut budget.steps;
        let subject_term = subject;
        let subject = Key::with_fuel(subject_term, remaining, max_depth)?;
        let arguments = arguments
            .iter()
            .map(|ty| Key::with_fuel(ty, remaining, max_depth))
            .collect::<Result<Vec<_>, _>>()?;
        let fixed_interface = interface.is_some() && arguments.iter().all(|arg| !arg.is_open());
        let mut candidates = Vec::new();
        let mut check_candidate = |id: DeclarationId, remaining: &mut usize| -> Result<(), Error> {
            spend(remaining)?;
            let entry = &self.entries[&id];
            if !entry.key.compatible(&subject, remaining)? {
                return Ok(());
            }
            let mut compatible = true;
            if interface.is_some() && entry.head.interface.is_some() {
                compatible = entry.arguments.len() == arguments.len();
                if compatible {
                    for (a, b) in entry.arguments.iter().zip(&arguments) {
                        if !a.compatible(b, remaining)? {
                            compatible = false;
                            break;
                        }
                    }
                }
            }
            if compatible {
                candidates.push((std::cmp::Reverse(entry.precision), id));
            }
            Ok(())
        };

        if let Some(trait_id) = interface {
            // Double-keyed sharded lookup: visit ONLY `slots.get(&ImplSlotKey)` +
            // `blankets.get(&trait_id)` (sub-indexed by arg0) for concrete subjects
            // instead of scanning all implementations of `trait_id`.
            let query_slot = nir::ImplSlotKey::from_subject(trait_id, subject_term);
            let query_is_opaque_nf = matches!(
                subject_term,
                Term::NormalForm {
                    head,
                    sort: Sort::Type,
                    ..
                } if !self.is_known_non_opaque_nf_head(*head)
            );
            let arg0_disc = arguments.first().and_then(Key::discriminant);
            let arg_filter = if arguments.is_empty() {
                ArgFilter::Empty
            } else {
                ArgFilter::First(arg0_disc.as_ref())
            };
            let mut seen = BTreeSet::new();
            let mut visit_slot_bucket =
                |bucket: &SlotArgBucket, remaining: &mut usize| -> Result<(), Error> {
                    bucket.visit(arg_filter, &mut |idx| {
                        let id = self.slot_declarations[idx];
                        if seen.insert(id) {
                            check_candidate(id, remaining)?;
                        }
                        Ok(())
                    })
                };

            if matches!(subject, Key::Wildcard) || query_is_opaque_nf {
                // Open subject (`T`, `?0`, `AssociatedType`, empty `ErrorResult`,
                // or opaque `NormalForm`): visit all concrete slots for `trait_id`
                // plus its `BlanketList(trait_id)`.
                let start = nir::ImplSlotKey::new(
                    trait_id,
                    nir::ImplTypeHead::Nominal(DeclarationId {
                        package: 0,
                        local: 0,
                    }),
                );
                for (slot_key, bucket) in self.slot_arg_buckets.range(start..) {
                    if slot_key.trait_id != trait_id {
                        break;
                    }
                    visit_slot_bucket(bucket, remaining)?;
                }
                if let Some(blanket_bucket) = self.blanket_arg_buckets.get(&trait_id) {
                    visit_slot_bucket(blanket_bucket, remaining)?;
                }
            } else {
                if !query_slot.is_blanket() {
                    if let Some(slot_bucket) = self.slot_arg_buckets.get(&query_slot) {
                        visit_slot_bucket(slot_bucket, remaining)?;
                    }
                    // Preserve Tuple <-> Unit <-> Role::Tuple normal-form equivalence.
                    let is_tuple_like = matches!(
                        subject_term,
                        Term::Tuple(_) | Term::Primitive(nir::Primitive::Unit)
                    ) || matches!(
                        subject_term,
                        Term::NormalForm {
                            head,
                            sort: Sort::Type,
                            ..
                        } if self.is_tuple_nf_head(*head)
                    );
                    if is_tuple_like {
                        for extra_head in [
                            nir::ImplTypeHead::Tuple,
                            nir::ImplTypeHead::Primitive(nir::Primitive::Unit),
                        ] {
                            let extra_key = nir::ImplSlotKey::new(trait_id, extra_head);
                            if extra_key != query_slot
                                && let Some(bucket) = self.slot_arg_buckets.get(&extra_key)
                            {
                                visit_slot_bucket(bucket, remaining)?;
                            }
                        }
                        for meta in &self.nominal_layouts.normal_forms {
                            if matches!(meta.role, nir::normal_forms::Role::Tuple) {
                                let extra_key = nir::ImplSlotKey::new(
                                    trait_id,
                                    nir::ImplTypeHead::Nominal(meta.declaration),
                                );
                                if extra_key != query_slot
                                    && let Some(bucket) = self.slot_arg_buckets.get(&extra_key)
                                {
                                    visit_slot_bucket(bucket, remaining)?;
                                }
                            }
                        }
                    }
                }
                if let Some(blanket_bucket) = self.blanket_arg_buckets.get(&trait_id) {
                    visit_slot_bucket(blanket_bucket, remaining)?;
                }
                drop(visit_slot_bucket);
                if let Some(nf_indices) = self.normal_form_slots.get(&trait_id) {
                    for &idx in nf_indices {
                        let id = self.slot_declarations[idx];
                        if seen.insert(id) {
                            check_candidate(id, remaining)?;
                        }
                    }
                }
            }

            // Also consult open-interface supplemental bucket (`interface == None`), if any.
            if let Some(open_bucket) = self.buckets.get(&None) {
                let subject_disc = subject.discriminant();
                open_bucket.visit(subject_disc.as_ref(), ArgFilter::Any, &mut |id| {
                    if seen.insert(*id) {
                        check_candidate(*id, remaining)?;
                    }
                    Ok(())
                })?;
            }
        } else {
            let subject_disc = subject.discriminant();
            for bucket in self.buckets.values() {
                bucket.visit(subject_disc.as_ref(), ArgFilter::Any, &mut |id| {
                    check_candidate(*id, remaining)
                })?;
            }
        }
        candidates.sort_unstable();
        let declarations = candidates.into_iter().map(|(_, id)| id).collect();
        Ok(Candidates {
            identity: self.identity,
            declarations,
            revision: self.revision,
            fixed_interface,
        })
    }

    pub(crate) fn candidates_from_ids_metered(
        &self,
        ids: &[DeclarationId],
        subject: &Term,
        fixed_interface: bool,
        budget: &mut Budget,
    ) -> Result<Candidates, Error> {
        let max_depth = budget.max_depth;
        let remaining = &mut budget.steps;
        let subject_key = Key::with_fuel(subject, remaining, max_depth)?;
        let mut candidates = Vec::with_capacity(ids.len().min(8));
        for &id in ids {
            spend(remaining)?;
            let Some(entry) = self.entries.get(&id) else {
                continue;
            };
            if entry.key.compatible(&subject_key, remaining)? {
                candidates.push((std::cmp::Reverse(entry.precision), id));
            }
        }
        candidates.sort_unstable();
        let declarations = candidates.into_iter().map(|(_, id)| id).collect();
        Ok(Candidates {
            identity: self.identity,
            declarations,
            revision: self.revision,
            fixed_interface,
        })
    }

    /// Assessments are private to each candidate. No candidate may publish a
    /// substitution while a same/higher precision competitor remains pending.
    pub fn select(
        &self,
        candidates: &Candidates,
        mut assess: impl FnMut(&ImplementationHead) -> Applicability,
    ) -> Selection {
        if candidates.identity != self.identity || candidates.revision != self.revision {
            return Selection::StaleIndex;
        }
        if !candidates.fixed_interface {
            return Selection::UnresolvedInterface;
        }
        let mut levels: BTreeMap<(usize, usize), BTreeSet<DeclarationId>> = BTreeMap::new();
        for id in &candidates.declarations {
            let Some(entry) = self.entries.get(id) else {
                return Selection::InvalidCandidate(*id);
            };
            levels.entry(entry.precision).or_default().insert(*id);
        }
        for (_, ids) in levels.into_iter().rev() {
            let mut applicable = Vec::new();
            let mut pending = Vec::new();
            for id in ids {
                match assess(&self.entries[&id].head) {
                    Applicability::Applicable => applicable.push(id),
                    Applicability::Pending => pending.push(id),
                    Applicability::Excluded => {}
                }
            }
            if applicable.len() > 1 {
                return Selection::Conflict(applicable);
            }
            if !pending.is_empty() {
                return Selection::Deferred {
                    applicable,
                    pending,
                };
            }
            if let Some(id) = applicable.pop() {
                return Selection::Selected(id);
            }
        }
        Selection::NoApplicableCandidate
    }
}

fn hash_entry_header(sha: &mut nir::Sha256, entry: &Entry) {
    sha.update(&entry.head.declaration.package.to_le_bytes());
    sha.update(&entry.head.declaration.local.to_le_bytes());
    for phase in entry.phases {
        match phase {
            Some(id) => {
                sha.update(&[1]);
                sha.update(&id.package.to_le_bytes());
                sha.update(&id.local.to_le_bytes());
            }
            None => sha.update(&[0]),
        }
    }
    let header_repr = format!(
        "(impl-header (interface {:?}) (subject {}) (args {}) (params {:?}) (param-types {}) (reqs {}))",
        entry.head.interface,
        entry.head.subject,
        entry
            .head
            .interface_arguments
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" "),
        entry.head.type_parameters,
        entry
            .head
            .parameter_types
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" "),
        entry
            .head
            .requirements
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" "),
    );
    sha.update(&(header_repr.len() as u64).to_le_bytes());
    sha.update(header_repr.as_bytes());
}

#[derive(Clone, Debug)]
pub struct Candidates {
    identity: u64,
    declarations: Vec<DeclarationId>,
    revision: u64,
    fixed_interface: bool,
}

impl Candidates {
    pub fn declarations(&self) -> &[DeclarationId] {
        &self.declarations
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applicability {
    Applicable,
    Excluded,
    Pending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    StaleIndex,
    UnresolvedInterface,
    Selected(DeclarationId),
    Conflict(Vec<DeclarationId>),
    Deferred {
        applicable: Vec<DeclarationId>,
        pending: Vec<DeclarationId>,
    },
    NoApplicableCandidate,
    InvalidCandidate(DeclarationId),
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wildcard => f.write_str("(wildcard)"),
            Self::Leaf(ty) => write!(f, "(identity {ty})"),
            Self::Node(head, children) => {
                f.write_str("(structure ")?;
                match head {
                    Head::Nominal(id) => write!(f, "(nominal {id})")?,
                    Head::TraitObject(id) => write!(f, "(trait-object {id})")?,
                    Head::Tuple => f.write_str("tuple")?,
                    Head::Record(names) => {
                        f.write_str("(record")?;
                        for name in names {
                            write!(f, " {}", Term::String(name.clone().into()))?;
                        }
                        f.write_str(")")?;
                    }
                    Head::Optional => f.write_str("optional")?,
                    Head::Pointer => f.write_str("pointer")?,
                    Head::Lift => f.write_str("lift")?,
                    Head::ComptimeFunction => f.write_str("comptime-function")?,
                    Head::NormalFormFunction(collector) => {
                        f.write_str("normal-form-function (collector ")?;
                        match collector {
                            Some(index) => write!(f, "{index}")?,
                            None => f.write_str("none")?,
                        }
                        f.write_str(")")?
                    }
                    Head::UnsafeFunction => f.write_str("unsafe-function")?,
                    Head::PureFunction => f.write_str("pure-fn")?,
                    Head::Function(sorts) => {
                        f.write_str("(function")?;
                        for sort in sorts {
                            write!(f, " {sort}")?;
                        }
                        f.write_str(")")?;
                    }
                }
                for child in children {
                    write!(f, " {child}")?;
                }
                f.write_str(")")
            }
        }
    }
}

impl fmt::Display for Index {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(implementation-index (revision {})", self.revision)?;
        self.fmt_builtin_packages(f)?;
        self.fmt_nominal_layouts(f)?;
        for (id, domain) in &self.parameter_domains {
            write!(f, " (parameter-domain {id} {domain})")?;
        }
        for (id, domain) in &self.runtime_domains {
            write!(f, " (runtime-domain {id} {domain})")?;
        }
        for (id, entry) in &self.entries {
            write!(f, " (implementation (id {id}) (phases")?;
            for (phase, contribution) in ["runtime", "comptime"].into_iter().zip(entry.phases) {
                if let Some(contribution) = contribution {
                    write!(f, " ({phase} {contribution})")?;
                }
            }
            f.write_str(") (interface ")?;
            match entry.head.interface {
                Some(id) => write!(f, "{id}")?,
                None => f.write_str("open")?,
            }
            write!(
                f,
                ") (subject {}) (precision ({} {})) (key {}) (interface-arguments",
                entry.head.subject, entry.precision.0, entry.precision.1, entry.key
            )?;
            for arg in &entry.head.interface_arguments {
                write!(f, " {arg}")?;
            }
            f.write_str(") (type-parameters")?;
            for parameter in &entry.head.type_parameters {
                write!(f, " {parameter}")?;
            }
            f.write_str(") (parameter-types")?;
            for domain in &entry.head.parameter_types {
                write!(f, " {domain}")?;
            }
            f.write_str(") (requires")?;
            for requirement in &entry.head.requirements {
                write!(f, " {requirement}")?;
            }
            f.write_str("))")?;
        }
        for (id, entry) in &self.named_entries {
            write!(
                f,
                " (named-implementation (id {id}) (name {}) (interface ",
                nir::QuotedDisplay(&entry.name)
            )?;
            match entry.head.interface {
                Some(interface) => write!(f, "{interface}")?,
                None => f.write_str("open")?,
            }
            write!(f, ") (subject {}))", entry.head.subject)?;
        }
        f.write_str(")")
    }
}

impl fmt::Display for Candidates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(implementation-candidates (revision {}) (fixed-interface {}) (declarations",
            self.revision, self.fixed_interface
        )?;
        for id in &self.declarations {
            write!(f, " {id}")?;
        }
        f.write_str("))")
    }
}

impl fmt::Display for Selection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Selected(id) => write!(f, "(selected {id})"),
            Self::Conflict(ids) => {
                f.write_str("(conflict")?;
                for id in ids {
                    write!(f, " {id}")?;
                }
                f.write_str(")")
            }
            Self::Deferred {
                applicable,
                pending,
            } => {
                f.write_str("(deferred (applicable")?;
                for id in applicable {
                    write!(f, " {id}")?;
                }
                f.write_str(") (pending")?;
                for id in pending {
                    write!(f, " {id}")?;
                }
                f.write_str("))")
            }
            Self::NoApplicableCandidate => f.write_str("(no-applicable-candidate)"),
            Self::InvalidCandidate(id) => write!(f, "(invalid-candidate {id})"),
            Self::StaleIndex => f.write_str("(stale-index)"),
            Self::UnresolvedInterface => f.write_str("(unresolved-interface)"),
        }
    }
}
