//! Scope tree – the hierarchical structure of lexical scopes.
//!
//! Every module, function body, block, and inline `mod { }` creates a scope.
//! Scopes form a tree rooted at the package scope. Each scope owns an
//! [`ItemScope`] that stores the names visible in that scope.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::OnceLock;

use symbol::Symbol;

use crate::export_slot::{ExportSlotTable, NegativeExportDep};
use crate::ids::{DefId, ScopeId};
use crate::item_scope::ItemScope;

/// What syntactic construct created this scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    /// Package root scope.
    Package,
    /// A module scope (file, directory, or inline `mod`).
    Module,
    /// A function body.
    FnBody,
    /// A type alias parameter telescope and target.
    TypeAlias,
    /// A nominal newtype parameter telescope and representation expression.
    Newtype,
    /// A block expression (`{ ... }`).
    Block,
    /// A struct / enum / union body (for associated items).
    AdtBody,
    /// An `impl` block.
    ImplBlock,
    /// A trait definition body.
    TraitBody,
    /// The synthetic "root" scope that parents all packages.
    Root,
}

/// A node in the scope tree.
#[derive(Clone)]
pub struct Scope {
    /// Unique id of this scope.
    pub id: ScopeId,
    /// What kind of scope this is.
    pub kind: ScopeKind,
    /// Parent scope (`None` only for the root).
    pub parent: Option<ScopeId>,
    /// Human-readable name (e.g. module name). `None` for anonymous scopes.
    pub name: Option<Symbol>,
    /// The DefId of the item that opened this scope (e.g. the function, module, struct…).
    pub owner_def: DefId,
    /// Whether this scope is *ordered* (i.e. names must be declared before use,
    /// like in a function body) or *unordered* (like in a module, where items
    /// can refer to each other regardless of textual order).
    pub ordered: bool,
    /// The names visible in this scope.
    pub items: ItemScope,
    /// Syntactic success ports of a function's pattern-code result. Collected
    /// before body lowering so callers do not depend on declaration order.
    /// This is name metadata only, not a checked code interface.
    pub pattern_result_outputs: Option<Vec<(Symbol, rustc_span::Span)>>,
    /// Syntactic runtime ports of a test template body, not type evidence.
    pub test_template_context: Option<Vec<(Symbol, rustc_span::Span)>>,
    /// Parameter names only; declaration-side types are linked from HIR later.
    pub function_parameters: Option<Vec<(Symbol, rustc_span::Span)>>,
    /// Lexical ports of a unique quote-lambda body parameter.
    pub function_body_context: Option<(Symbol, Vec<(Symbol, rustc_span::Span)>)>,
    /// Source identities of explicitly staged ordinary parameters.
    pub staged_parameters: Vec<(crate::ids::AstNodeRef, DefId)>,
    /// Package-wide pattern function arm definitions (`fn foo(case ...)`) keyed by AST item site.
    pub pattern_fn_arms: Vec<(crate::ids::AstNodeRef, DefId, ScopeId)>,
    /// Syntactic parent heads. None means their source is not statically known.
    pub trait_parent_paths: Option<Vec<Vec<(Symbol, rustc_span::Span)>>>,
    /// Direct child scope IDs.
    pub children: Vec<ScopeId>,
    /// Source block represented by this lexical scope.
    pub block_site: Option<crate::ids::AstNodeRef>,
}

impl Scope {
    /// Create a new scope.
    pub fn new(
        id: ScopeId,
        kind: ScopeKind,
        parent: Option<ScopeId>,
        name: Option<Symbol>,
        owner_def: DefId,
        ordered: bool,
    ) -> Self {
        Self {
            id,
            kind,
            parent,
            name,
            owner_def,
            ordered,
            items: ItemScope::new(),
            pattern_result_outputs: None,
            test_template_context: None,
            function_parameters: None,
            function_body_context: None,
            staged_parameters: Vec::new(),
            pattern_fn_arms: Vec::new(),
            trait_parent_paths: None,
            children: Vec::new(),
            block_site: None,
        }
    }

    pub fn is_module(&self) -> bool {
        matches!(
            self.kind,
            ScopeKind::Module | ScopeKind::Package | ScopeKind::Root
        )
    }
}

impl fmt::Debug for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scope")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("parent", &self.parent)
            .field("name", &self.name)
            .field("owner_def", &self.owner_def)
            .field("ordered", &self.ordered)
            .field("pattern_result_outputs", &self.pattern_result_outputs)
            .field("test_template_context", &self.test_template_context)
            .field("function_parameters", &self.function_parameters)
            .field("function_body_context", &self.function_body_context)
            .field("staged_parameters", &self.staged_parameters)
            .field("pattern_fn_arms", &self.pattern_fn_arms)
            .field("trait_parent_paths", &self.trait_parent_paths)
            .field("children", &self.children)
            .field("block_site", &self.block_site)
            .finish()
    }
}

/// The complete scope tree for a compilation unit.
///
/// Scopes are stored in a flat `Vec` and addressed by [`ScopeId`] (which is
/// just an index).
pub struct ScopeTree {
    scopes: Vec<Scope>,
    /// Sharded per-`(ScopeId, Symbol)` export table and isolated `ExportedTraits(Module)`.
    pub export_slots: ExportSlotTable,
    /// Lazy cache for `ExportSlotTable` computed on demand by `ModuleTree::export_slots()`.
    pub(crate) export_slots_cache: OnceLock<ExportSlotTable>,
    /// Per-consumer-module negative export dependencies recorded for local `use M.*;`.
    pub negative_export_deps: BTreeMap<ScopeId, BTreeSet<NegativeExportDep>>,
}

impl Clone for ScopeTree {
    fn clone(&self) -> Self {
        Self {
            scopes: self.scopes.clone(),
            export_slots: self.export_slots.clone(),
            export_slots_cache: OnceLock::new(),
            negative_export_deps: self.negative_export_deps.clone(),
        }
    }
}

impl ScopeTree {
    pub fn new() -> Self {
        Self {
            scopes: Vec::new(),
            export_slots: ExportSlotTable::new(),
            export_slots_cache: OnceLock::new(),
            negative_export_deps: BTreeMap::new(),
        }
    }

    pub(crate) fn raw_scopes(&self) -> &[Scope] {
        &self.scopes
    }

    pub(crate) fn from_raw_scopes(
        scopes: Vec<Scope>,
        negative_export_deps: BTreeMap<ScopeId, BTreeSet<NegativeExportDep>>,
    ) -> Self {
        Self {
            scopes,
            export_slots: ExportSlotTable::new(),
            export_slots_cache: OnceLock::new(),
            negative_export_deps,
        }
    }

    /// Record a negative export dependency for `consumer` on `(source_module, name)`.
    pub fn record_negative_export_dep(
        &mut self,
        consumer: ScopeId,
        source_module: ScopeId,
        name: Symbol,
    ) {
        self.negative_export_deps
            .entry(consumer)
            .or_default()
            .insert(NegativeExportDep::new(source_module, name));
    }

    /// Allocate a new scope and return its id.
    pub fn add_scope(&mut self, scope: Scope) -> ScopeId {
        let id = scope.id;
        let idx = id.index();
        if idx >= self.scopes.len() {
            self.scopes.resize_with(idx + 1, || {
                Scope::new(
                    ScopeId::INVALID,
                    ScopeKind::Root,
                    None,
                    None,
                    DefId::INVALID,
                    false,
                )
            });
        }
        self.scopes[idx] = scope;
        id
    }

    /// Get a scope by id.
    pub fn get(&self, id: ScopeId) -> Option<&Scope> {
        self.scopes.get(id.index()).filter(|s| s.id.is_valid())
    }

    /// Get a mutable scope by id.
    pub fn get_mut(&mut self, id: ScopeId) -> Option<&mut Scope> {
        self.scopes.get_mut(id.index()).filter(|s| s.id.is_valid())
    }

    /// Register a child scope under a parent.
    pub fn add_child(&mut self, parent: ScopeId, child: ScopeId) {
        if let Some(p) = self.get_mut(parent) {
            p.children.push(child);
        }
    }

    /// Walk up the parent chain from `scope_id`.
    pub fn ancestors(&self, scope_id: ScopeId) -> AncestorIter<'_> {
        AncestorIter {
            tree: self,
            current: Some(scope_id),
        }
    }

    /// Number of allocated scopes.
    pub fn len(&self) -> usize {
        self.scopes.iter().filter(|s| s.id.is_valid()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Iterate over all valid scopes.
    pub fn iter(&self) -> impl Iterator<Item = &Scope> {
        self.scopes.iter().filter(|s| s.id.is_valid())
    }
}

impl Default for ScopeTree {
    fn default() -> Self {
        Self::new()
    }
}

pub struct AncestorIter<'a> {
    tree: &'a ScopeTree,
    current: Option<ScopeId>,
}

impl<'a> Iterator for AncestorIter<'a> {
    type Item = &'a Scope;

    fn next(&mut self) -> Option<Self::Item> {
        let id = self.current?;
        let scope = self.tree.get(id)?;
        self.current = scope.parent;
        Some(scope)
    }
}
