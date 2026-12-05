//! Source expansion adapter for the standalone materialization engine.
use crate::ptc::Budget;
use nir::program as n;
use std::collections::BTreeSet;

pub use ::materialization::{
    AssociatedAnswer, BorrowedCatalog, ClosedDeclarations, DeclarationSnapshot, DeclarationSource,
    PreparedCatalog, SelectedSourceRequest, SourceInvocationQueries, check_world_predicate,
    dispatch_instances, dispatch_instances_for_invocation, dispatch_instances_for_roots,
    resolve_associated_value_for_invocation, resolve_method_for_invocation,
    resolve_method_identity_in_context, resolve_method_instance,
};
pub(crate) use ::materialization::{
    CachedUpstreamDispatch, dispatch_instances_in_context,
    dispatch_instances_incremental_with_options, dispatch_instances_incremental_with_source,
    normalize_inline_annotations, resolve_quote_method_instance,
};

struct SourceExpansion;

impl ::materialization::DefinitionPublisher
    for crate::definitions::AllocatedDefinitionPublisher<'_>
{
    fn finish(self: Box<Self>) -> (n::PublishedDefinitions, u32) {
        (*self).finish()
    }
}

impl ::materialization::Expansion for SourceExpansion {
    fn definition_publisher<'a>(
        &self,
        baseline: &'a n::Package,
        owner: u64,
        solver: &'a comptime_interpretor::BudgetedTypeSolver<'a>,
    ) -> Option<Box<dyn ::materialization::DefinitionPublisher + 'a>> {
        Some(Box::new(
            crate::definitions::AllocatedDefinitionPublisher::new_with_type_solver(
                baseline,
                owner,
                baseline.definition_identity_cursor,
                usize::MAX,
                solver,
            ),
        ))
    }

    fn quotes(
        &self,
        package: &n::Package,
        expression: &mut n::Expr,
        caller_env_parameters: &[n::RuntimeEnvParameter],
        caller_runtime_deliveries: &std::collections::BTreeMap<nir::RuntimeId, n::Expr>,
        next: &mut u32,
        sources: &mut Vec<n::ExpansionSource>,
        enums: &mut Vec<n::Enum>,
        fuel: &mut usize,
    ) -> Result<(), String> {
        crate::program::expand_materialized_quotes(
            package,
            expression,
            caller_env_parameters,
            caller_runtime_deliveries,
            next,
            sources,
            enums,
            fuel,
        )
    }

    fn effects(
        &self,
        package: &n::Package,
        inline_effects: &BTreeSet<nir::DeclarationId>,
        expression: &mut n::Expr,
        next: &mut u32,
        sources: &mut Vec<n::ExpansionSource>,
        enums: &mut Vec<n::Enum>,
        fuel: &mut usize,
    ) -> Result<(usize, usize), String> {
        crate::program::inlining::expand_materialized_effects(
            package,
            inline_effects,
            expression,
            next,
            sources,
            enums,
            fuel,
        )
    }

    fn quote(
        &self,
        package: &n::Package,
        template: &n::Function,
        expression: &mut n::Expr,
        caller_env_parameters: &[n::RuntimeEnvParameter],
        caller_runtime_deliveries: &std::collections::BTreeMap<nir::RuntimeId, n::Expr>,
        in_closure: bool,
        next: &mut u32,
        sources: &mut Vec<n::ExpansionSource>,
        enums: &mut Vec<n::Enum>,
        fuel: &mut usize,
    ) -> Result<(), String> {
        crate::program::expand_bound_quote(
            package,
            template,
            expression,
            caller_env_parameters,
            caller_runtime_deliveries,
            in_closure,
            next,
            sources,
            enums,
            fuel,
        )
    }

    fn inline(
        &self,
        package: &n::Package,
        template: &n::Function,
        expression: &mut n::Expr,
        caller_env_parameters: &[n::RuntimeEnvParameter],
        caller_runtime_deliveries: &std::collections::BTreeMap<nir::RuntimeId, n::Expr>,
        in_closure: bool,
        next: &mut u32,
        sources: &mut Vec<n::ExpansionSource>,
        enums: &mut Vec<n::Enum>,
        fuel: &mut usize,
    ) -> Result<bool, String> {
        crate::program::inlining::expand_bound_inline(
            package,
            template,
            expression,
            caller_env_parameters,
            caller_runtime_deliveries,
            in_closure,
            next,
            sources,
            enums,
            fuel,
        )
    }
}

pub fn instantiate(
    package: &n::Package,
    roots: &[iir::InstanceKey],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    budget: Budget,
) -> Result<iir::Package, String> {
    ::materialization::instantiate(package, roots, runtime_bindings, budget, &SourceExpansion)
}

pub fn instantiate_with_types(
    package: &n::Package,
    roots: &[iir::InstanceKey],
    types: &[nir::Term],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    budget: Budget,
) -> Result<iir::Package, String> {
    ::materialization::instantiate_with_types(
        package,
        roots,
        types,
        runtime_bindings,
        budget,
        &SourceExpansion,
    )
}

/// Materialize from a retained declaration source without sharing graph state.
pub fn instantiate_in_source(
    source: DeclarationSource<'_>,
    roots: &[iir::InstanceKey],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    budget: Budget,
) -> Result<iir::Package, String> {
    ::materialization::instantiate_in_source(
        source,
        roots,
        runtime_bindings,
        budget,
        &SourceExpansion,
    )
}

pub fn instantiate_with_types_in_source(
    source: DeclarationSource<'_>,
    roots: &[iir::InstanceKey],
    types: &[nir::Term],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    budget: Budget,
) -> Result<iir::Package, String> {
    ::materialization::instantiate_with_types_in_source(
        source,
        roots,
        types,
        runtime_bindings,
        budget,
        &SourceExpansion,
    )
}

/// Synchronize the enclosing construction stage with complete graph production.
pub fn instantiate_with_types_in_source_in_budget(
    source: DeclarationSource<'_>,
    roots: &[iir::InstanceKey],
    types: &[nir::Term],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    budget: &mut Budget,
) -> Result<iir::Package, String> {
    ::materialization::instantiate_with_types_in_source_in_budget(
        source,
        roots,
        types,
        runtime_bindings,
        budget,
        &SourceExpansion,
    )
}

pub use ::materialization::InstantiationSession;

pub fn instantiate_with_types_in_session(
    session: &mut InstantiationSession<'_>,
    roots: &[iir::InstanceKey],
    types: &[nir::Term],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    budget: &mut Budget,
) -> Result<iir::Package, String> {
    session.instantiate(roots, types, runtime_bindings, budget, &SourceExpansion)
}

pub fn extend_with_types_in_session(
    session: &mut InstantiationSession<'_>,
    roots: &[iir::InstanceKey],
    types: &[nir::Term],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    budget: &mut Budget,
) -> Result<iir::Package, String> {
    session.extend(roots, types, runtime_bindings, budget, &SourceExpansion)
}
