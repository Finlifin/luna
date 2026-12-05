//! Immutable declaration data, paired with its source by the inspection owner.
//! All references into contracts and parameter frames are recovered by position.
use super::*;
use std::cell::RefCell;
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct ParameterDomains {
    trait_impl_domains: Arc<BTreeMap<crate::DeclarationId, Term>>,
    nominal_domains: Arc<BTreeMap<crate::DeclarationId, Term>>,
    function_domains: BTreeMap<crate::DeclarationId, Term>,
    merged: std::sync::OnceLock<Arc<BTreeMap<crate::DeclarationId, Term>>>,
}

impl ParameterDomains {
    #[inline]
    pub(super) fn get(&self, id: &crate::DeclarationId) -> Option<&Term> {
        self.function_domains
            .get(id)
            .or_else(|| self.nominal_domains.get(id))
            .or_else(|| self.trait_impl_domains.get(id))
    }

    pub(super) fn merged(&self) -> &Arc<BTreeMap<crate::DeclarationId, Term>> {
        self.merged.get_or_init(|| {
            if self.nominal_domains.is_empty() && self.function_domains.is_empty() {
                return Arc::clone(&self.trait_impl_domains);
            }
            let mut merged = (*self.trait_impl_domains).clone();
            for (id, domain) in self.nominal_domains.iter() {
                merged.insert(*id, domain.clone());
            }
            for (id, domain) in &self.function_domains {
                merged.insert(*id, domain.clone());
            }
            Arc::new(merged)
        })
    }
}

pub(super) struct Declarations {
    pub(super) aliases: Arc<BTreeMap<crate::DeclarationId, crate::type_aliases::AdmittedContract>>,
    pub(super) parameter_domains: Arc<ParameterDomains>,
    pub(super) trait_index: Arc<trait_index::Index>,
    pub(super) callables: Arc<crate::callable_source::Positions>,
}

struct TraitImplBaseKey {
    traits: crate::SharedVecKey<crate::program::Trait>,
    implementations: crate::SharedVecKey<crate::program::Implementation>,
}

impl TraitImplBaseKey {
    fn from_package(package: &Package) -> Self {
        Self {
            traits: package.traits.weak_key(),
            implementations: package.implementations.weak_key(),
        }
    }

    fn is_alive(&self) -> bool {
        self.traits.is_alive() && self.implementations.is_alive()
    }

    fn matches(&self, package: &Package) -> bool {
        self.traits.matches(&package.traits)
            && self.implementations.matches(&package.implementations)
    }
}

struct TraitImplBase {
    trait_impl_domains: Arc<BTreeMap<crate::DeclarationId, Term>>,
    trait_ids: Arc<BTreeSet<crate::DeclarationId>>,
    trait_index: Arc<trait_index::Index>,
    fuel_cost: usize,
}

struct BaseDeclarationsKey {
    target: Option<crate::target::TargetData>,
    traits: crate::SharedVecKey<crate::program::Trait>,
    implementations: crate::SharedVecKey<crate::program::Implementation>,
    structs: crate::SharedVecKey<crate::program::Struct>,
    enums: crate::SharedVecKey<crate::program::Enum>,
    newtypes: crate::SharedVecKey<crate::newtypes::Newtype>,
    alias_contracts: crate::SharedVecKey<crate::type_aliases::Contract>,
    normal_forms: crate::SharedVecKey<crate::normal_forms::Head>,
}

impl BaseDeclarationsKey {
    fn from_package(package: &Package) -> Self {
        Self {
            target: package.target,
            traits: package.traits.weak_key(),
            implementations: package.implementations.weak_key(),
            structs: package.structs.weak_key(),
            enums: package.enums.weak_key(),
            newtypes: package.newtypes.weak_key(),
            alias_contracts: package.alias_contracts.weak_key(),
            normal_forms: package.normal_forms.weak_key(),
        }
    }

    fn is_alive(&self) -> bool {
        self.traits.is_alive()
            && self.implementations.is_alive()
            && self.structs.is_alive()
            && self.enums.is_alive()
            && self.newtypes.is_alive()
            && self.alias_contracts.is_alive()
            && self.normal_forms.is_alive()
    }

    fn matches(&self, package: &Package) -> bool {
        self.target == package.target
            && self.traits.matches(&package.traits)
            && self.implementations.matches(&package.implementations)
            && self.structs.matches(&package.structs)
            && self.enums.matches(&package.enums)
            && self.newtypes.matches(&package.newtypes)
            && self.alias_contracts.matches(&package.alias_contracts)
            && self.normal_forms.matches(&package.normal_forms)
    }
}

struct BaseDeclarations {
    aliases: Arc<BTreeMap<crate::DeclarationId, crate::type_aliases::AdmittedContract>>,
    trait_impl_domains: Arc<BTreeMap<crate::DeclarationId, Term>>,
    nominal_domains: Arc<BTreeMap<crate::DeclarationId, Term>>,
    trait_index: Arc<trait_index::Index>,
    fuel_cost: usize,
}

const MAX_CACHED_BASE_DECLARATIONS: usize = 8;

thread_local! {
    static TRAIT_IMPL_BASE_CACHE: RefCell<Vec<(TraitImplBaseKey, Arc<TraitImplBase>)>> =
        const { RefCell::new(Vec::new()) };
    static BASE_DECLARATIONS_CACHE: RefCell<Vec<(BaseDeclarationsKey, Arc<BaseDeclarations>)>> =
        const { RefCell::new(Vec::new()) };
}

fn map_domain_error(package: &Package, error: crate::type_computations::Error) -> Error {
    let source = super::package_source(package);
    match error {
        crate::type_computations::Error::Budget => Error {
            kind: ErrorKind::Budget,
            source,
            message: "declaration parameter domain analysis budget exhausted",
        },
        _ => Error {
            kind: ErrorKind::Invalid,
            source,
            message: "invalid declaration parameter domains",
        },
    }
}

fn map_nf_error(package: &Package, error: crate::normal_forms::ValidationError) -> Error {
    Error {
        kind: match error {
            crate::normal_forms::ValidationError::Budget
            | crate::normal_forms::ValidationError::Newtype(
                crate::newtypes::ValidationError::Budget,
            ) => ErrorKind::Budget,
            _ => ErrorKind::Invalid,
        },
        source: super::normal_form_source(package),
        message: error.message(),
    }
}

fn lookup_cached_trait_impl_base(package: &Package) -> Option<Arc<TraitImplBase>> {
    TRAIT_IMPL_BASE_CACHE.with(|cache| {
        let mut entries = cache.borrow_mut();
        entries.retain(|(key, _)| key.is_alive());
        let pos = entries.iter().position(|(key, _)| key.matches(package))?;
        let found = Arc::clone(&entries[pos].1);
        if pos > 0 {
            let entry = entries.remove(pos);
            entries.insert(0, entry);
        }
        Some(found)
    })
}

fn store_cached_trait_impl_base(package: &Package, base: Arc<TraitImplBase>) {
    TRAIT_IMPL_BASE_CACHE.with(|cache| {
        let mut entries = cache.borrow_mut();
        entries.retain(|(key, _)| key.is_alive() && !key.matches(package));
        if entries.len() >= MAX_CACHED_BASE_DECLARATIONS {
            entries.pop();
        }
        entries.insert(0, (TraitImplBaseKey::from_package(package), base));
    });
}

fn lookup_cached_base(package: &Package) -> Option<Arc<BaseDeclarations>> {
    BASE_DECLARATIONS_CACHE.with(|cache| {
        let mut entries = cache.borrow_mut();
        entries.retain(|(key, _)| key.is_alive());
        let pos = entries.iter().position(|(key, _)| key.matches(package))?;
        let found = Arc::clone(&entries[pos].1);
        if pos > 0 {
            let entry = entries.remove(pos);
            entries.insert(0, entry);
        }
        Some(found)
    })
}

fn store_cached_base(package: &Package, base: Arc<BaseDeclarations>) {
    BASE_DECLARATIONS_CACHE.with(|cache| {
        let mut entries = cache.borrow_mut();
        entries.retain(|(key, _)| key.is_alive() && !key.matches(package));
        if entries.len() >= MAX_CACHED_BASE_DECLARATIONS {
            entries.pop();
        }
        entries.insert(0, (BaseDeclarationsKey::from_package(package), base));
    });
}

impl Declarations {
    pub(super) fn new(package: &Package, declaration_fuel: &mut usize) -> Result<Self, Error> {
        if let Some(cached) = lookup_cached_base(package)
            && *declaration_fuel >= cached.fuel_cost
        {
            *declaration_fuel -= cached.fuel_cost;
            let function_domains = Package::collect_function_parameter_domains_overlay(
                &cached.trait_impl_domains,
                &cached.nominal_domains,
                &package.function_parameters,
                declaration_fuel,
            )
            .map_err(|error| map_domain_error(package, error))?;
            crate::normal_forms::validate_functions_in(package, declaration_fuel)
                .map_err(|error| map_nf_error(package, error))?;
            let callables = crate::callable_source::Positions::build(package, declaration_fuel)?;
            return Ok(Self {
                aliases: Arc::clone(&cached.aliases),
                parameter_domains: Arc::new(ParameterDomains {
                    trait_impl_domains: Arc::clone(&cached.trait_impl_domains),
                    nominal_domains: Arc::clone(&cached.nominal_domains),
                    function_domains,
                    merged: std::sync::OnceLock::new(),
                }),
                trait_index: Arc::clone(&cached.trait_index),
                callables,
            });
        }

        // Reserve membership and position tables before allocating them. Their
        // entries hold IDs/slots; parameter and contract payloads are metered by
        // the shared domain/frame validators below.
        let fuel_before_base = *declaration_fuel;
        let package_fallback = super::package_source(package);
        *declaration_fuel = declaration_fuel
            .checked_sub(package.enums.len())
            .ok_or_else(|| {
                Error::budget(
                    package_fallback,
                    "phase declaration directory budget exhausted",
                )
            })?;
        let (trait_impl_domains, trait_ids, trait_index) =
            if let Some(cached) = lookup_cached_trait_impl_base(package)
                && *declaration_fuel >= cached.fuel_cost
            {
                *declaration_fuel -= cached.fuel_cost;
                (
                    Arc::clone(&cached.trait_impl_domains),
                    Arc::clone(&cached.trait_ids),
                    Arc::clone(&cached.trait_index),
                )
            } else {
                let fuel_before_ti = *declaration_fuel;
                let (domains, ids) = package
                    .declaration_parameter_domains_traits_impls_checked(declaration_fuel)
                    .map_err(|error| map_domain_error(package, error))?;
                let trait_index =
                    Arc::new(trait_index::Index::new(package, declaration_fuel).map_err(
                        |error| Error::member(error.source().unwrap_or(package_fallback), error),
                    )?);
                let ti_fuel_cost = fuel_before_ti - *declaration_fuel;
                let domains = Arc::new(domains);
                let ids = Arc::new(ids);
                store_cached_trait_impl_base(
                    package,
                    Arc::new(TraitImplBase {
                        trait_impl_domains: Arc::clone(&domains),
                        trait_ids: Arc::clone(&ids),
                        trait_index: Arc::clone(&trait_index),
                        fuel_cost: ti_fuel_cost,
                    }),
                );
                (domains, ids, trait_index)
            };
        let nominal_domains = Arc::new(
            package
                .collect_nominal_parameter_domains_overlay(
                    &trait_impl_domains,
                    &trait_ids,
                    declaration_fuel,
                )
                .map_err(|error| map_domain_error(package, error))?,
        );
        let aliases = Arc::new(
            crate::type_aliases::admit_in(&package.alias_contracts, declaration_fuel).map_err(
                |failure| match failure {
                    crate::type_aliases::ValidationError::Budget => {
                        Error::budget(package_fallback, failure.message())
                    }
                    crate::type_aliases::ValidationError::Invalid(message) => {
                        Error::invalid(package_fallback, message)
                    }
                },
            )?,
        );
        for definition in &package.enums {
            definition
                .validate_encoding_in(package.target)
                .map_err(|message| Error {
                    kind: ErrorKind::Invalid,
                    source: package_fallback,
                    message,
                })?;
        }
        crate::normal_forms::validate_declarations_in(package, declaration_fuel)
            .map_err(|error| map_nf_error(package, error))?;
        let base_fuel_cost = fuel_before_base - *declaration_fuel;
        store_cached_base(
            package,
            Arc::new(BaseDeclarations {
                aliases: Arc::clone(&aliases),
                trait_impl_domains: Arc::clone(&trait_impl_domains),
                nominal_domains: Arc::clone(&nominal_domains),
                trait_index: Arc::clone(&trait_index),
                fuel_cost: base_fuel_cost,
            }),
        );
        let function_domains = Package::collect_function_parameter_domains_overlay(
            &trait_impl_domains,
            &nominal_domains,
            &package.function_parameters,
            declaration_fuel,
        )
        .map_err(|error| map_domain_error(package, error))?;
        crate::normal_forms::validate_functions_in(package, declaration_fuel)
            .map_err(|error| map_nf_error(package, error))?;
        let callables = crate::callable_source::Positions::build(package, declaration_fuel)?;
        Ok(Self {
            aliases,
            parameter_domains: Arc::new(ParameterDomains {
                trait_impl_domains,
                nominal_domains,
                function_domains,
                merged: std::sync::OnceLock::new(),
            }),
            trait_index,
            callables,
        })
    }
}

/// A phase check may inspect an active declaration. The executable source
/// directory and the package evidence it belongs to remain unchanged.
pub(super) struct Interfaces<'a> {
    pub(super) source: crate::callable_source::Callables<'a>,
    imports: Option<&'a crate::callable_source::RegionDeclarations>,
}

impl<'a> Interfaces<'a> {
    pub(super) fn new(source: crate::callable_source::Callables<'a>) -> Self {
        Self {
            source,
            imports: None,
        }
    }

    pub(super) fn import_declarations(
        &mut self,
        declarations: &'a crate::callable_source::RegionDeclarations,
        fuel: &mut usize,
    ) -> Result<(), Error> {
        for (id, declaration) in declarations {
            *fuel = fuel.checked_sub(1).ok_or_else(|| {
                Error::budget(declaration.source, "region declaration budget exhausted")
            })?;
            if *id != declaration.declaration || self.phase(id).is_some() {
                return Err(Error::invalid(
                    declaration.source,
                    "invalid or duplicate region declaration identity",
                ));
            }
            crate::callable_source::validate_frame(
                crate::contracts::CallableProgram::declaration(declaration),
                false,
                fuel,
            )?;
        }
        self.imports = Some(declarations);
        Ok(())
    }

    pub(super) fn method_definition(
        &self,
        id: &crate::DeclarationId,
    ) -> Option<&'a crate::program::FunctionDeclaration> {
        self.source
            .method_definition(id)
            .or_else(|| self.imports?.get(id))
    }

    pub(super) fn phase(&self, id: &crate::DeclarationId) -> Option<(Phase, bool, bool, bool)> {
        if let Some(f) = self.method_definition(id) {
            Some((f.phase, !f.preconditions.is_empty(), f.is_unsafe, f.pure))
        } else {
            self.source.runtime_identity(id).map(|f| {
                (
                    Phase::Runtime,
                    false,
                    f.signature.is_unsafe_callable(),
                    f.signature.is_pure_callable(),
                )
            })
        }
    }
}
