//! NIR program verification: control flow, memory views, ownership and effects.
//! Type propositions remain in PTC; program facts use verification_core.
pub mod behavior;
pub mod contracts;
pub mod control;
pub mod copy;
mod declarations;
pub mod drop;
mod effect_transfer;
pub mod effect_usage;
pub mod flow;
pub mod memory;
pub mod memory_effects;
pub mod moves;
mod observation_region;
pub mod optimization;
mod pattern_facts;
pub mod purity;
mod rejection;

pub use verification_core::*;

const CONST_GLOBAL_OWNER_TAG: u64 = 1u64 << 62;

const CONST_GLOBAL_HASHED_OWNER_TAG: u64 = (1u64 << 62) | (1u64 << 61);

pub(crate) fn const_global_place(declaration: nir::DeclarationId) -> PlaceId {
    let owner = if declaration.package <= u64::from(u32::MAX) {
        CONST_GLOBAL_OWNER_TAG | declaration.package
    } else {
        // Keep bits 63..62 as `01` so const globals never overlap source
        // locals (<= u32::MAX) or synthetic MAX..MAX-6 roots.
        let folded = (declaration.package ^ (declaration.package >> 32)) & 0xFFFF_FFFF;
        CONST_GLOBAL_HASHED_OWNER_TAG | folded
    };
    PlaceId {
        owner,
        local: declaration.local,
    }
}

pub(crate) fn is_const_global_place(id: PlaceId) -> bool {
    (id.owner & (0b11u64 << 62)) == CONST_GLOBAL_OWNER_TAG
}

const STATIC_GLOBAL_OWNER_TAG: u64 = 1u64 << 63;

const STATIC_GLOBAL_HASHED_OWNER_TAG: u64 = (1u64 << 63) | (1u64 << 61);

pub(crate) fn static_global_place(declaration: nir::DeclarationId) -> PlaceId {
    let owner = if declaration.package <= u64::from(u32::MAX) {
        STATIC_GLOBAL_OWNER_TAG | declaration.package
    } else {
        let folded = (declaration.package ^ (declaration.package >> 32)) & 0xFFFF_FFFF;
        STATIC_GLOBAL_HASHED_OWNER_TAG | folded
    };
    PlaceId {
        owner,
        local: declaration.local,
    }
}

pub(crate) fn is_static_global_place(id: PlaceId) -> bool {
    (id.owner & (0b11u64 << 62)) == STATIC_GLOBAL_OWNER_TAG
}

pub(crate) fn external_raw_place(local: u32) -> PlaceId {
    PlaceId {
        owner: u64::MAX - 7,
        local,
    }
}

pub(crate) fn is_external_raw_place(id: PlaceId) -> bool {
    id.owner == u64::MAX - 7
}

use std::sync::atomic::{AtomicUsize, Ordering};

static OUTER_PARALLEL_WORKERS: AtomicUsize = AtomicUsize::new(0);

/// Guard marking that an outer parallel pool is already saturating CPU cores so
/// inner verification passes run sequentially instead of oversubscribing threads.
pub struct OuterParallelGuard;

impl Drop for OuterParallelGuard {
    fn drop(&mut self) {
        OUTER_PARALLEL_WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn enter_outer_parallel_scope() -> OuterParallelGuard {
    OUTER_PARALLEL_WORKERS.fetch_add(1, Ordering::AcqRel);
    OuterParallelGuard
}

pub(crate) fn default_parallel_jobs() -> usize {
    if OUTER_PARALLEL_WORKERS.load(Ordering::Acquire) > 0 {
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(16)
}

use type_resolution::{associated, capabilities, implementation, ptc};

pub use declarations::{PackageLookupIndexes, RuntimeInstanceIndex};

/// Reusable package-scoped verification caches retained across fixpoint rounds
/// whose type declarations remain unchanged.
#[derive(Default)]
pub struct SessionCaches {
    summaries: memory::SummaryCache,
    layouts: memory::TypeLayoutCache,
    move_layouts: moves::MoveLayoutCache,
    ownership_shapes: moves::OwnershipShapeCache,
    text_regions: memory::TextRegionCache,
    return_results: moves::ReturnResultCache,
    rejection: rejection::Memo,
    package_indexes: PackageLookupIndexes,
    global_const_globals: Option<std::sync::Arc<std::collections::BTreeMap<PlaceId, nir::Term>>>,
}

impl SessionCaches {
    /// Retain entries unaffected by updates to `changed` runtime instances.
    /// Layout, text-region, rejection, and ownership-shape caches depend only
    /// on immutable declarations and bodies unless new instances arrive.
    pub fn retain_unaffected(&mut self, changed: &std::collections::HashSet<iir::InstanceKey>) {
        self.summaries.retain_unaffected(changed);
        self.return_results.retain_unaffected(changed);
    }

    /// Reset caches that inspect materialized `runtime_instances` after the
    /// graph grows monotonically without adding new nominal types.
    pub fn on_graph_extended(&mut self) {
        self.rejection.clear();
        self.return_results.clear();
    }

    pub fn summaries(&self) -> &memory::SummaryCache {
        &self.summaries
    }

    pub fn merge_summaries_from(&mut self, other: memory::SummaryCache) {
        self.summaries.merge_from(other);
    }

    /// Compact all local cache entries into shared immutable `Arc` bases so
    /// parallel workers fork in O(1) without deep-cloning hash maps.
    pub fn freeze_for_workers(&mut self) {
        self.summaries.freeze_base();
        self.layouts.freeze_base();
        self.move_layouts.freeze_base();
        self.ownership_shapes.freeze_base();
        self.return_results.freeze_base();
        self.rejection.freeze_base();
    }

    pub fn clone_for_worker(&self) -> Self {
        Self {
            summaries: self.summaries.fork_for_worker(),
            layouts: self.layouts.fork_for_worker(),
            move_layouts: self.move_layouts.fork_for_worker(),
            ownership_shapes: self.ownership_shapes.fork_for_worker(),
            text_regions: Default::default(),
            return_results: self.return_results.fork_for_worker(),
            rejection: self.rejection.fork_for_worker(),
            package_indexes: self.package_indexes.clone(),
            global_const_globals: self.global_const_globals.clone(),
        }
    }

    pub fn merge_worker_caches(&mut self, other: Self) {
        self.summaries.merge_delta(other.summaries);
        self.layouts.merge_delta(other.layouts);
        self.move_layouts.merge_delta(other.move_layouts);
        self.ownership_shapes.merge_delta(other.ownership_shapes);
        self.return_results.merge_delta(other.return_results);
        self.rejection.merge_delta(other.rejection);
        if self.global_const_globals.is_none() {
            self.global_const_globals = other.global_const_globals;
        }
    }

    pub fn package_indexes(&self) -> &PackageLookupIndexes {
        &self.package_indexes
    }

    pub fn global_const_globals(
        &self,
    ) -> Option<&std::sync::Arc<std::collections::BTreeMap<PlaceId, nir::Term>>> {
        self.global_const_globals.as_ref()
    }
}

/// Shared package-scoped verification caches for declaration metadata,
/// dispatch preparation, method selections, memory summaries, and rejection
/// analysis across a single immutable package pass.
pub struct PackageSession<'a> {
    pub(crate) package: &'a nir::program::Package,
    pub(crate) global_runtime_deliveries:
        Option<&'a std::collections::BTreeMap<nir::RuntimeId, nir::program::Expr>>,
    pub(crate) global_const_globals:
        Option<std::sync::Arc<std::collections::BTreeMap<PlaceId, nir::Term>>>,
    pub(crate) declarations: std::rc::Rc<declarations::Metadata<'a>>,
    pub(crate) source: Option<::materialization::DeclarationSource<'a>>,
    pub(crate) methods: memory::MethodCallees,
    pub(crate) summaries: memory::SummaryCache,
    pub(crate) rejection: rejection::Memo,
    pub(crate) return_results: moves::ReturnResultCache,
    pub(crate) layout_cache: memory::TypeLayoutCache,
    pub(crate) move_layouts: moves::MoveLayoutCache,
    pub(crate) ownership_shapes: moves::OwnershipShapeCache,
    pub(crate) text_regions: memory::TextRegionCache,
}

impl<'a> PackageSession<'a> {
    pub fn new(package: &'a nir::program::Package) -> Self {
        Self {
            package,
            global_runtime_deliveries: None,
            global_const_globals: None,
            declarations: std::rc::Rc::new(declarations::Metadata::new(Some(package))),
            source: None,
            methods: memory::MethodCallees::default(),
            summaries: memory::SummaryCache::default(),
            rejection: rejection::Memo::default(),
            return_results: moves::ReturnResultCache::default(),
            layout_cache: memory::TypeLayoutCache::default(),
            move_layouts: moves::MoveLayoutCache::default(),
            ownership_shapes: moves::OwnershipShapeCache::default(),
            text_regions: memory::TextRegionCache::default(),
        }
    }

    pub fn package(&self) -> &'a nir::program::Package {
        self.package
    }

    pub fn with_source(mut self, source: ::materialization::DeclarationSource<'a>) -> Self {
        self.declarations.seed_domains_and_sorts(
            source.cached_parameter_domains(),
            source.cached_parameter_sorts(),
        );
        self.source = Some(source);
        self
    }

    pub fn with_runtime_instances(
        mut self,
        runtime_instances: &'a [nir::program::RuntimeInstance],
    ) -> Self {
        let metadata =
            declarations::Metadata::with_runtime_instances(Some(self.package), runtime_instances);
        if let Some(source) = self.source {
            metadata.seed_domains_and_sorts(
                source.cached_parameter_domains(),
                source.cached_parameter_sorts(),
            );
        }
        self.declarations = std::rc::Rc::new(metadata);
        self
    }

    pub fn with_global_runtime_deliveries(
        mut self,
        deliveries: &'a std::collections::BTreeMap<nir::RuntimeId, nir::program::Expr>,
    ) -> Self {
        self.global_runtime_deliveries = Some(deliveries);
        self
    }

    pub fn set_global_runtime_deliveries(
        &mut self,
        deliveries: &'a std::collections::BTreeMap<nir::RuntimeId, nir::program::Expr>,
    ) {
        self.global_runtime_deliveries = Some(deliveries);
    }

    pub fn with_dispatch(mut self, dispatch: &[nir::program::DispatchInstance]) -> Self {
        self.methods = memory::MethodCallees::with_dispatch(dispatch);
        self
    }

    pub fn with_shared_dispatch(mut self, methods: &memory::MethodCallees) -> Self {
        self.methods = methods.with_preselected();
        self
    }

    pub fn shared_dispatch(&self) -> memory::MethodCallees {
        self.methods.with_preselected()
    }

    pub fn with_package_indexes(self, indexes: &PackageLookupIndexes) -> Self {
        self.declarations.seed_package_indexes(indexes);
        self
    }

    pub fn with_runtime_instance_index(self, index: &RuntimeInstanceIndex) -> Self {
        self.declarations.seed_runtime_instance_index(index);
        self
    }

    pub fn with_global_const_globals(
        mut self,
        consts: Option<std::sync::Arc<std::collections::BTreeMap<PlaceId, nir::Term>>>,
    ) -> Self {
        self.global_const_globals = consts;
        self
    }

    pub fn warm_indexes(&self, fuel: &mut usize) {
        self.declarations.warm_indexes(fuel);
    }

    pub fn export_package_indexes(&self) -> PackageLookupIndexes {
        self.declarations.export_package_indexes()
    }

    pub fn export_runtime_instance_index(&self) -> RuntimeInstanceIndex {
        self.declarations.export_runtime_instance_index()
    }

    pub fn with_summaries(mut self, summaries: memory::SummaryCache) -> Self {
        self.summaries = summaries;
        self
    }

    pub fn into_summaries(self) -> memory::SummaryCache {
        self.summaries
    }

    pub fn with_caches(mut self, caches: SessionCaches) -> Self {
        self.declarations
            .seed_package_indexes(&caches.package_indexes);
        self.global_const_globals = caches.global_const_globals;
        self.summaries = caches.summaries;
        self.layout_cache = caches.layouts;
        self.move_layouts = caches.move_layouts;
        self.ownership_shapes = caches.ownership_shapes;
        self.text_regions = caches.text_regions;
        self.return_results = caches.return_results;
        self.rejection = caches.rejection;
        self
    }

    pub fn into_caches(self) -> SessionCaches {
        SessionCaches {
            package_indexes: self.declarations.export_package_indexes(),
            global_const_globals: self.global_const_globals,
            summaries: self.summaries,
            layouts: self.layout_cache,
            move_layouts: self.move_layouts,
            ownership_shapes: self.ownership_shapes,
            text_regions: self.text_regions,
            return_results: self.return_results,
            rejection: self.rejection,
        }
    }

    pub fn pointer_input_layout(
        &mut self,
        ty: &nir::Term,
        provenance: memory::TextProvenance,
        fuel: &mut usize,
    ) -> Result<Vec<memory::PointerInputLeaf>, String> {
        self.layout_cache
            .pointer_input_layout_for(Some(self.package), ty, provenance, fuel)
    }

    pub fn pointer_representation(
        &mut self,
        ty: &nir::Term,
        fuel: &mut usize,
    ) -> Result<Option<(usize, nir::Term)>, String> {
        self.layout_cache
            .pointer_representation(Some(self.package), ty, fuel)
    }

    pub fn callable_parameter_paths(
        &mut self,
        signature: &nir::Term,
        fuel: &mut usize,
        source: nir::program::SourceRange,
    ) -> Result<Vec<(usize, Vec<usize>)>, moves::Error> {
        self.move_layouts
            .callable_parameter_paths(self.package, signature, fuel, source)
    }

    pub fn effect_result_slots_for_function(
        &mut self,
        function: &nir::program::Function,
        env_parameter_types: &[nir::Term],
        fuel: &mut usize,
    ) -> Result<Vec<usize>, moves::Error> {
        moves::effect_result_slots_with_body(
            self.package,
            self.declarations.as_ref(),
            self.source,
            &mut self.methods,
            &function.signature,
            env_parameter_types,
            Some(&function.body),
            !function.type_parameters.is_empty(),
            fuel,
            function.body.source,
        )
    }

    pub fn cleanup_session<'w>(
        &self,
        world: &'a capabilities::World<'w>,
        protocol: nir::DeclarationId,
        budget: ptc::Budget,
    ) -> drop::CleanupSession<'a, 'w> {
        drop::CleanupSession::with_context(
            self.declarations.clone(),
            self.source,
            self.methods.with_preselected(),
            world,
            protocol,
            budget,
        )
    }

    pub fn infer_text_regions(
        &mut self,
        declaration: nir::DeclarationId,
        arguments: &[nir::Term],
        fuel: &mut usize,
    ) -> Result<memory::TextRegionSummary, String> {
        memory::infer_text_regions_with_borrowed_context(
            self.package,
            self.source,
            self.declarations.as_ref(),
            &mut self.methods,
            Some(&mut self.layout_cache),
            Some(&mut self.text_regions),
            declaration,
            arguments,
            fuel,
        )
    }

    pub fn infer_memory(
        &mut self,
        declaration: nir::DeclarationId,
        arguments: &[nir::Term],
        text_provenance: memory::TextProvenance,
        fuel: &mut usize,
    ) -> Result<memory::Summary, String> {
        memory::infer_in_package_with_full_context(
            self.package,
            declaration,
            arguments,
            text_provenance,
            self.source,
            Some(&mut self.methods),
            Some(self.declarations.as_ref()),
            &mut self.summaries,
            Some(&mut self.layout_cache),
            fuel,
        )
    }

    pub fn validate_residual_contracts(
        &self,
        function: &nir::program::Function,
        limits: &mut Limits,
    ) -> Result<(), flow::Error> {
        flow::validate_residual_contracts_with_declarations(
            self.package,
            self.declarations.clone(),
            function,
            limits,
        )
    }
}
