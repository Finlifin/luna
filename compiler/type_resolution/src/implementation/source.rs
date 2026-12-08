//! One bounded construction path for a completed source declaration index.
use super::{Budget, ImplementationHead, Index};
use crate::declaration_budget as construction;
use nir::{NominalAdmissionError as Failure, SharedVecKey, program::Package};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

struct SourceIndexCacheKey {
    target: Option<nir::target::TargetData>,
    normal_forms: SharedVecKey<nir::normal_forms::Head>,
    structs: SharedVecKey<nir::program::Struct>,
    enums: SharedVecKey<nir::program::Enum>,
    newtypes: SharedVecKey<nir::newtypes::Newtype>,
    traits: SharedVecKey<nir::program::Trait>,
    implementations: SharedVecKey<nir::program::Implementation>,
    alias_contracts: SharedVecKey<nir::type_aliases::Contract>,
    function_parameters: SharedVecKey<nir::function_parameters::Declaration>,
    function_parameters_empty: bool,
    builtin_implementation_packages: BTreeSet<u64>,
    normal_form_results: BTreeMap<nir::DeclarationId, nir::Term>,
    named_implementations: BTreeMap<nir::DeclarationId, String>,
    runtime_domains: BTreeMap<nir::RuntimeId, nir::Term>,
}

impl SourceIndexCacheKey {
    fn from_package(package: &Package) -> Self {
        Self {
            target: package.target,
            normal_forms: package.normal_forms.weak_key(),
            structs: package.structs.weak_key(),
            enums: package.enums.weak_key(),
            newtypes: package.newtypes.weak_key(),
            traits: package.traits.weak_key(),
            implementations: package.implementations.weak_key(),
            alias_contracts: package.alias_contracts.weak_key(),
            function_parameters: package.function_parameters.weak_key(),
            function_parameters_empty: package.function_parameters.is_empty(),
            builtin_implementation_packages: package.builtin_implementation_packages.clone(),
            normal_form_results: package.normal_form_results.clone(),
            named_implementations: package.named_implementations.clone(),
            runtime_domains: package.runtime_domains.clone(),
        }
    }

    fn is_alive(&self) -> bool {
        self.normal_forms.is_alive()
            && self.structs.is_alive()
            && self.enums.is_alive()
            && self.newtypes.is_alive()
            && self.traits.is_alive()
            && self.implementations.is_alive()
            && self.alias_contracts.is_alive()
            && (self.function_parameters_empty || self.function_parameters.is_alive())
    }

    fn matches(&self, package: &Package) -> bool {
        self.target == package.target
            && self.implementations.matches(&package.implementations)
            && self.traits.matches(&package.traits)
            && self.structs.matches(&package.structs)
            && self.enums.matches(&package.enums)
            && self.newtypes.matches(&package.newtypes)
            && self.normal_forms.matches(&package.normal_forms)
            && self.alias_contracts.matches(&package.alias_contracts)
            && ((self.function_parameters_empty && package.function_parameters.is_empty())
                || self
                    .function_parameters
                    .matches(&package.function_parameters))
            && self.builtin_implementation_packages == package.builtin_implementation_packages
            && self.named_implementations == package.named_implementations
            && self.normal_form_results == package.normal_form_results
            && self.runtime_domains == package.runtime_domains
    }
}

struct SourceIndexCacheEntry {
    key: SourceIndexCacheKey,
    index: Arc<Index>,
    fuel_cost: usize,
}

const MAX_SOURCE_INDEX_CACHE: usize = 64;

thread_local! {
    static SOURCE_INDEX_CACHE: RefCell<Vec<SourceIndexCacheEntry>> = const { RefCell::new(Vec::new()) };
}

impl Index {
    /// Share a cached `Arc<Index>` across repeated immutable package snapshots
    /// whose declaration tables match by `SharedVecKey`, preserving exact fuel
    /// accounting and error semantics.
    pub(crate) fn from_package_arc_metered(
        package: &Package,
        budget: &mut Budget,
    ) -> Result<Arc<Self>, Failure> {
        let cached = SOURCE_INDEX_CACHE.with(|cell| {
            let Ok(mut entries) = cell.try_borrow_mut() else {
                return None;
            };
            entries.retain(|entry| entry.key.is_alive());
            let pos = entries
                .iter()
                .position(|entry| entry.key.matches(package))?;
            if budget.steps < entries[pos].fuel_cost {
                return None;
            }
            let hit = (Arc::clone(&entries[pos].index), entries[pos].fuel_cost);
            if pos > 0 {
                let entry = entries.remove(pos);
                entries.insert(0, entry);
            }
            Some(hit)
        });
        if let Some((index, fuel_cost)) = cached {
            budget.steps -= fuel_cost;
            return Ok(index);
        }
        let before = budget.steps;
        let index = Arc::new(Self::from_package_metered(package, budget)?);
        let fuel_cost = before - budget.steps;
        SOURCE_INDEX_CACHE.with(|cell| {
            if let Ok(mut entries) = cell.try_borrow_mut() {
                entries.retain(|entry| entry.key.is_alive() && !entry.key.matches(package));
                if entries.len() >= MAX_SOURCE_INDEX_CACHE {
                    entries.pop();
                }
                entries.insert(
                    0,
                    SourceIndexCacheEntry {
                        key: SourceIndexCacheKey::from_package(package),
                        index: Arc::clone(&index),
                        fuel_cost,
                    },
                );
            }
        });
        Ok(index)
    }

    /// Index declaration-side type metadata with a single shared allowance.
    /// No code, program contract, or invocation result is visited. This creates
    /// candidates and their domains, not evidence that any trait is satisfied.
    /// Failure drops the private partial index and preserves actual unused fuel.
    pub fn from_package_metered(package: &Package, budget: &mut Budget) -> Result<Self, Failure> {
        construction::spend(
            &mut budget.steps,
            package.builtin_implementation_packages.len(),
        )?;
        construction::layouts(package, &mut budget.steps)?;
        let mut index = Self::for_builtin_packages(
            package.target,
            package.builtin_implementation_packages.iter().copied(),
        );
        index.set_normal_form_metadata(package.normal_forms.clone());
        index.set_normal_form_results(package.normal_form_results.clone());
        let structs_sorted = package
            .structs
            .windows(2)
            .all(|w| w[0].declaration <= w[1].declaration);
        let enums_sorted = package
            .enums
            .windows(2)
            .all(|w| w[0].declaration <= w[1].declaration);
        let newtypes_sorted = package
            .newtypes
            .windows(2)
            .all(|w| w[0].declaration <= w[1].declaration);
        if structs_sorted && enums_sorted && newtypes_sorted {
            index.set_nominal_layouts(
                package.structs.clone(),
                package.enums.clone(),
                package.newtypes.clone(),
            );
        } else {
            index.sync_nominal_layouts(&package.structs, &package.enums, &package.newtypes);
        }
        for implementation in &package.implementations {
            construction::spend(&mut budget.steps, 1)?;
            // Completed inherent impls belong to member lookup, not trait
            // candidates. Their declared parameter domains are still retained.
            if implementation.interface.is_none() {
                continue;
            }
            construction::implementation(implementation, &mut budget.steps)?;
            let head = ImplementationHead {
                parameter_types: implementation.parameter_types.clone(),
                declaration: implementation.declaration,
                interface: implementation.interface,
                interface_arguments: implementation.interface_arguments.clone(),
                subject: implementation.subject.clone(),
                type_parameters: implementation.type_parameters.clone(),
                requirements: implementation.requirements.clone(),
            };
            let inserted =
                if let Some(name) = package.named_implementation(implementation.declaration) {
                    index.insert_named_metered(name, head, budget)
                } else {
                    index.insert_metered(head, budget)
                };
            inserted.map_err(|error| match error {
                super::Error::BudgetExhausted => Failure::Budget,
                error => Failure::Invalid(format!("source implementation index: {error:?}")),
            })?;
        }
        let domains = package.declaration_parameter_domains_arc_checked(&mut budget.steps)?;
        for (id, domain) in domains.iter() {
            index.register_parameter_domain_metered(*id, domain.clone(), &mut budget.steps)?;
        }
        for (runtime, domain) in &package.runtime_domains {
            index.register_runtime_domain_metered(*runtime, domain.clone(), &mut budget.steps)?;
        }
        Ok(index)
    }
}
