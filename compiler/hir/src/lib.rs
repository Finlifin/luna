//! # Flurry HIR (High-level Intermediate Representation)
//!
//! ## Architecture (modeled after rustc)
//!
//! ```text
//!   Package<'hir>                                        ← top-level container
//!   ├── owners: IndexVec<LocalDefId, OwnerInfo<'hir>>    ← definition descriptors
//!   └── bodies: FxHashMap<BodyId, Body<'hir>>            ← heavy payloads
//!
//!   HirArena  (owned by CompilerInstance)                ← backing memory
//!     └── TypedArena<Expr>, TypedArena<Pattern>, ...
//! ```
//!
//! All `&'hir T` references point into the [`HirArena`]. The `'hir`
//! lifetime is the borrow lifetime of the arena.

use rustc_data_structures::fx::FxHashMap;

pub mod arena;
pub mod body;
pub mod clause;
pub mod codec;
pub mod common;
pub mod decl;
pub mod definitions;
mod display;
pub mod expr;
pub mod hash;
pub mod hir_id;
pub mod idx;
pub mod item;
pub mod node;
pub mod owner;
pub mod pattern;
pub mod trait_sources;

pub use arena::HirArena;
pub use body::{Body, BodyParam};
pub use clause::{
    ClauseConstraint, ClauseConstraintKind, ClauseParam, ClauseParamKind, OutcomeCase, OutcomeExpr,
};
pub use common::{BinOp, BindingMode, Ident, Lit, LitKind, Path, Symbol, UnOp};
pub use decl::LetDecl;
pub use expr::{Block, CondictionArm, Expr, ExprKind, FieldExpr};
pub use hash::{BodyTransparency, HirItemHash, hash_item, hash_package_items};
pub use hir_id::{BodyId, HirId, ItemLocalId, LocalDefId, OwnerId};
pub use idx::{Idx, IndexVec};
pub use item::{
    Configuration, DefKind, DeriveRequest, DeriveTarget, EnumDef, FieldDef, FnSig, ImplDef,
    ImplementationPhase, Item, ItemKind, ModDef, NFSig, StructDef, TraitDef, Variant, VariantKind,
};
pub use node::Node;
pub use owner::{OwnerInfo, OwnerNode, OwnerNodes, ParentedNode};
pub use pattern::{FieldPat, Pattern, PatternArm, PatternKind};

/// Distinguish an enclosing definition from a specific member within it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeTarget {
    Definition(OwnerId),
    Member(HirId),
}

/// A definition attribute awaiting elaboration and comptime evaluation.
/// Known names are resolved during lowering; unresolved names remain deferred.
/// The expression is also retained verbatim, without treating its
/// spelling as a compiler intrinsic. Entries for one target are stored in
/// application order (inner prefix first).
#[derive(Debug, Clone)]
pub struct DeferredDefinitionAttribute<'hir> {
    pub target: AttributeTarget,
    pub lexical_owner: OwnerId,
    pub expression: String,
    /// Structured expression in its original lexical context. Keeping source
    /// text as well supports diagnostics; evaluation must consume this tree.
    pub value: &'hir Expr<'hir>,
    /// Some for a configuration of the enclosing definition, None for a prefix Object.
    pub configuration_key: Option<String>,
    pub span: rustc_span::Span,
}

/// The top-level HIR container for a single Flurry package.
///
/// All `&'hir` references inside point into the [`HirArena`] owned by
/// `CompilerInstance`.
#[derive(Clone)]
pub struct Package<'hir> {
    owners: IndexVec<LocalDefId, Option<OwnerInfo<'hir>>>,
    bodies: FxHashMap<BodyId, Body<'hir>>,
    lazy_bodies: Option<std::rc::Rc<codec::LazyHirBodies<'hir>>>,
    pub root_mod: OwnerId,
    /// Semantic information not yet represented by dedicated HIR nodes.
    pub pending_semantics: Vec<(rustc_span::Span, String)>,
    pub definition_attributes: Vec<DeferredDefinitionAttribute<'hir>>,
    /// Resolver-selected members whose parameterized base must survive lowering.
    pub member_projections: FxHashMap<HirId, symbol::DefId>,
    /// Original source definition for cloned syntax. Fresh lexical binding
    /// identities must not change which package supplies contextual build data.
    pub source_origins: FxHashMap<HirId, symbol::DefId>,
    /// Accessible static members for a base whose container is known only after
    /// elaboration. Each pair is (container, member), resolved at the use site.
    pub deferred_member_projections:
        FxHashMap<HirId, std::sync::Arc<[(symbol::DefId, symbol::DefId)]>>,
    /// Lexical trait sources and unresolved exports at each member use site.
    pub trait_sources: FxHashMap<HirId, std::sync::Arc<trait_sources::TraitSourcePlan>>,
    /// Use-site permissions for methods selected from a receiver's inferred type.
    pub member_access: FxHashMap<HirId, std::sync::Arc<[(symbol::DefId, symbol::DefId)]>>,
    definitions: FxHashMap<symbol::DefId, OwnerId>,
    owner_definitions: FxHashMap<OwnerId, symbol::DefId>,
    // Counts preserve occupancy when replacing owners from unchecked source HIR.
    clause_definitions: FxHashMap<symbol::DefId, usize>,
    next_definition_index: u32,
    /// Lexical definition containing a block-local declaration.
    pub lexical_parents: FxHashMap<OwnerId, OwnerId>,
    pub derive_visible_strategies: FxHashMap<OwnerId, std::sync::Arc<[symbol::DefId]>>,
    pub function_template_bodies: FxHashMap<OwnerId, item::FunctionTemplateBody<'hir>>,
    pub function_template_applications: FxHashMap<OwnerId, item::FunctionTemplateApplication<'hir>>,
    pub function_template_origins: std::collections::BTreeMap<OwnerId, OwnerId>,
    pub staged_parameter_definitions: FxHashMap<HirId, symbol::DefId>,
    /// Imported rule-template expressions inside `match` (`use expr`), keyed by
    /// the synthetic `PatternArm.hir_id` entry in `ExprKind::Match`.
    pub match_arm_imports: std::collections::BTreeMap<HirId, &'hir Expr<'hir>>,
    /// Quote function match-arm instances (`quote fn name(case pat) use template { body }`).
    pub quote_fn_arms: std::collections::BTreeMap<OwnerId, item::QuoteFnArm<'hir>>,
    /// Package-wide pattern function arms (`fn name(case pat) { body }`).
    pub pattern_fn_arms: Vec<item::PatternFnArm>,
    /// Visible lexical local bindings (`name -> HirId`) captured at call sites
    /// for contextual `implicit quote` parameter resolution.
    pub lexical_call_locals:
        std::collections::BTreeMap<HirId, std::collections::BTreeMap<String, HirId>>,
    /// DOD side table for named implementations (`impl:name Trait for Type`).
    pub named_impls: std::collections::HashMap<OwnerId, Symbol>,
    /// DOD side table for named derivations (`derive:name Trait for Type`).
    pub named_derives: std::collections::HashMap<OwnerId, Symbol>,
    /// DOD side table recording owners declared with public visibility (`pub`).
    pub public_owners: std::collections::HashSet<OwnerId>,
    /// DOD provenance table mapping each HIR item owner to its owning module ID
    /// (`0` denotes unknown/default).
    pub owner_modules: std::collections::HashMap<OwnerId, u32>,
    /// Parent module ID for each non-root module in the module tree.
    pub module_parents: std::collections::HashMap<u32, u32>,
    /// Package root modules (`lib.fl` / `main.fl`) which MUST NOT diffuse
    /// downward for anonymous `impl` / `derive` / `open fn` locality checks.
    pub package_root_modules: std::collections::HashSet<u32>,
    /// Module ID where each `open fn` candidate arm is declared.
    pub pattern_fn_arm_modules: std::collections::HashMap<HirId, u32>,
    /// DOD side table for `:label` annotations on verification statements
    /// (`assumes:lbl`, `asserts:lbl`, `invariant:lbl`, `decreases:lbl`).
    pub statement_labels: std::collections::BTreeMap<HirId, common::Ident>,
    /// Exclusive upper bound (`OwnerId.def_id.raw()`) of the closed upstream
    /// package prefix when lowered from a stratified upstream base.
    pub upstream_owner_end: Option<u32>,
}

impl<'hir> Package<'hir> {
    pub fn new() -> Self {
        Package {
            owners: IndexVec::new(),
            bodies: FxHashMap::default(),
            lazy_bodies: None,
            root_mod: OwnerId::INVALID,
            pending_semantics: Vec::new(),
            definition_attributes: Vec::new(),
            member_projections: FxHashMap::default(),
            source_origins: FxHashMap::default(),
            deferred_member_projections: FxHashMap::default(),
            member_access: FxHashMap::default(),
            trait_sources: FxHashMap::default(),
            definitions: FxHashMap::default(),
            owner_definitions: FxHashMap::default(),
            clause_definitions: FxHashMap::default(),
            next_definition_index: 0,
            lexical_parents: FxHashMap::default(),
            derive_visible_strategies: FxHashMap::default(),
            function_template_bodies: FxHashMap::default(),
            function_template_applications: FxHashMap::default(),
            function_template_origins: std::collections::BTreeMap::new(),
            staged_parameter_definitions: FxHashMap::default(),
            match_arm_imports: std::collections::BTreeMap::new(),
            quote_fn_arms: std::collections::BTreeMap::new(),
            pattern_fn_arms: Vec::new(),
            lexical_call_locals: std::collections::BTreeMap::new(),
            named_impls: std::collections::HashMap::new(),
            named_derives: std::collections::HashMap::new(),
            public_owners: std::collections::HashSet::new(),
            owner_modules: std::collections::HashMap::new(),
            module_parents: std::collections::HashMap::new(),
            package_root_modules: std::collections::HashSet::new(),
            pattern_fn_arm_modules: std::collections::HashMap::new(),
            statement_labels: std::collections::BTreeMap::new(),
            upstream_owner_end: None,
        }
    }

    /// Return the explicit `impl:name` symbol attached to an implementation owner, if any.
    pub fn impl_name(&self, owner: OwnerId) -> Option<Symbol> {
        self.named_impls.get(&owner).copied()
    }

    /// Attach a named `impl:name` symbol to an implementation owner.
    pub fn set_impl_name(&mut self, owner: OwnerId, name: Symbol) {
        self.named_impls.insert(owner, name);
    }

    /// Return the explicit `derive:name` symbol attached to a derive request owner, if any.
    pub fn derive_name(&self, owner: OwnerId) -> Option<Symbol> {
        self.named_derives.get(&owner).copied()
    }

    /// Attach a named `derive:name` symbol to a derive request owner.
    pub fn set_derive_name(&mut self, owner: OwnerId, name: Symbol) {
        self.named_derives.insert(owner, name);
    }

    /// Returns `true` if `owner` is recorded as having public visibility (`pub`).
    pub fn is_public(&self, owner: OwnerId) -> bool {
        self.public_owners.contains(&owner)
    }

    /// Mark `owner` as publicly exported (`pub`).
    pub fn mark_public(&mut self, owner: OwnerId) {
        self.public_owners.insert(owner);
    }

    /// Return the owning module ID for `owner`, or `0` if unset/default.
    pub fn owner_module(&self, owner: OwnerId) -> u32 {
        self.owner_modules.get(&owner).copied().unwrap_or(0)
    }

    /// Returns `true` iff `candidate_mod == target_mod`, OR (`target_mod` is NOT a
    /// package root module in `package_root_modules` AND walking `module_parents`
    /// upward from `candidate_mod` reaches `target_mod`).
    ///
    /// Enforces Flurry's module-subtree locality rule: package roots (`lib.fl` /
    /// `main.fl`) never diffuse downward for anonymous `impl` / `derive` / `open fn`.
    pub fn is_in_non_root_module_subtree(&self, candidate_mod: u32, target_mod: u32) -> bool {
        if candidate_mod == target_mod {
            return true;
        }
        if target_mod == 0 || self.package_root_modules.contains(&target_mod) {
            return false;
        }
        let mut current = candidate_mod;
        let limit = self.module_parents.len();
        for _ in 0..limit {
            let Some(&parent) = self.module_parents.get(&current) else {
                return false;
            };
            if parent == target_mod {
                return true;
            }
            if parent == current {
                return false;
            }
            current = parent;
        }
        false
    }

    /// Returns `true` iff `candidate_owner` lives in the same module as
    /// `target_owner` or in a strict submodule of `target_owner`'s non-root module.
    pub fn is_same_or_non_root_submodule(
        &self,
        candidate_owner: OwnerId,
        target_owner: OwnerId,
    ) -> bool {
        let candidate_mod = self.owner_module(candidate_owner);
        let target_mod = self.owner_module(target_owner);
        self.is_in_non_root_module_subtree(candidate_mod, target_mod)
    }

    /// Reserve the resolver's full scan prefix, including declarations not yet
    /// lowered and clause identities that have no HIR owner. Never moves back.
    pub fn reserve_definition_prefix(&mut self, next: u32) {
        self.next_definition_index = self.next_definition_index.max(next);
    }

    pub fn next_definition_index(&self) -> u32 {
        self.next_definition_index
    }

    pub fn is_pattern_fn_arm(&self, owner: OwnerId) -> bool {
        self.pattern_fn_arms.iter().any(|arm| arm.arm == owner)
    }

    pub fn has_pattern_fn_arms(&self, target: symbol::DefId) -> bool {
        self.pattern_fn_arms.iter().any(|arm| arm.target == target)
    }

    pub fn bind_definition(&mut self, definition: symbol::DefId, owner: OwnerId) {
        self.reserve_definition_prefix(definition.index.saturating_add(1));
        self.definitions.insert(definition, owner);
        self.owner_definitions.insert(owner, definition);
    }

    pub fn owner_definition(&self, owner: OwnerId) -> Option<symbol::DefId> {
        self.owner_definitions.get(&owner).copied()
    }

    /// Follow already recorded provenance when cloning a clone; otherwise the
    /// syntax still belongs to its original owner definition.
    pub fn source_origin(&self, expression: HirId) -> Option<symbol::DefId> {
        self.source_origins
            .get(&expression)
            .copied()
            .or_else(|| self.owner_definition(expression.owner))
    }

    pub fn definition_owner(&self, definition: symbol::DefId) -> Option<OwnerId> {
        self.definitions.get(&definition).copied()
    }

    pub fn alloc_owner_id(&mut self) -> OwnerId {
        let id = self.owners.push(None);
        OwnerId::new(id)
    }

    pub fn insert_owner(&mut self, owner_id: OwnerId, info: OwnerInfo<'hir>) {
        let def_id = owner_id.def_id;
        if let Some(previous) = self.item(owner_id) {
            for parameter in definitions::members::clauses(previous) {
                if let Some(identity) = parameter.definition {
                    let count = self
                        .clause_definitions
                        .get_mut(&identity)
                        .expect("indexed clause");
                    *count -= 1;
                    if *count == 0 {
                        self.clause_definitions.remove(&identity);
                    }
                }
            }
        }
        for parameter in definitions::members::clauses(info.node.expect_item()) {
            if let Some(identity) = parameter.definition {
                self.reserve_definition_prefix(identity.index.saturating_add(1));
                *self.clause_definitions.entry(identity).or_default() += 1;
            }
        }
        self.owners.ensure_contains(def_id);
        self.owners[def_id] = Some(info);
    }

    pub fn owner(&self, owner_id: OwnerId) -> Option<&OwnerInfo<'hir>> {
        self.owners.get(owner_id.def_id)?.as_ref()
    }

    pub fn item(&self, owner_id: OwnerId) -> Option<&'hir Item<'hir>> {
        self.owner(owner_id).map(|info| info.node.expect_item())
    }

    pub fn owners(&self) -> impl Iterator<Item = (OwnerId, &OwnerInfo<'hir>)> {
        self.owners
            .iter_enumerated()
            .filter_map(|(id, opt)| opt.as_ref().map(|info| (OwnerId::new(id), info)))
    }

    pub fn num_defs(&self) -> usize {
        self.owners.len()
    }

    pub fn insert_body(&mut self, body_id: BodyId, body: Body<'hir>) {
        self.bodies.insert(body_id, body);
    }

    pub fn body(&self, body_id: BodyId) -> Option<&Body<'hir>> {
        if let Some(body) = self.bodies.get(&body_id) {
            return Some(body);
        }
        self.lazy_bodies.as_ref()?.get(body_id)
    }

    /// Retrieve a body while propagating any lazy cold-body decode error.
    pub fn body_checked(&self, body_id: BodyId) -> nir::codec::CodecResult<Option<&Body<'hir>>> {
        if let Some(body) = self.bodies.get(&body_id) {
            return Ok(Some(body));
        }
        match &self.lazy_bodies {
            Some(lazy) => lazy.get_checked(body_id),
            None => Ok(None),
        }
    }

    /// Return the first decode error observed by the lazy body loader, if any.
    pub fn lazy_decode_error(&self) -> Option<nir::codec::CodecError> {
        self.lazy_bodies.as_ref()?.decode_error()
    }

    /// Materialize any remaining cold bodies from `lazy_bodies` into `self.bodies`,
    /// failing with `CodecError` if any cold payload is corrupt.
    pub fn materialize_lazy_bodies_checked(&mut self) -> nir::codec::CodecResult<()> {
        if let Some(lazy) = self.lazy_bodies.as_ref() {
            lazy.materialize_into_checked(&mut self.bodies)?;
            self.lazy_bodies = None;
        }
        Ok(())
    }

    /// Materialize any remaining cold bodies from `lazy_bodies` into `self.bodies`.
    pub fn materialize_lazy_bodies(&mut self) {
        if let Some(lazy) = self.lazy_bodies.take() {
            lazy.materialize_into(&mut self.bodies);
        }
    }

    pub fn bodies(&self) -> impl Iterator<Item = (&BodyId, &Body<'hir>)> {
        self.bodies.iter()
    }

    pub fn num_bodies(&self) -> usize {
        if let Some(lazy) = &self.lazy_bodies {
            let mut count = self.bodies.len() + lazy.len();
            for id in self.bodies.keys() {
                if lazy.contains(*id) {
                    count -= 1;
                }
            }
            count
        } else {
            self.bodies.len()
        }
    }

    pub(crate) fn raw_owners(&self) -> &IndexVec<LocalDefId, Option<OwnerInfo<'hir>>> {
        &self.owners
    }

    pub(crate) fn raw_definitions(&self) -> &FxHashMap<symbol::DefId, OwnerId> {
        &self.definitions
    }

    pub(crate) fn raw_owner_definitions(&self) -> &FxHashMap<OwnerId, symbol::DefId> {
        &self.owner_definitions
    }

    pub(crate) fn raw_clause_definitions(&self) -> &FxHashMap<symbol::DefId, usize> {
        &self.clause_definitions
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_decoded_parts(
        owners: IndexVec<LocalDefId, Option<OwnerInfo<'hir>>>,
        bodies: FxHashMap<BodyId, Body<'hir>>,
        lazy_bodies: Option<std::rc::Rc<codec::LazyHirBodies<'hir>>>,
        root_mod: OwnerId,
        pending_semantics: Vec<(rustc_span::Span, String)>,
        definition_attributes: Vec<DeferredDefinitionAttribute<'hir>>,
        member_projections: FxHashMap<HirId, symbol::DefId>,
        source_origins: FxHashMap<HirId, symbol::DefId>,
        deferred_member_projections: FxHashMap<
            HirId,
            std::sync::Arc<[(symbol::DefId, symbol::DefId)]>,
        >,
        trait_sources: FxHashMap<HirId, std::sync::Arc<trait_sources::TraitSourcePlan>>,
        member_access: FxHashMap<HirId, std::sync::Arc<[(symbol::DefId, symbol::DefId)]>>,
        definitions: FxHashMap<symbol::DefId, OwnerId>,
        owner_definitions: FxHashMap<OwnerId, symbol::DefId>,
        clause_definitions: FxHashMap<symbol::DefId, usize>,
        next_definition_index: u32,
        lexical_parents: FxHashMap<OwnerId, OwnerId>,
        derive_visible_strategies: FxHashMap<OwnerId, std::sync::Arc<[symbol::DefId]>>,
        function_template_bodies: FxHashMap<OwnerId, item::FunctionTemplateBody<'hir>>,
        function_template_applications: FxHashMap<OwnerId, item::FunctionTemplateApplication<'hir>>,
        function_template_origins: std::collections::BTreeMap<OwnerId, OwnerId>,
        staged_parameter_definitions: FxHashMap<HirId, symbol::DefId>,
        match_arm_imports: std::collections::BTreeMap<HirId, &'hir Expr<'hir>>,
        quote_fn_arms: std::collections::BTreeMap<OwnerId, item::QuoteFnArm<'hir>>,
        pattern_fn_arms: Vec<item::PatternFnArm>,
        lexical_call_locals: std::collections::BTreeMap<
            HirId,
            std::collections::BTreeMap<String, HirId>,
        >,
        named_impls: std::collections::HashMap<OwnerId, Symbol>,
        named_derives: std::collections::HashMap<OwnerId, Symbol>,
        public_owners: std::collections::HashSet<OwnerId>,
        owner_modules: std::collections::HashMap<OwnerId, u32>,
        module_parents: std::collections::HashMap<u32, u32>,
        package_root_modules: std::collections::HashSet<u32>,
        pattern_fn_arm_modules: std::collections::HashMap<HirId, u32>,
        statement_labels: std::collections::BTreeMap<HirId, common::Ident>,
    ) -> Self {
        Self {
            owners,
            bodies,
            lazy_bodies,
            root_mod,
            pending_semantics,
            definition_attributes,
            member_projections,
            source_origins,
            deferred_member_projections,
            trait_sources,
            member_access,
            definitions,
            owner_definitions,
            clause_definitions,
            next_definition_index,
            lexical_parents,
            derive_visible_strategies,
            function_template_bodies,
            function_template_applications,
            function_template_origins,
            staged_parameter_definitions,
            match_arm_imports,
            quote_fn_arms,
            pattern_fn_arms,
            lexical_call_locals,
            named_impls,
            named_derives,
            public_owners,
            owner_modules,
            module_parents,
            package_root_modules,
            pattern_fn_arm_modules,
            statement_labels,
            upstream_owner_end: None,
        }
    }

    pub fn node(&self, hir_id: HirId) -> Option<&Node<'hir>> {
        let owner_info = self.owner(hir_id.owner)?;
        let parented = owner_info.nodes.get(hir_id.local_id)?;
        Some(&parented.node)
    }

    pub fn hir_id_allocator(&self, owner: OwnerId) -> HirIdAllocator {
        HirIdAllocator {
            owner,
            next_local: 1,
        }
    }
}

impl Default for Package<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'hir> Package<'hir> {
    /// Format the complete HIR as a deterministic Lisp-style S-expression.
    ///
    /// This is the same representation as [`std::fmt::Display`]. Owners and
    /// bodies occupy separate tables, and references retain both ID components.
    pub fn dump_to_lisp(&self) -> String {
        self.to_string()
    }
}

pub struct HirIdAllocator {
    owner: OwnerId,
    next_local: u32,
}

impl HirIdAllocator {
    pub fn owner(&self) -> OwnerId {
        self.owner
    }

    pub fn next_id(&mut self) -> HirId {
        let local = ItemLocalId::new(self.next_local);
        self.next_local += 1;
        HirId::new(self.owner, local)
    }

    pub fn owner_hir_id(&self) -> HirId {
        HirId::make_owner(self.owner)
    }
}
