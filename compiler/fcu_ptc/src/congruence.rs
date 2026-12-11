//! `TermId` / `TypeRef`-indexed E-graph & congruence closure engine.
//!
//! Strictly enforces `AGENTS.md` §5 invariants:
//! - `NormalForm` heads NEVER unfold (`Identity<u32> != u32`!).
//! - Injectivity decomposition (`F<T> == F<U> => T == U`) applies ONLY to injective
//!   structural/nominal constructors and explicitly declared/admitted injective normal-form heads.
//! - `TypeRef { core, env }` equality strictly requires BOTH `core` equivalence AND
//!   `RuntimeEnvId` equivalence (resolving `Hole` slots and preserving unreferenced env atoms).
//! - Finite inductive structural occurs check (`Pointer`, `Optional`, `Tuple`, `Record`,
//!   binder-free `Function`, `NormalFormRole::Tuple`), without false cycles on opaque heads.

use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{
    BigIntData, BitVecData, DeclId, DomainMarker, GlobalRuntimeId, NormalFormRole, Primitive,
    RuntimeAtom, RuntimeAtomKind, RuntimeEnvId, SemanticPool, Sort, SymId, TermData, TermId,
    TypeRef,
};
use smallvec::SmallVec;

use crate::context::{LocalPtcStack, PtcQueryWorld};
use crate::formula::{Budget, QueryOutcome};

/// Compact 32-bit E-graph node handle.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u32);

impl NodeId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Canonical key of an interned E-graph node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ENodeKey {
    /// A full runtime-dependent type or comptime-value term (`core` + `env`).
    Type(TypeRef),
    /// A resolved runtime identity atom (`Global`, `Rigid`, `Bound`, `Local`).
    RuntimeAtom(RuntimeAtomKey),
    /// A runtime field address projection `base.field_index`.
    RuntimeField { base: NodeId, field_index: u32 },
}

/// Canonical non-recursive runtime identity key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RuntimeAtomKey {
    Global(GlobalRuntimeId),
    Rigid(DeclId),
    Bound { depth: u32, param_index: u32 },
    Local { owner: u32, slot: u32 },
}

/// Structural / semantic head discriminator used for congruence, injectivity, and disjointness.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HeadKey {
    /// Concrete primitive type (excluding legacy `Primitive::Unit` for disjointness).
    Primitive(Primitive),
    DomainMarker(DomainMarker),
    Optional,
    Pointer,
    Lift,
    ComptimeFunction,
    UnsafeFunction,
    PureFunction,
    AbiFunction {
        abi: semantic_pool::AbiKind,
        variadic: bool,
    },
    NormalFormFunction(Option<u32>),
    Nominal {
        decl: DeclId,
        arity: u32,
    },
    TraitObject {
        interface: DeclId,
        arity: u32,
    },
    /// Declared normal-form constructor head (NEVER unfolds to its arguments!).
    NormalFormDeclared {
        head: DeclId,
        sort: Sort,
        arity: u32,
        injective: bool,
    },
    /// Unregistered / opaque normal-form head (NEVER unfolds, NOT injective, congruent only).
    NormalFormOpaque {
        head: DeclId,
        sort: Sort,
        arity: u32,
    },
    Tuple(u32),
    Record(SmallVec<[SymId; 4]>),
    Function(SmallVec<[Sort; 4]>),
    Closure(u32),
    ErrorResult,
    Computation,
    AssociatedType {
        interface: DeclId,
        member: DeclId,
        arity: u32,
    },
    AssociatedValue {
        interface: DeclId,
        member: DeclId,
        arity: u32,
    },
    ComptimeCall {
        decl: DeclId,
        ty_arity: u32,
        arg_arity: u32,
    },
    FieldType,
    TupleAppend,
    RuntimeField(u32),
    /// Concrete value discriminants (distinct values conflict immediately).
    ValUnit,
    ValBool(bool),
    ValChar(char),
    ValInt(BigIntData),
    ValBitVec(BitVecData),
    ValString(SymId),
    ValSymbol(SymId),
    ValTuple(u32),
    ValNominal {
        ty: TermId,
        variant: Option<u32>,
        arity: u32,
    },
    /// Concrete runtime identity atoms (`Global` and `Local` are mutually distinct).
    RuntimeGlobal(GlobalRuntimeId),
    RuntimeLocal {
        owner: u32,
        slot: u32,
    },
}

impl HeadKey {
    /// Whether two distinct `HeadKey`s of this kind are provably disjoint constructors/values.
    pub fn is_disjoint_constructor(&self) -> bool {
        match self {
            Self::Primitive(Primitive::Unit) => false,
            Self::Primitive(_)
            | Self::DomainMarker(_)
            | Self::Optional
            | Self::Pointer
            | Self::Lift
            | Self::ComptimeFunction
            | Self::UnsafeFunction
            | Self::PureFunction
            | Self::AbiFunction { .. }
            | Self::NormalFormFunction(_)
            | Self::Nominal { .. }
            | Self::TraitObject { .. }
            | Self::NormalFormDeclared { .. }
            | Self::Tuple(_)
            | Self::Record(_)
            | Self::Function(_)
            | Self::Closure(_)
            | Self::ValUnit
            | Self::ValBool(_)
            | Self::ValChar(_)
            | Self::ValInt(_)
            | Self::ValBitVec(_)
            | Self::ValString(_)
            | Self::ValSymbol(_)
            | Self::ValTuple(_)
            | Self::ValNominal { .. }
            | Self::RuntimeGlobal(_)
            | Self::RuntimeLocal { .. } => true,
            // Non-empty ErrorResult and non-empty Computation are disjoint from closed non-row types
            // and strictly disjoint from each other!
            Self::ErrorResult | Self::Computation => true,
            // Opaque/unregistered normal forms, projections, and calls never force false disjointness.
            Self::NormalFormOpaque { .. }
            | Self::AssociatedType { .. }
            | Self::AssociatedValue { .. }
            | Self::ComptimeCall { .. }
            | Self::FieldType
            | Self::TupleAppend
            | Self::RuntimeField(_) => false,
        }
    }

    /// Whether two nodes with this identical `HeadKey` in the same class decompose
    /// their children pairwise (`H<A1..An> == H<B1..Bn> => Ai == Bi`).
    pub fn is_injective(&self) -> bool {
        match self {
            Self::Optional
            | Self::Pointer
            | Self::Lift
            | Self::ComptimeFunction
            | Self::UnsafeFunction
            | Self::PureFunction
            | Self::AbiFunction { .. }
            | Self::NormalFormFunction(_)
            | Self::Nominal { .. }
            | Self::TraitObject { .. }
            | Self::Tuple(_)
            | Self::Record(_)
            | Self::Function(_)
            | Self::Closure(_)
            | Self::ValTuple(_)
            | Self::ValNominal { .. } => true,
            Self::NormalFormDeclared { injective, .. } => *injective,
            _ => false,
        }
    }

    /// Whether forward congruence (`Ai == Bi => H<A1..An> == H<B1..Bn>`) applies.
    pub fn is_congruent(&self) -> bool {
        !matches!(
            self,
            Self::Primitive(_)
                | Self::DomainMarker(_)
                | Self::ErrorResult
                | Self::Computation
                | Self::ValUnit
                | Self::ValBool(_)
                | Self::ValChar(_)
                | Self::ValInt(_)
                | Self::ValBitVec(_)
                | Self::ValString(_)
                | Self::ValSymbol(_)
                | Self::RuntimeGlobal(_)
                | Self::RuntimeLocal { .. }
        )
    }

    /// Whether this constructor participates in the finite structural occurs check.
    pub fn is_inductive_structural(&self, is_tuple_nf: bool) -> bool {
        match self {
            Self::Pointer
            | Self::Optional
            | Self::Tuple(_)
            | Self::Record(_)
            | Self::Function(_) => true,
            Self::NormalFormDeclared { .. } => is_tuple_nf,
            _ => false,
        }
    }

    /// Whether `self` and `other` are provably incompatible heads when in the same class.
    pub fn conflicts_with(&self, other: &Self) -> bool {
        if self == other {
            return false;
        }
        if !self.is_disjoint_constructor() || !other.is_disjoint_constructor() {
            return false;
        }
        // `NormalFormDeclared(Tuple)` and legacy `Tuple(n)` can denote the same tuple shape;
        // do not falsely refute between them unless handled explicitly elsewhere.
        match (self, other) {
            (Self::NormalFormDeclared { .. }, Self::Tuple(_))
            | (Self::Tuple(_), Self::NormalFormDeclared { .. }) => false,
            // Compare Nominal / NormalFormDeclared ignoring only `injective` flag (same decl means same head).
            (
                Self::NormalFormDeclared {
                    head: h1,
                    sort: s1,
                    arity: a1,
                    ..
                },
                Self::NormalFormDeclared {
                    head: h2,
                    sort: s2,
                    arity: a2,
                    ..
                },
            ) => h1 != h2 || s1 != s2 || a1 != a2,
            // `ErrorResult` is NEVER equal to `Computation` or any non-ErrorResult closed constructor.
            // Two `ErrorResult`s have `self == other` above and are handled by `rows.rs`.
            _ => true,
        }
    }
}

/// Stored metadata for one E-graph node.
#[derive(Clone, Debug)]
pub struct ENode {
    pub key: ENodeKey,
    pub head: Option<HeadKey>,
    pub children: SmallVec<[NodeId; 4]>,
    /// Extra runtime environment atoms not already referenced by a `Hole` inside `core`.
    pub extra_env: SmallVec<[NodeId; 2]>,
    pub is_tuple_nf: bool,
}

/// Reason why the E-graph became inconsistent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EGraphConflict {
    /// Two provably distinct constructors, values, or runtime identities merged.
    ConstructorClash(NodeId, NodeId),
    /// An explicitly asserted disequality `a != b` was violated (`find(a) == find(b)`).
    DisequalityViolated(NodeId, NodeId),
    /// Finite inductive structural cycle detected (e.g., `T == *T` or `T == ?T`).
    OccursCycle(NodeId),
}

/// Congruence closure E-graph operating directly over `TypeRef` / `TermId`.
#[derive(Clone, Debug, Default)]
pub struct EGraph {
    nodes: Vec<ENode>,
    node_map: FxHashMap<ENodeKey, NodeId>,
    parent: Vec<u32>,
    rank: Vec<u8>,
    /// Explicitly asserted disequalities `(a, b)`.
    diseqs: Vec<(NodeId, NodeId)>,
    /// Pending union worklist.
    pending_unions: Vec<(NodeId, NodeId)>,
}

impl EGraph {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    #[inline]
    pub fn node(&self, id: NodeId) -> &ENode {
        &self.nodes[id.index()]
    }

    #[inline]
    pub fn find(&self, mut id: NodeId) -> NodeId {
        while self.parent[id.index()] != id.0 {
            id = NodeId(self.parent[id.index()]);
        }
        id
    }

    #[inline]
    pub fn find_mut(&mut self, id: NodeId) -> NodeId {
        let root = self.find(id);
        let mut cur = id;
        while self.parent[cur.index()] != root.0 {
            let next = NodeId(self.parent[cur.index()]);
            self.parent[cur.index()] = root.0;
            cur = next;
        }
        root
    }

    #[inline]
    pub fn same_class(&self, a: NodeId, b: NodeId) -> bool {
        self.find(a) == self.find(b)
    }

    /// Return all nodes currently in `root`'s equivalence class in deterministic `NodeId` order.
    pub fn class_members(&self, target: NodeId) -> SmallVec<[NodeId; 8]> {
        let root = self.find(target);
        let mut members = SmallVec::new();
        for i in 0..self.nodes.len() {
            let n = NodeId(i as u32);
            if self.find(n) == root {
                members.push(n);
            }
        }
        members
    }

    /// Check whether `a` and `b` are provably distinct in the current E-graph state
    /// (via explicit disequality or disjoint constructor/value heads in their classes).
    pub fn are_provably_distinct(&self, a: NodeId, b: NodeId) -> bool {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb {
            return false;
        }
        for &(da, db) in &self.diseqs {
            let rda = self.find(da);
            let rdb = self.find(db);
            if (rda == ra && rdb == rb) || (rda == rb && rdb == ra) {
                return true;
            }
        }
        let ma = self.class_members(ra);
        let mb = self.class_members(rb);
        for &na in &ma {
            let Some(ha) = &self.nodes[na.index()].head else {
                continue;
            };
            if !ha.is_disjoint_constructor() {
                continue;
            }
            for &nb in &mb {
                let Some(hb) = &self.nodes[nb.index()].head else {
                    continue;
                };
                if ha.conflicts_with(hb) {
                    return true;
                }
            }
        }
        false
    }

    /// Intern a closed `TermId` (`RuntimeEnvId::EMPTY`).
    pub fn intern_term<W: PtcQueryWorld + ?Sized>(
        &mut self,
        world: &mut W,
        stack: &LocalPtcStack,
        term: TermId,
        budget: &mut Budget,
    ) -> Result<NodeId, QueryOutcome> {
        self.intern_type_ref(world, stack, TypeRef::from_closed(term), budget)
    }

    /// Intern a full runtime-dependent [`TypeRef`] (`core` + `env`).
    pub fn intern_type_ref<W: PtcQueryWorld + ?Sized>(
        &mut self,
        world: &mut W,
        stack: &LocalPtcStack,
        ty: TypeRef,
        budget: &mut Budget,
    ) -> Result<NodeId, QueryOutcome> {
        self.intern_type_ref_inner(world, stack, ty, budget, 0)
    }

    fn alloc_node(&mut self, node: ENode) -> NodeId {
        let id = NodeId(self.nodes.len() as u32);
        let key = node.key;
        self.nodes.push(node);
        self.parent.push(id.0);
        self.rank.push(0);
        self.node_map.insert(key, id);
        id
    }

    fn intern_runtime_atom_entry(
        &mut self,
        atoms: &[RuntimeAtom],
        idx: usize,
        budget: &mut Budget,
        depth: usize,
    ) -> Result<NodeId, QueryOutcome> {
        budget.tick()?;
        if depth > 64 || idx >= atoms.len() {
            // Unresolvable out-of-range hole stays as an opaque bound node.
            let key = ENodeKey::RuntimeAtom(RuntimeAtomKey::Bound {
                depth: u32::MAX,
                param_index: idx as u32,
            });
            if let Some(&id) = self.node_map.get(&key) {
                return Ok(id);
            }
            return Ok(self.alloc_node(ENode {
                key,
                head: None,
                children: SmallVec::new(),
                extra_env: SmallVec::new(),
                is_tuple_nf: false,
            }));
        }
        match atoms[idx].as_entry() {
            RuntimeAtomKind::Global(g) => Ok(self.intern_runtime_global(g)),
            RuntimeAtomKind::Rigid(d) => {
                let key = ENodeKey::RuntimeAtom(RuntimeAtomKey::Rigid(d));
                if let Some(&id) = self.node_map.get(&key) {
                    return Ok(id);
                }
                Ok(self.alloc_node(ENode {
                    key,
                    head: None,
                    children: SmallVec::new(),
                    extra_env: SmallVec::new(),
                    is_tuple_nf: false,
                }))
            }
            RuntimeAtomKind::Bound { depth, param_index } => {
                let key = ENodeKey::RuntimeAtom(RuntimeAtomKey::Bound { depth, param_index });
                if let Some(&id) = self.node_map.get(&key) {
                    return Ok(id);
                }
                Ok(self.alloc_node(ENode {
                    key,
                    head: None,
                    children: SmallVec::new(),
                    extra_env: SmallVec::new(),
                    is_tuple_nf: false,
                }))
            }
            RuntimeAtomKind::Local { owner, slot } => {
                let key = ENodeKey::RuntimeAtom(RuntimeAtomKey::Local { owner, slot });
                if let Some(&id) = self.node_map.get(&key) {
                    return Ok(id);
                }
                Ok(self.alloc_node(ENode {
                    key,
                    head: Some(HeadKey::RuntimeLocal { owner, slot }),
                    children: SmallVec::new(),
                    extra_env: SmallVec::new(),
                    is_tuple_nf: false,
                }))
            }
            RuntimeAtomKind::Field {
                base_index,
                field_index,
            } => {
                let base =
                    self.intern_runtime_atom_entry(atoms, base_index as usize, budget, depth + 1)?;
                let key = ENodeKey::RuntimeField { base, field_index };
                if let Some(&id) = self.node_map.get(&key) {
                    return Ok(id);
                }
                Ok(self.alloc_node(ENode {
                    key,
                    head: Some(HeadKey::RuntimeField(field_index)),
                    children: SmallVec::from_slice(&[base]),
                    extra_env: SmallVec::new(),
                    is_tuple_nf: false,
                }))
            }
        }
    }

    fn intern_runtime_global(&mut self, g: GlobalRuntimeId) -> NodeId {
        let key = ENodeKey::RuntimeAtom(RuntimeAtomKey::Global(g));
        if let Some(&id) = self.node_map.get(&key) {
            return id;
        }
        self.alloc_node(ENode {
            key,
            head: Some(HeadKey::RuntimeGlobal(g)),
            children: SmallVec::new(),
            extra_env: SmallVec::new(),
            is_tuple_nf: false,
        })
    }

    fn intern_type_ref_inner<W: PtcQueryWorld + ?Sized>(
        &mut self,
        world: &mut W,
        stack: &LocalPtcStack,
        ty: TypeRef,
        budget: &mut Budget,
        depth: usize,
    ) -> Result<NodeId, QueryOutcome> {
        budget.tick()?;
        if depth > budget.max_depth.max(64) {
            return Err(QueryOutcome::BudgetExhausted);
        }

        let data = world.pool().view(ty.core);

        // Resolve runtime holes and canonical global runtime singletons directly to unified
        // runtime identity nodes so `Hole(i)` under `[Global(0)]` matches `RuntimeGlobal(0)`!
        match &data {
            TermData::Hole {
                index,
                sort: Sort::Runtime,
            } if ty.env != RuntimeEnvId::EMPTY => {
                let atoms = world.pool().env_atoms(ty.env);
                return self.intern_runtime_atom_entry(&atoms, *index as usize, budget, depth + 1);
            }
            TermData::RuntimeGlobal(g) => {
                return Ok(self.intern_runtime_global(*g));
            }
            TermData::RuntimeField { base, field_index } => {
                let base_node = self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: *base,
                        env: ty.env,
                    },
                    budget,
                    depth + 1,
                )?;
                let key = ENodeKey::RuntimeField {
                    base: base_node,
                    field_index: *field_index,
                };
                if let Some(&id) = self.node_map.get(&key) {
                    return Ok(id);
                }
                return Ok(self.alloc_node(ENode {
                    key,
                    head: Some(HeadKey::RuntimeField(*field_index)),
                    children: SmallVec::from_slice(&[base_node]),
                    extra_env: SmallVec::new(),
                    is_tuple_nf: false,
                }));
            }
            _ => {}
        }

        let key = ENodeKey::Type(ty);
        if let Some(&existing) = self.node_map.get(&key) {
            return Ok(existing);
        }

        // Compute any unreferenced runtime env atoms so distinct envs on the same core
        // NEVER falsely equate even when `core` does not explicitly contain `Hole` nodes.
        let mut extra_env: SmallVec<[NodeId; 2]> = SmallVec::new();
        if ty.env != RuntimeEnvId::EMPTY {
            let referenced = collect_referenced_runtime_holes(world.pool(), ty.core);
            let atoms = world.pool().env_atoms(ty.env);
            for i in 0..atoms.len() {
                if !referenced.contains(&(i as u16)) {
                    let atom_node = self.intern_runtime_atom_entry(&atoms, i, budget, depth + 1)?;
                    extra_env.push(atom_node);
                }
            }
        }

        let env = ty.env;
        let child_env_for = |pool: &SemanticPool, child: TermId| -> RuntimeEnvId {
            if env != RuntimeEnvId::EMPTY
                && !collect_referenced_runtime_holes(pool, child).is_empty()
            {
                env
            } else {
                RuntimeEnvId::EMPTY
            }
        };
        let mut children: SmallVec<[NodeId; 4]> = SmallVec::new();
        let mut is_tuple_nf = false;

        let head = match data {
            TermData::Primitive(p) => Some(HeadKey::Primitive(p)),
            TermData::DomainMarker(m) => Some(HeadKey::DomainMarker(m)),
            TermData::Optional(inner) => {
                let cenv = child_env_for(world.pool(), inner);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: inner,
                        env: cenv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::Optional)
            }
            TermData::Pointer(inner) => {
                let cenv = child_env_for(world.pool(), inner);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: inner,
                        env: cenv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::Pointer)
            }
            TermData::Lift(inner) => {
                let cenv = child_env_for(world.pool(), inner);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: inner,
                        env: cenv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::Lift)
            }
            TermData::ComptimeFunction(inner) => {
                let cenv = child_env_for(world.pool(), inner);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: inner,
                        env: cenv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::ComptimeFunction)
            }
            TermData::UnsafeFunction(inner) => {
                let cenv = child_env_for(world.pool(), inner);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: inner,
                        env: cenv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::UnsafeFunction)
            }
            TermData::PureFunction(inner) => {
                let cenv = child_env_for(world.pool(), inner);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: inner,
                        env: cenv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::PureFunction)
            }
            TermData::AbiFunction {
                abi,
                variadic,
                inner,
            } => {
                let cenv = child_env_for(world.pool(), inner);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: inner,
                        env: cenv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::AbiFunction { abi, variadic })
            }
            TermData::NormalFormFunction {
                inner,
                collector_index,
            } => {
                let cenv = child_env_for(world.pool(), inner);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: inner,
                        env: cenv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::NormalFormFunction(collector_index))
            }
            TermData::Nominal { decl, args } => {
                let arity = args.len() as u32;
                for arg in args {
                    let cenv = child_env_for(world.pool(), arg);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: arg,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                Some(HeadKey::Nominal { decl, arity })
            }
            TermData::TraitObject { interface, args } => {
                let arity = args.len() as u32;
                for arg in args {
                    let cenv = child_env_for(world.pool(), arg);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: arg,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                Some(HeadKey::TraitObject { interface, arity })
            }
            TermData::NormalForm { head, sort, args } => {
                let arity = args.len() as u32;
                for arg in args {
                    let cenv = child_env_for(world.pool(), arg);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: arg,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                let role = world.normal_form_role(head);
                is_tuple_nf = role == Some(NormalFormRole::Tuple);
                let injective = world.is_injective_normal_form_head(head)
                    || stack.admitted_injective().contains(&head);
                let declared = role.is_some()
                    || injective
                    || world.is_congruent_normal_form_head(head)
                    || stack.admitted_congruence().contains(&head);
                // NEVER unfolds `NormalForm` heads!
                if declared {
                    Some(HeadKey::NormalFormDeclared {
                        head,
                        sort,
                        arity,
                        injective,
                    })
                } else {
                    Some(HeadKey::NormalFormOpaque { head, sort, arity })
                }
            }
            TermData::Tuple(items) => {
                let arity = items.len() as u32;
                for item in items {
                    let cenv = child_env_for(world.pool(), item);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: item,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                Some(HeadKey::Tuple(arity))
            }
            TermData::Record(fields) => {
                let mut names = SmallVec::with_capacity(fields.len());
                for (name, field_ty) in fields {
                    names.push(name);
                    let cenv = child_env_for(world.pool(), field_ty);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: field_ty,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                Some(HeadKey::Record(names))
            }
            TermData::Function { params, result } => {
                let has_bound = term_has_bound(world.pool(), ty.core);
                if !has_bound {
                    let mut sorts = SmallVec::with_capacity(params.len());
                    for p in params {
                        sorts.push(p.sort);
                        let cenv = child_env_for(world.pool(), p.ty);
                        children.push(self.intern_type_ref_inner(
                            world,
                            stack,
                            TypeRef {
                                core: p.ty,
                                env: cenv,
                            },
                            budget,
                            depth + 1,
                        )?);
                    }
                    let renv = child_env_for(world.pool(), result);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: result,
                            env: renv,
                        },
                        budget,
                        depth + 1,
                    )?);
                    Some(HeadKey::Function(sorts))
                } else {
                    None
                }
            }
            TermData::Closure {
                environment,
                signature,
            } => {
                let arity = environment.len() as u32;
                for cap in environment {
                    let cenv = child_env_for(world.pool(), cap);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: cap,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                let senv = child_env_for(world.pool(), signature);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: signature,
                        env: senv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::Closure(arity))
            }
            TermData::ErrorResult { errors, result } => {
                if errors.is_empty() {
                    let renv = child_env_for(world.pool(), result);
                    return self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: result,
                            env: renv,
                        },
                        budget,
                        depth + 1,
                    );
                }
                for err in errors {
                    let cenv = child_env_for(world.pool(), err);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: err,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                let renv = child_env_for(world.pool(), result);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: result,
                        env: renv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::ErrorResult)
            }
            TermData::Computation { effects, result } => {
                if effects.is_empty() {
                    let renv = child_env_for(world.pool(), result);
                    return self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: result,
                            env: renv,
                        },
                        budget,
                        depth + 1,
                    );
                }
                for op in effects {
                    for arg in op.args {
                        let cenv = child_env_for(world.pool(), arg);
                        children.push(self.intern_type_ref_inner(
                            world,
                            stack,
                            TypeRef {
                                core: arg,
                                env: cenv,
                            },
                            budget,
                            depth + 1,
                        )?);
                    }
                }
                let renv = child_env_for(world.pool(), result);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: result,
                        env: renv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::Computation)
            }
            TermData::AssociatedType {
                interface,
                member,
                subject,
                args,
            } => {
                let arity = args.len() as u32;
                let senv = child_env_for(world.pool(), subject);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: subject,
                        env: senv,
                    },
                    budget,
                    depth + 1,
                )?);
                for arg in args {
                    let cenv = child_env_for(world.pool(), arg);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: arg,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                Some(HeadKey::AssociatedType {
                    interface,
                    member,
                    arity,
                })
            }
            TermData::AssociatedValue {
                interface,
                member,
                subject,
                args,
            } => {
                let arity = args.len() as u32;
                let senv = child_env_for(world.pool(), subject);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: subject,
                        env: senv,
                    },
                    budget,
                    depth + 1,
                )?);
                for arg in args {
                    let cenv = child_env_for(world.pool(), arg);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: arg,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                Some(HeadKey::AssociatedValue {
                    interface,
                    member,
                    arity,
                })
            }
            TermData::ComptimeCall {
                decl,
                type_args,
                args,
                ..
            } => {
                let ty_arity = type_args.len() as u32;
                let arg_arity = args.len() as u32;
                for arg in type_args {
                    let cenv = child_env_for(world.pool(), arg);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: arg,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                for arg in args {
                    let cenv = child_env_for(world.pool(), arg);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: arg,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                Some(HeadKey::ComptimeCall {
                    decl,
                    ty_arity,
                    arg_arity,
                })
            }
            TermData::FieldType { subject, field } => {
                let senv = child_env_for(world.pool(), subject);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: subject,
                        env: senv,
                    },
                    budget,
                    depth + 1,
                )?);
                let fenv = child_env_for(world.pool(), field);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: field,
                        env: fenv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::FieldType)
            }
            TermData::TupleAppend { tuple, element } => {
                let tenv = child_env_for(world.pool(), tuple);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: tuple,
                        env: tenv,
                    },
                    budget,
                    depth + 1,
                )?);
                let eenv = child_env_for(world.pool(), element);
                children.push(self.intern_type_ref_inner(
                    world,
                    stack,
                    TypeRef {
                        core: element,
                        env: eenv,
                    },
                    budget,
                    depth + 1,
                )?);
                Some(HeadKey::TupleAppend)
            }
            TermData::ValUnit => Some(HeadKey::ValUnit),
            TermData::ValBool(b) => Some(HeadKey::ValBool(b)),
            TermData::ValChar(c) => Some(HeadKey::ValChar(c)),
            TermData::ValInt(n) => Some(HeadKey::ValInt(n)),
            TermData::ValBitVec(bv) => Some(HeadKey::ValBitVec(bv)),
            TermData::ValString(s) => Some(HeadKey::ValString(s)),
            TermData::ValSymbol(s) => Some(HeadKey::ValSymbol(s)),
            TermData::ValTuple(items) => {
                let arity = items.len() as u32;
                for item in items {
                    let cenv = child_env_for(world.pool(), item);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: item,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                Some(HeadKey::ValTuple(arity))
            }
            TermData::ValNominal {
                ty: nom_ty,
                variant,
                fields,
            } => {
                let arity = fields.len() as u32;
                for field in fields {
                    let cenv = child_env_for(world.pool(), field);
                    children.push(self.intern_type_ref_inner(
                        world,
                        stack,
                        TypeRef {
                            core: field,
                            env: cenv,
                        },
                        budget,
                        depth + 1,
                    )?);
                }
                Some(HeadKey::ValNominal {
                    ty: nom_ty,
                    variant,
                    arity,
                })
            }
            // Rigid variables, unresolved holes, bound vars, and opaque forms have no constructor head.
            _ => None,
        };

        Ok(self.alloc_node(ENode {
            key,
            head,
            children,
            extra_env,
            is_tuple_nf,
        }))
    }

    /// Queue an equality `a == b`.
    #[inline]
    pub fn union(&mut self, a: NodeId, b: NodeId) {
        if self.find(a) != self.find(b) {
            self.pending_unions.push((a, b));
        }
    }

    /// Record an explicit disequality `a != b`.
    #[inline]
    pub fn add_diseq(&mut self, a: NodeId, b: NodeId) {
        self.diseqs.push((a, b));
    }

    fn raw_union(&mut self, a: NodeId, b: NodeId) -> bool {
        let ra = self.find_mut(a);
        let rb = self.find_mut(b);
        if ra == rb {
            return false;
        }
        let rank_a = self.rank[ra.index()];
        let rank_b = self.rank[rb.index()];
        if rank_a < rank_b {
            self.parent[ra.index()] = rb.0;
        } else if rank_a > rank_b {
            self.parent[rb.index()] = ra.0;
        } else {
            // Deterministic tie-break: smaller NodeId becomes root.
            if ra.0 < rb.0 {
                self.parent[rb.index()] = ra.0;
                self.rank[ra.index()] = rank_a.saturating_add(1);
            } else {
                self.parent[ra.index()] = rb.0;
                self.rank[rb.index()] = rank_b.saturating_add(1);
            }
        }
        true
    }

    /// Close the E-graph under congruence, injective head decomposition, constructor clash,
    /// explicit disequalities, and finite structural occurs check.
    pub fn propagate(
        &mut self,
        budget: &mut Budget,
    ) -> Result<Result<(), EGraphConflict>, QueryOutcome> {
        loop {
            // 1. Drain pending unions.
            while let Some((a, b)) = self.pending_unions.pop() {
                budget.tick()?;
                self.raw_union(a, b);
            }

            // 2. Check explicit disequalities immediately.
            for &(a, b) in &self.diseqs {
                budget.tick()?;
                if self.find(a) == self.find(b) {
                    return Ok(Err(EGraphConflict::DisequalityViolated(a, b)));
                }
            }

            // 3. Group nodes by equivalence class root for constructor clash & injectivity.
            let n = self.nodes.len();
            let mut classes: FxHashMap<NodeId, SmallVec<[NodeId; 4]>> = FxHashMap::default();
            for i in 0..n {
                budget.tick()?;
                let id = NodeId(i as u32);
                let root = self.find(id);
                classes.entry(root).or_default().push(id);
            }

            // 3a. Constructor clash + injectivity decomposition within each class.
            let mut derived_unions = false;
            for members in classes.values() {
                if members.len() <= 1 {
                    continue;
                }
                for idx_a in 0..members.len() {
                    let na = members[idx_a];
                    let Some(ha) = self.nodes[na.index()].head.as_ref() else {
                        continue;
                    };
                    for &nb in &members[idx_a + 1..] {
                        budget.tick()?;
                        let Some(hb) = self.nodes[nb.index()].head.as_ref() else {
                            continue;
                        };
                        if ha.conflicts_with(hb) {
                            return Ok(Err(EGraphConflict::ConstructorClash(na, nb)));
                        }
                        if ha == hb && ha.is_injective() {
                            let ca = &self.nodes[na.index()].children;
                            let cb = &self.nodes[nb.index()].children;
                            if ca.len() == cb.len() {
                                for (&c1, &c2) in ca.iter().zip(cb.iter()) {
                                    if self.find(c1) != self.find(c2) {
                                        self.pending_unions.push((c1, c2));
                                        derived_unions = true;
                                    }
                                }
                            }
                            let ea = &self.nodes[na.index()].extra_env;
                            let eb = &self.nodes[nb.index()].extra_env;
                            if ea.len() == eb.len() {
                                for (&e1, &e2) in ea.iter().zip(eb.iter()) {
                                    if self.find(e1) != self.find(e2) {
                                        self.pending_unions.push((e1, e2));
                                        derived_unions = true;
                                    }
                                }
                            } else {
                                // Same core/constructor but incompatible runtime env arity.
                                return Ok(Err(EGraphConflict::ConstructorClash(na, nb)));
                            }
                        }
                    }
                }
            }

            // 4. Forward congruence closure: nodes with identical congruent head and
            //    identical child roots (and extra_env roots) merge!
            #[derive(PartialEq, Eq, Hash)]
            struct SigKey<'a> {
                head: &'a HeadKey,
                child_roots: SmallVec<[NodeId; 4]>,
                env_roots: SmallVec<[NodeId; 2]>,
            }
            let mut sig_table: FxHashMap<SigKey<'_>, NodeId> = FxHashMap::default();
            for i in 0..n {
                budget.tick()?;
                let id = NodeId(i as u32);
                let node = &self.nodes[i];
                let Some(head) = node.head.as_ref() else {
                    continue;
                };
                if !head.is_congruent() {
                    continue;
                }
                let child_roots: SmallVec<[NodeId; 4]> =
                    node.children.iter().map(|&c| self.find(c)).collect();
                let env_roots: SmallVec<[NodeId; 2]> =
                    node.extra_env.iter().map(|&e| self.find(e)).collect();
                let sig = SigKey {
                    head,
                    child_roots,
                    env_roots,
                };
                if let Some(&prev) = sig_table.get(&sig) {
                    if self.find(prev) != self.find(id) {
                        self.pending_unions.push((prev, id));
                        derived_unions = true;
                    }
                } else {
                    sig_table.insert(sig, id);
                }
            }

            if derived_unions || !self.pending_unions.is_empty() {
                continue;
            }

            // 5. Finite inductive structural occurs check across class graph.
            //    Detects cycles like `T == *T`, `T == ?T`, `T == (T, u32)`.
            let mut state: FxHashMap<NodeId, u8> = FxHashMap::default(); // 0=unvisited, 1=visiting, 2=done
            let roots: Vec<NodeId> = {
                let mut r: Vec<NodeId> = classes.keys().copied().collect();
                r.sort_unstable();
                r
            };
            for root in roots {
                if state.get(&root).copied().unwrap_or(0) != 0 {
                    continue;
                }
                if let Some(cycle_node) =
                    self.check_inductive_cycle(root, &classes, &mut state, budget)?
                {
                    return Ok(Err(EGraphConflict::OccursCycle(cycle_node)));
                }
            }

            return Ok(Ok(()));
        }
    }

    fn check_inductive_cycle(
        &self,
        start: NodeId,
        classes: &FxHashMap<NodeId, SmallVec<[NodeId; 4]>>,
        state: &mut FxHashMap<NodeId, u8>,
        budget: &mut Budget,
    ) -> Result<Option<NodeId>, QueryOutcome> {
        // Explicit stack for iterative 3-color DFS (no stack overflow).
        let mut stack: Vec<(NodeId, bool)> = vec![(start, false)];
        while let Some((root, leaving)) = stack.pop() {
            budget.tick()?;
            if leaving {
                state.insert(root, 2);
                continue;
            }
            match state.get(&root).copied().unwrap_or(0) {
                2 => continue,
                1 => return Ok(Some(root)),
                _ => {}
            }
            state.insert(root, 1);
            stack.push((root, true));
            if let Some(members) = classes.get(&root) {
                for &member in members {
                    let node = &self.nodes[member.index()];
                    let Some(head) = node.head.as_ref() else {
                        continue;
                    };
                    if !head.is_inductive_structural(node.is_tuple_nf) {
                        continue;
                    }
                    for &child in &node.children {
                        let cr = self.find(child);
                        match state.get(&cr).copied().unwrap_or(0) {
                            1 => return Ok(Some(cr)),
                            0 => stack.push((cr, false)),
                            _ => {}
                        }
                    }
                }
            }
        }
        Ok(None)
    }
}

fn collect_referenced_runtime_holes(pool: &SemanticPool, root: TermId) -> FxHashSet<u16> {
    let mut holes = FxHashSet::default();
    let mut stack = vec![root];
    let mut steps = 0usize;
    while let Some(id) = stack.pop() {
        steps += 1;
        if steps > 4096 {
            break;
        }
        match pool.view(id) {
            TermData::Hole {
                index,
                sort: Sort::Runtime,
            } => {
                holes.insert(index);
            }
            TermData::Optional(x)
            | TermData::Pointer(x)
            | TermData::Lift(x)
            | TermData::ComptimeFunction(x)
            | TermData::UnsafeFunction(x)
            | TermData::PureFunction(x)
            | TermData::AbiFunction { inner: x, .. }
            | TermData::NormalFormFunction { inner: x, .. }
            | TermData::RuntimeField { base: x, .. } => stack.push(x),
            TermData::Nominal { args, .. }
            | TermData::TraitObject { args, .. }
            | TermData::NormalForm { args, .. }
            | TermData::Tuple(args)
            | TermData::ValTuple(args) => stack.extend(args),
            TermData::Function { params, result } => {
                stack.push(result);
                for p in params {
                    stack.push(p.ty);
                }
            }
            TermData::ErrorResult { errors, result } => {
                stack.push(result);
                stack.extend(errors);
            }
            TermData::Computation { effects, result } => {
                stack.push(result);
                for op in effects {
                    stack.extend(op.args);
                }
            }
            TermData::Closure {
                environment,
                signature,
            } => {
                stack.push(signature);
                stack.extend(environment);
            }
            TermData::Record(fields) | TermData::ValRecord(fields) => {
                for (_, ty) in fields {
                    stack.push(ty);
                }
            }
            TermData::AssociatedType { subject, args, .. }
            | TermData::AssociatedValue { subject, args, .. } => {
                stack.push(subject);
                stack.extend(args);
            }
            TermData::ComptimeCall {
                ty,
                type_args,
                args,
                ..
            } => {
                stack.push(ty);
                stack.extend(type_args);
                stack.extend(args);
            }
            TermData::ValNominal { ty, fields, .. } => {
                stack.push(ty);
                stack.extend(fields);
            }
            _ => {}
        }
    }
    holes
}

fn term_has_bound(pool: &SemanticPool, root: TermId) -> bool {
    let mut stack = vec![root];
    let mut steps = 0usize;
    while let Some(id) = stack.pop() {
        steps += 1;
        if steps > 4096 {
            return true;
        }
        match pool.view(id) {
            TermData::Bound { .. } => return true,
            TermData::Optional(x)
            | TermData::Pointer(x)
            | TermData::Lift(x)
            | TermData::ComptimeFunction(x)
            | TermData::UnsafeFunction(x)
            | TermData::PureFunction(x)
            | TermData::AbiFunction { inner: x, .. }
            | TermData::NormalFormFunction { inner: x, .. } => stack.push(x),
            TermData::Nominal { args, .. }
            | TermData::TraitObject { args, .. }
            | TermData::NormalForm { args, .. }
            | TermData::Tuple(args) => stack.extend(args),
            TermData::Function { params, result } => {
                stack.push(result);
                for p in params {
                    stack.push(p.ty);
                }
            }
            TermData::ErrorResult { errors, result } => {
                stack.push(result);
                stack.extend(errors);
            }
            TermData::Computation { effects, result } => {
                stack.push(result);
                for op in effects {
                    stack.extend(op.args);
                }
            }
            TermData::Record(fields) => {
                for (_, ty) in fields {
                    stack.push(ty);
                }
            }
            _ => {}
        }
    }
    false
}
