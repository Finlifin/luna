//! Sharded `ExportSlot(Module, Name)`, `ExportedTraits(Module)` isolation, and
//! `NegativeExportDep` tracking for incremental name resolution.
//!
//! Public wildcard re-exports (`pub use A.*;`) are forbidden in Flurry, so
//! every module's exported symbol surface is closed by its direct declarations
//! and explicit `pub use` entries. Splitting exports into per-`(ScopeId, Symbol)`
//! slots and separating `ExportedTraits(Module)` lets incremental builds:
//!
//! 1. Invalidate only consumers of `(M, foo)` when `foo` changes in `M`.
//! 2. Record `NegativeExportDep { source_module: M, name: foo }` when a module
//!    with local `use M.*;` resolves `foo` from its own declaration or an
//!    enclosing scope because `M` does not export `foo` — so adding an
//!    unrelated `bar` to `M` does not invalidate that consumer.
//! 3. Isolate trait dot-method discovery strictly to `ExportedTraits(M)` so
//!    adding non-trait declarations to `M` never dirties `ExportedTraits(M)`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use ast::sha256::{Sha256, hex_encode};
use symbol::{DefId, Symbol};

use crate::binding::{Binding, BindingKind, Visibility};
use crate::ids::ScopeId;
use crate::scope::{ScopeKind, ScopeTree};

/// Sharded key identifying a single exported name slot in a module/container scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExportSlotKey {
    pub module: ScopeId,
    pub name: Symbol,
}

impl ExportSlotKey {
    #[inline]
    pub fn new(module: ScopeId, name: Symbol) -> Self {
        Self { module, name }
    }
}

impl PartialOrd for ExportSlotKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ExportSlotKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.module
            .cmp(&other.module)
            .then_with(|| self.name.as_str().cmp(other.name.as_str()))
    }
}

impl fmt::Display for ExportSlotKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(export-slot-key (module {}) (name {}))",
            self.module,
            escape_sexp_string(self.name.as_str())
        )
    }
}

/// Entry stored inside a single sharded `ExportSlot(Module, Name)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportSlot {
    pub binding: Binding,
    pub is_trait: bool,
    pub fingerprint: [u8; 32],
}

impl fmt::Display for ExportSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(export-slot (visibility {:?}) (entry-visibility {:?}) (is-trait {}) (fingerprint \"{}\"))",
            self.binding.vis,
            self.binding.entry_visibility(),
            self.is_trait,
            hex_encode(&self.fingerprint)
        )
    }
}

/// Sharded per-`(ScopeId, Symbol)` export table with separated
/// `ExportedTraits(Module)` isolation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportSlotTable {
    /// Per-`(module, name)` exported binding and deterministic fingerprint.
    pub slots: BTreeMap<ExportSlotKey, ExportSlot>,
    /// Isolated per-module set of exported trait names. Adding or removing a
    /// non-trait symbol in module `M` never mutates `exported_traits[M]` or
    /// its fingerprint.
    pub exported_traits: BTreeMap<ScopeId, BTreeSet<String>>,
    /// Deterministic SHA-256 fingerprint of each module's `ExportedTraits(M)`.
    pub exported_trait_fingerprints: BTreeMap<ScopeId, [u8; 32]>,
}

impl ExportSlotTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a complete sharded `ExportSlotTable` from a resolved [`ScopeTree`].
    pub fn from_scope_tree(scope_tree: &ScopeTree, def_names: &HashMap<DefId, Symbol>) -> Self {
        let trait_defs: HashSet<DefId> = scope_tree
            .iter()
            .filter(|scope| scope.kind == ScopeKind::TraitBody)
            .map(|scope| scope.owner_def)
            .collect();

        let mut table = Self::new();

        let mut scopes: Vec<ScopeId> = scope_tree.iter().map(|s| s.id).collect();
        scopes.sort();

        for scope_id in scopes {
            let Some(scope) = scope_tree.get(scope_id) else {
                continue;
            };
            let mut decls: Vec<(Symbol, &Binding)> = scope
                .items
                .declarations()
                .iter()
                .map(|(&name, binding)| (name, binding))
                .collect();
            decls.sort_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));

            for (name, binding) in decls {
                let is_trait = matches!(
                    binding.kind,
                    BindingKind::Definition(id, _) if trait_defs.contains(&id)
                );
                let fingerprint =
                    compute_slot_fingerprint(scope_tree, def_names, name, binding, is_trait);
                let key = ExportSlotKey::new(scope_id, name);
                table.slots.insert(
                    key,
                    ExportSlot {
                        binding: binding.clone(),
                        is_trait,
                        fingerprint,
                    },
                );
                if is_trait {
                    table
                        .exported_traits
                        .entry(scope_id)
                        .or_default()
                        .insert(name.as_str().to_owned());
                }
            }
        }

        // Compute isolated per-module `ExportedTraits(M)` fingerprints.
        for (&module, trait_names) in &table.exported_traits {
            let mut hasher = Sha256::new();
            hasher.update_str("flurry.resolve.exported_traits.v1");
            hasher.update_u64(trait_names.len() as u64);
            for trait_name in trait_names {
                hasher.update_str(trait_name);
                let key = ExportSlotKey::new(module, Symbol::intern(trait_name));
                if let Some(slot) = table.slots.get(&key) {
                    hasher.update(&slot.fingerprint);
                }
            }
            table
                .exported_trait_fingerprints
                .insert(module, hasher.finalize());
        }

        table
    }

    /// Look up the sharded export slot for `(module, name)`.
    pub fn slot(&self, module: ScopeId, name: Symbol) -> Option<&ExportSlot> {
        self.slots.get(&ExportSlotKey::new(module, name))
    }

    /// Return the deterministic SHA-256 fingerprint for `(module, name)`.
    /// Absent slots hash to a stable sentinel digest so callers can compare
    /// before/after fingerprints directly.
    pub fn slot_fingerprint(&self, module: ScopeId, name: Symbol) -> [u8; 32] {
        if let Some(slot) = self.slot(module, name) {
            slot.fingerprint
        } else {
            empty_slot_fingerprint(name)
        }
    }

    /// Return the isolated set of trait names exported by `module`, if any.
    pub fn exported_traits(&self, module: ScopeId) -> Option<&BTreeSet<String>> {
        self.exported_traits.get(&module)
    }

    /// Return the isolated trait names exported by `module` as [`Symbol`]s in
    /// deterministic lexicographical order.
    pub fn exported_trait_symbols(&self, module: ScopeId) -> Vec<Symbol> {
        self.exported_traits
            .get(&module)
            .map(|names| names.iter().map(|s| Symbol::intern(s)).collect())
            .unwrap_or_default()
    }

    /// Return the deterministic SHA-256 fingerprint for `ExportedTraits(module)`.
    /// Adding or modifying non-trait items in `module` leaves this unchanged.
    pub fn exported_traits_fingerprint(&self, module: ScopeId) -> [u8; 32] {
        if let Some(&fp) = self.exported_trait_fingerprints.get(&module) {
            fp
        } else {
            empty_exported_traits_fingerprint()
        }
    }

    /// Returns `true` iff `(module, name)` is an exported trait slot.
    pub fn is_trait_exported(&self, module: ScopeId, name: Symbol) -> bool {
        self.exported_traits
            .get(&module)
            .is_some_and(|set| set.contains(name.as_str()))
    }

    /// Return all slot names exported by `module` in deterministic order.
    pub fn module_slot_names(&self, module: ScopeId) -> Vec<Symbol> {
        self.slots
            .keys()
            .filter(|k| k.module == module)
            .map(|k| k.name)
            .collect()
    }
}

impl fmt::Display for ExportSlotTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(export-slot-table (slots")?;
        for (key, slot) in &self.slots {
            write!(f, " (entry {key} {slot})")?;
        }
        f.write_str(") (exported-traits")?;
        for (module, traits) in &self.exported_traits {
            write!(f, " (module {module} (names")?;
            for name in traits {
                write!(f, " {}", escape_sexp_string(name))?;
            }
            write!(
                f,
                ") (fingerprint \"{}\"))",
                hex_encode(&self.exported_traits_fingerprint(*module))
            )?;
        }
        f.write_str("))")
    }
}

/// Negative dependency recorded when a consumer module with local `use M.*;`
/// resolves `name` from a direct declaration or an enclosing scope because `M`
/// does not export `name`.
///
/// Only creating or exporting `(source_module, name)` can invalidate this edge;
/// adding unrelated symbols to `source_module` leaves the consumer clean.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NegativeExportDep {
    pub source_module: ScopeId,
    pub name: Symbol,
}

impl NegativeExportDep {
    #[inline]
    pub fn new(source_module: ScopeId, name: Symbol) -> Self {
        Self {
            source_module,
            name,
        }
    }
}

impl PartialOrd for NegativeExportDep {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NegativeExportDep {
    fn cmp(&self, other: &Self) -> Ordering {
        self.source_module
            .cmp(&other.source_module)
            .then_with(|| self.name.as_str().cmp(other.name.as_str()))
    }
}

impl fmt::Display for NegativeExportDep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(negative-export-dep (source-module {}) (name {}))",
            self.source_module,
            escape_sexp_string(self.name.as_str())
        )
    }
}

/// Returns `true` iff `consumer` subscribed to a negative dependency on
/// `changed_slot` (i.e. `consumer` had `use changed_slot.module.*;` and
/// resolved `changed_slot.name` elsewhere while `changed_slot.module` lacked it).
pub fn is_invalidated_by_export_change(
    deps: &BTreeMap<ScopeId, BTreeSet<NegativeExportDep>>,
    consumer: ScopeId,
    changed_slot: ExportSlotKey,
) -> bool {
    deps.get(&consumer).is_some_and(|entries| {
        entries.contains(&NegativeExportDep::new(
            changed_slot.module,
            changed_slot.name,
        ))
    })
}

/// Format a map of negative export dependencies as a deterministic Lisp S-expression.
pub fn format_negative_export_deps(
    deps: &BTreeMap<ScopeId, BTreeSet<NegativeExportDep>>,
) -> String {
    use std::fmt::Write;
    let mut out = String::from("(negative-export-deps");
    for (consumer, entries) in deps {
        write!(out, " (consumer {consumer}").unwrap();
        for dep in entries {
            write!(out, " {dep}").unwrap();
        }
        out.push(')');
    }
    out.push(')');
    out
}

fn empty_slot_fingerprint(name: Symbol) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update_str("flurry.resolve.export_slot.absent.v1");
    hasher.update_str(name.as_str());
    hasher.finalize()
}

fn empty_exported_traits_fingerprint() -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update_str("flurry.resolve.exported_traits.v1");
    hasher.update_u64(0);
    hasher.finalize()
}

fn visibility_tag(vis: Visibility) -> u8 {
    match vis {
        Visibility::Public => 2,
        Visibility::Package => 1,
        Visibility::Private => 0,
    }
}

/// Compute a deterministic SHA-256 fingerprint for a single export slot.
///
/// The digest hashes canonical target identity (package, defining scope path,
/// and original declaration name) rather than volatile scan-order `DefId.index`
/// offsets so inserting an unrelated declaration in the same module never
/// spuriously dirties unaffected slots or `ExportedTraits(M)`.
fn compute_slot_fingerprint(
    scope_tree: &ScopeTree,
    def_names: &HashMap<DefId, Symbol>,
    name: Symbol,
    binding: &Binding,
    is_trait: bool,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update_str("flurry.resolve.export_slot.v1");
    hasher.update_str(name.as_str());
    hasher.update(&[
        u8::from(is_trait),
        visibility_tag(binding.vis),
        visibility_tag(binding.entry_visibility()),
    ]);
    match binding.kind {
        BindingKind::Definition(def_id, origin_scope) => {
            hasher.update(&[1]);
            hasher.update_u32(def_id.pkg);
            let mut path: Vec<Symbol> = scope_tree
                .ancestors(origin_scope)
                .filter_map(|s| s.name)
                .collect();
            path.reverse();
            hasher.update_u64(path.len() as u64);
            for seg in path {
                hasher.update_str(seg.as_str());
            }
            let target_name = def_names.get(&def_id).copied().unwrap_or(name);
            hasher.update_str(target_name.as_str());
        }
        BindingKind::ClauseParam(def_id, node) => {
            hasher.update(&[2]);
            hasher.update_u32(def_id.pkg);
            hasher.update_u32(node.file.raw());
            hasher.update_u32(node.node);
        }
        BindingKind::FnParam(node) => {
            hasher.update(&[3]);
            hasher.update_u32(node.file.raw());
            hasher.update_u32(node.node);
        }
        BindingKind::Local(node) => {
            hasher.update(&[4]);
            hasher.update_u32(node.file.raw());
            hasher.update_u32(node.node);
        }
        BindingKind::ExpandedLocal(node, ordinal) => {
            hasher.update(&[5]);
            hasher.update_u32(node.file.raw());
            hasher.update_u32(node.node);
            hasher.update_u32(ordinal);
        }
        BindingKind::LoopLabel(node) => {
            hasher.update(&[6]);
            hasher.update_u32(node.file.raw());
            hasher.update_u32(node.node);
        }
    }
    hasher.finalize()
}

fn escape_sexp_string(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => write!(out, "\\u{:04X}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
